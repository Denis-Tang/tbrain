"""Neutral, reproducible audit & mechanical 4-bucket attribution for LoCoMo Dev-50 + Oracle-10."""
from __future__ import annotations

import argparse
import collections
import json
import re
import sys
from pathlib import Path

import bench_locomo_openrouter as blo
from bench_support import (
    RESULTS, TRACE_VERSION, add_paths, add_sampling, check_sampling, group_summary,
    load_json, require_file, write_json,
)
from replay import check_memory

JUDGE_SYSTEM = (
    "You are a strict, neutral evaluator for the LoCoMo long-term memory benchmark. "
    "Judge whether the model's answer is semantically CORRECT or WRONG compared to the gold answer.\n"
    "Rules:\n"
    "- For Categories 1-4: Mark CORRECT only if the answer accurately conveys the core fact(s) in the gold answer "
    "without contradicting it. Partial answers that omit a required item in a multi-item gold answer are WRONG. "
    "For temporal questions (Cat 2), equivalent date/time expressions are CORRECT, but unanchored relative phrases "
    "like 'next Saturday' without stating the anchor date are WRONG.\n"
    "- For Category 5 (adversarial / false premise): The question contains a false premise or asks about an event "
    "not supported for that person/entity. Mark CORRECT ONLY if the model clearly abstains, states the information "
    "is not available, or explicitly rejects the false premise. If the model adopts the adversarial distractor or "
    "fabricates/guesses an answer, mark WRONG.\n"
    "Respond ONLY with a single JSON object: {\"label\": \"CORRECT\" | \"WRONG\", \"reason\": \"brief 1-sentence reason\"}."
)


def judge_one(category: int, question: str, gold: str | None, adv: str | None, hyp: str,
              cache_dir: Path, temperature: float, rep: int) -> tuple[str, str, float]:
    if category == 5:
        user_msg = (
            f"Category: 5 (Adversarial / False Premise)\n"
            f"Question: {question}\n"
            f"Adversarial trap answer (MUST NOT adopt as true for the asked premise): {adv}\n"
            f"Model Answer: {hyp}"
        )
    else:
        user_msg = (
            f"Category: {category}\n"
            f"Question: {question}\n"
            f"Gold Answer: {gold}\n"
            f"Model Answer: {hyp}"
        )
    messages = [{"role": "system", "content": JUDGE_SYSTEM}, {"role": "user", "content": user_msg}]
    raw, usage, finish = blo.llm_call(messages, cache_dir, "locomo_judge", max_tokens=160,
                                      temperature=temperature, rep=rep)
    cost = 0.0 if finish == "cached" else float(usage.get("cost") or 0.0)
    try:
        obj = blo.parse_json_obj(raw)
        label = str(obj.get("label", "WRONG")).upper().strip()
        if label not in ("CORRECT", "WRONG"):
            label = "WRONG"
        reason = str(obj.get("reason", ""))
    except Exception:
        label = "CORRECT" if "CORRECT" in raw.upper() and "WRONG" not in raw.upper() else "WRONG"
        reason = raw[:160]
    return label, reason, cost


UNATTRIBUTABLE = "无法归因"
NO_RETRIEVAL = "未检索到金标会话"
CLIPPED = "检索到但被截断未送达"
READER_WRONG = "送达了但答错"
TOOL_ERROR = "工具报错"


def trace_evidence(result):
    if result.get("trace_version") != TRACE_VERSION or result.get("status", "complete") != "complete":
        return None
    startup = result.get("startup_tool")
    steps = [step["tool"] for step in result.get("trace", []) if "tool" in step]
    if startup is not None:
        steps.insert(0, startup)
    if not all("retrieved" in step and "delivered" in step for step in steps):
        return None
    return steps


def attribute(result, gold_ids, *, has_gold):
    steps = trace_evidence(result)
    if steps is None:
        return UNATTRIBUTABLE, None, None, None
    retrieved, delivered, blocks = set(), set(), set()
    for step in steps:
        if step["kind"] not in ("session_start", "search", "read"):
            continue
        retrieved.update(step["retrieved"]["retrieval_session_ids"])
        delivered.update(step["delivered"]["retrieval_session_ids"])
        blocks.update(tuple(pair) for pair in step["delivered"]["session_blocks_with_text"])
    if has_gold and gold_ids is not None and gold_ids <= delivered:
        bucket = READER_WRONG
    elif any(step["error"] for step in steps):
        bucket = TOOL_ERROR
    elif not has_gold or gold_ids is None:
        bucket = UNATTRIBUTABLE
    elif gold_ids <= retrieved:
        bucket = CLIPPED
    else:
        bucket = NO_RETRIEVAL
    return bucket, retrieved, delivered, blocks


def inspect_snapshots(run_dir, *, output):
    paths = run_dir / "memory_snapshots.json"
    if not paths.exists():
        print("警告 本次运行没有快照清单索引，无法校验历史证据目录", file=sys.stderr)
        return {}
    mappings = {}
    for cidx, stored in load_json(paths).items():
        snapshot = Path(stored).resolve()
        if output == snapshot or output.is_relative_to(snapshot):
            raise ValueError(f"审计输出目录位于原始证据目录 {snapshot}")
        check_memory(snapshot)
        project = snapshot / "memory" / f"locomo-c{int(cidx):02d}"
        mappings[int(cidx)] = blo.session_number_map(project, int(cidx))
    return mappings


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--run-dir", type=Path, required=True, help="LoCoMo run directory, read-only")
    ap.add_argument("--hypotheses", type=Path, help="Override the default run-dir/hypotheses_n50.jsonl")
    ap.add_argument("--offline-report", type=Path, help="Optional offline_dev50_report.json")
    ap.add_argument("--oracle-report", type=Path, help="Optional oracle10.json (defaults to run-dir/oracle10.json if present)")
    ap.add_argument("--labels", type=Path, help="Reuse labels from a previous audit report, with zero LLM calls")
    add_paths(ap, locomo=True, out=RESULTS / "audit")
    add_sampling(ap)
    args = ap.parse_args()
    check_sampling(ap, args)
    if args.labels and args.reps != 1:
        ap.error("--labels reuses saved judgments; use --reps 1")
    dataset = require_file(ap, args.locomo, "--locomo", "LOCOMO_JSON")
    data = load_json(dataset)
    output = args.out.resolve()
    run_dir = args.run_dir.resolve()
    if output == run_dir or output.is_relative_to(run_dir):
        ap.error("--out must be outside the read-only --run-dir")
    try:
        mappings = inspect_snapshots(run_dir, output=output)
    except (OSError, ValueError, KeyError) as err:
        ap.exit(1, f"警告 证据核验失败 {err}\n")
    hyps_path = args.hypotheses or run_dir / "hypotheses_n50.jsonl"
    hyps = [json.loads(line) for line in hyps_path.read_text(encoding="utf-8").splitlines() if line.strip()]
    offline_rows = load_json(args.offline_report)["misses_at_8"] if args.offline_report else None
    offline_misses = {row["question_id"] for row in offline_rows} if offline_rows is not None else None
    oracle_path = args.oracle_report or run_dir / "oracle10.json"
    oracle_map = {(row["question_id"], row.get("rep", 1)): row
                  for row in load_json(oracle_path)["rows"]} if oracle_path.exists() else {}
    labels = ({(row["question_id"], row.get("rep", 1)): row for row in load_json(args.labels)["rows"]}
              if args.labels else None)

    audited = []
    judge_cost = 0.0
    for h in hyps:
        qid, cidx, cat = h["question_id"], h["conv_idx"], h["category"]
        rep = h.get("rep", 1)
        q_idx = int(re.search(r"_q(\d+)$", qid)[1])
        qa = data[cidx]["qa"][q_idx]
        ev = blo.gold_evidence(qa, data[cidx]["conversation"])
        mapping = mappings.get(cidx, {})
        gold = {mapping[n] for n in ev} if ev and ev.keys() <= mapping.keys() else None
        gold_blocks = {(mapping[n], block) for n, ids in ev.items() for block in ids} if gold else set()

        res_file = run_dir / "questions" / qid
        if "rep" in h:
            res_file /= f"rep_{rep:03d}"
        res_file /= "result.json"
        result = load_json(res_file) if res_file.is_file() else {}
        bucket, retrieved, delivered, blocks = attribute(result, gold, has_gold=bool(ev))
        parse_errs = sum(step.get("action") == "invalid_json" for step in result.get("trace", []))
        cache_dir = output / "judge_cache" / qid / f"reader_{rep:03d}"
        for judge_rep in range(1, args.reps + 1):
            oracle_label = oracle_answer = None
            if labels is not None:
                saved = labels.get((qid, rep))
                if saved is None:
                    ap.error(f"--labels is missing {qid} repetition {rep}")
                if saved.get("hypothesis", h.get("hypothesis")) != h.get("hypothesis"):
                    ap.error(f"--labels has a different hypothesis for {qid} repetition {rep}")
                label, reason = saved["label"], saved.get("reason", "")
                oracle_label, oracle_answer = saved.get("oracle_label"), saved.get("oracle_answer")
            else:
                context = (cat, h["question"], h.get("answer"), h.get("adversarial_answer"))
                label, reason, cost = judge_one(*context, h.get("hypothesis", ""),
                                                cache_dir, args.temperature, judge_rep)
                judge_cost += cost
                oracle = oracle_map.get((qid, rep)) or oracle_map.get((qid, 1))
                if oracle and ev:
                    oracle_answer = oracle["oracle_answer"]
                    oracle_label, _, cost = judge_one(*context, oracle_answer, cache_dir / "oracle",
                                                      args.temperature, judge_rep)
                    judge_cost += cost

            audited.append({
                "question_id": qid, "rep": rep, "judge_rep": judge_rep, "category": cat,
                "status": h.get("status") or "complete", "label": label, "reason": reason,
                "bucket": bucket if label == "WRONG" else "CORRECT",
                "attribution": bucket if label == "WRONG" or retrieved is None else None,
                "turns": h.get("turns"), "final_state": h.get("final_state"),
                "trunc_events": h.get("trunc_events", 0), "parse_errs": parse_errs,
                "evidence_sessions": sorted(ev), "trace_available": retrieved is not None,
                "offline_full_hit8": qid not in offline_misses if ev and offline_misses is not None else None,
                "retrieved_sessions_hit": (sorted(n for n in ev if mapping[n] in retrieved)
                                           if gold and retrieved is not None else None),
                "delivered_sessions_hit": (sorted(n for n in ev if mapping[n] in delivered)
                                           if gold and delivered is not None else None),
                "gold_sessions_delivered": gold <= delivered if gold and delivered is not None else None,
                "gold_blocks_delivered": gold_blocks <= blocks if gold_blocks and blocks is not None else None,
                "oracle_label": oracle_label, "oracle_answer": oracle_answer, "question": h["question"],
                "gold": h.get("answer") if cat != 5 else f"[ADV_TRAP] {h.get('adversarial_answer')}",
                "hypothesis": h.get("hypothesis", ""),
            })

    complete = [row for row in audited if row["status"] == "complete"]
    oracle_rows = [r for r in complete if r["oracle_label"] is not None]
    protocol_stats = collections.Counter()
    for r in audited:
        if r["judge_rep"] != 1:
            continue
        if r["parse_errs"]:
            protocol_stats["questions_with_parse_err"] += 1
        if r["trunc_events"]:
            protocol_stats["questions_with_trunc"] += 1
        if r["final_state"] != "answered":
            protocol_stats[f"final_state_{r['final_state']}"] += 1
    report = {
        "judge_cost_usd": round(judge_cost, 6),
        "judge_reps": args.reps,
        "judge_temperature": args.temperature if labels is None else None,
        "all5": f"{sum(r['label'] == 'CORRECT' for r in complete)}/{len(complete)}",
        "by_category": group_summary(
            [{**r, "reader_rep": r["rep"], "rep": r["judge_rep"]} for r in audited],
            lambda r: f"cat{r['category']}", lambda r: r["question_id"] + f"/reader_{r['reader_rep']}",
            {"accuracy": lambda r: r["label"] == "CORRECT",
             "gold_sessions_delivered": lambda r: r["gold_sessions_delivered"],
             "gold_blocks_delivered": lambda r: r["gold_blocks_delivered"]},
            {"judge_label": lambda r: r["label"]},
        ),
        "reader_rep_verdicts_by_category": group_summary(
            [r for r in audited if r["judge_rep"] == 1],
            lambda r: f"cat{r['category']}", lambda r: r["question_id"],
            {"accuracy": lambda r: r["label"] == "CORRECT"}, {"judge_label": lambda r: r["label"]},
        ),
        "oracle_control": {
            "oracle_correct": f"{sum(r['oracle_label'] == 'CORRECT' for r in oracle_rows)}/{len(oracle_rows)}",
            "tbrain_same_rows": f"{sum(r['label'] == 'CORRECT' for r in oracle_rows)}/{len(oracle_rows)}",
        },
        "wrong_buckets": dict(collections.Counter(r["bucket"] for r in complete if r["label"] == "WRONG")),
        "protocol_stats": dict(protocol_stats),
        "rows": audited,
    }
    cat14 = [r for r in complete if r["category"] in (1, 2, 3, 4)]
    report["cat1_to_4"] = f"{sum(r['label'] == 'CORRECT' for r in cat14)}/{len(cat14)}"
    output.mkdir(parents=True, exist_ok=True)
    write_json(output / "audit_dev50_report.json", report)
    print(json.dumps({k: v for k, v in report.items() if k != "rows"}, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
