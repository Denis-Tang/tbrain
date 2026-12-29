"""LongMemEval (ICLR 2025) on Tbrain, with the official per-type judge prompts.

Each question carries its own chat history (LongMemEval_S: about 40 sessions, 115K tokens).
The history is ingested through the real `tbrain hook` path (user turns as prompts, assistant
turns as replies), then the same reader loop as the LoCoMo bench answers with `list`,
`search` and `read`, and a judge grades each answer with the template for its question type.

    python bench/bench_longmemeval.py --tbrain-exe <tbrain.exe> --data longmemeval_s_cleaned.json \
        --tag lme_pilot --per-type 10 --out D:/TbrainBench/eval-v27

Costs OpenRouter calls (reader + one judge call per question); see bench/README.md.
"""
from __future__ import annotations

import argparse
import collections
import hashlib
import json
import random
import sys
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from datetime import datetime, timezone
from pathlib import Path

import bench_locomo_openrouter as locomo
from replay import check_memory, seal_memory

SEED = 20261213
PROJECT = "lme"
TYPES = ["single-session-user", "single-session-assistant", "single-session-preference",
         "multi-session", "knowledge-update", "temporal-reasoning"]

# Verbatim from the official LongMemEval src/evaluation/evaluate_qa.py (MIT).
_BASE = ("I will give you a question, a correct answer, and a response from a model. Please answer yes if the "
         "response contains the correct answer. Otherwise, answer no. If the response is equivalent to the correct "
         "answer or contains all the intermediate steps to get the correct answer, you should also answer yes. If the "
         "response only contains a subset of the information required by the answer, answer no. ")
_TAIL = "\n\nQuestion: {}\n\nCorrect Answer: {}\n\nModel Response: {}\n\nIs the model response correct? Answer yes or no only."
JUDGE = {
    "plain": _BASE + _TAIL,
    "temporal-reasoning": _BASE + (
        "In addition, do not penalize off-by-one errors for the number of days. If the question asks for the number "
        "of days/weeks/months, etc., and the model makes off-by-one errors (e.g., predicting 19 days when the answer "
        "is 18), the model's response is still correct. ") + _TAIL,
    "knowledge-update": (
        "I will give you a question, a correct answer, and a response from a model. Please answer yes if the response "
        "contains the correct answer. Otherwise, answer no. If the response contains some previous information along "
        "with an updated answer, the response should be considered as correct as long as the updated answer is the "
        "required answer." + _TAIL),
    "single-session-preference": (
        "I will give you a question, a rubric for desired personalized response, and a response from a model. Please "
        "answer yes if the response satisfies the desired response. Otherwise, answer no. The model does not need to "
        "reflect all the points in the rubric. The response is correct as long as it recalls and utilizes the user's "
        "personal information correctly.\n\nQuestion: {}\n\nRubric: {}\n\nModel Response: {}\n\nIs the model "
        "response correct? Answer yes or no only."),
    "abstention": (
        "I will give you an unanswerable question, an explanation, and a response from a model. Please answer yes if "
        "the model correctly identifies the question as unanswerable. The model could say that the information is "
        "incomplete, or some other information is given but the asked information is not.\n\nQuestion: {}\n\n"
        "Explanation: {}\n\nModel Response: {}\n\nDoes the model correctly identify the question as unanswerable? "
        "Answer yes or no only."),
}


def judge_prompt(item: dict, response: str) -> str:
    if item["question_id"].endswith("_abs"):
        key = "abstention"
    elif item["question_type"] in JUDGE:
        key = item["question_type"]
    else:
        key = "plain"
    return JUDGE[key].format(item["question"], item["answer"], response)


def iso(raw: str) -> str:
    """'2023/05/20 (Sat) 02:21' -> ISO 8601 in UTC (the dataset gives no zone)."""
    stamp = datetime.strptime(raw.split(" (")[0] + " " + raw.split(") ")[-1], "%Y/%m/%d %H:%M")
    return stamp.replace(tzinfo=timezone.utc).isoformat()


def stored_turns(turns):
    """The store skips empty messages and exact repeats of the previous block."""
    last = None
    for turn in turns:
        text = (turn.get("content") or "").strip()
        if text and (turn["role"], text) != last:
            last = (turn["role"], text)
            yield turn, text


def ingest(item: dict, qdir: Path, exe: Path, bin_sha: str) -> Path:
    """Feed the question's haystack through the hook; returns the memory root. Cached per binary."""
    snap = qdir / "snapshot"
    marker = snap / "ingested.json"
    if marker.exists():
        info = json.loads(marker.read_text(encoding="utf-8"))
        if info["binary_sha256"] != bin_sha:
            raise RuntimeError(f"ingest cache from another binary: {snap}")
        check_memory(snap)
        return snap / "memory"
    if snap.exists():
        raise RuntimeError(f"incomplete snapshot {snap}; use a new --out")
    tb = locomo.TbrainCLI(snap / "tbrain_home", snap / "memory", snap / "work" / PROJECT, PROJECT, exe)
    tb.init_project()
    expected_user = 0
    for n, (sid, date, turns) in enumerate(zip(item["haystack_session_ids"], item["haystack_dates"],
                                                 item["haystack_sessions"])):
        at = iso(date)
        session = f"lme-{n:03d}-{sid}"[:120]
        tb.hook("session_start", {"session_id": session, "cwd": str(tb.work_dir), "timestamp": at})
        for turn, text in stored_turns(turns):
            if turn["role"] == "user":
                tb.hook("user_prompt", {"session_id": session, "cwd": str(tb.work_dir), "prompt": text, "timestamp": at})
                expected_user += 1
            else:
                tb.hook("stop", {"session_id": session, "cwd": str(tb.work_dir),
                                 "last_assistant_message": text, "timestamp": at})
    listed = tb.list_sessions()
    actual_user = sum(s.get("user_blocks", 0) for s in listed.get("sessions", []))
    if actual_user != expected_user:
        raise RuntimeError(f"{item['question_id']}: ingested {actual_user}/{expected_user} user turns")
    seal_memory(snap)
    marker.write_text(json.dumps({"binary_sha256": bin_sha, "user_turns": expected_user,
                                  "sessions": len(item["haystack_sessions"])}), encoding="utf-8")
    return snap / "memory"


def run_one(item: dict, run_dir: Path, exe: Path, bin_sha: str, run_fp: str, args) -> dict:
    qdir = run_dir / "questions" / item["question_id"]
    qdir.mkdir(parents=True, exist_ok=True)
    try:
        mem = ingest(item, qdir, exe, bin_sha)
    except Exception as err:
        return {"question_id": item["question_id"], "type": item["question_type"], "status": "ingest_failed",
                "error": str(err)[:300]}
    qrec = {"question_id": item["question_id"], "conv_idx": 0, "sample_id": item["question_id"],
            "category": item["question_type"], "answer": str(item["answer"]),
            "question": f"(Today is {item['question_date']}.) {item['question']}"}
    # "Now" for the reader's tbrain calls is the question date, so "two weeks ago" resolves as asked.
    res = locomo.answer_one_question(qrec, qdir / "qa", mem, PROJECT, run_fp, args.max_turns, args.mem_budget,
                                     "none", locomo.MAX_TOKENS, exe,
                                     extra_env={"TBRAIN_NOW": iso(item["question_date"])})
    if res is None:
        return {"question_id": item["question_id"], "type": item["question_type"], "status": "stopped"}
    hyp = res.get("hypothesis", "")
    verdict, _, _ = locomo.llm_call([{"role": "user", "content": judge_prompt(item, hyp)}],
                                    qdir / "judge_cache", "judge", max_tokens=10)
    v_norm = verdict.strip().lower()
    first_tok = (v_norm.split()[0].strip(".,!?:;\"'()[]") if v_norm else "")
    strict_ok = first_tok == "yes"
    return {"question_id": item["question_id"], "type": item["question_type"],
            "abstention": item["question_id"].endswith("_abs"), "status": res.get("status"),
            "correct": "yes" in v_norm, "strict_correct": strict_ok, "raw_verdict": verdict.strip()[:60],
            "hypothesis": hyp, "answer": str(item["answer"]),
            "turns": res.get("turns"), "mem_tokens_est": res.get("mem_tokens_est")}


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--tbrain-exe", type=Path, required=True)
    ap.add_argument("--data", type=Path, required=True, help="longmemeval_s_cleaned.json")
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--tag", required=True)
    ap.add_argument("--per-type", type=int, default=0, help="stratified sample per question type; 0 = all 500")
    ap.add_argument("--workers", type=int, default=8)
    ap.add_argument("--max-turns", type=int, default=6)
    ap.add_argument("--mem-budget", type=int, default=16000)
    ap.add_argument("--model", default="openai/gpt-4o-mini")
    ap.add_argument("--max-cost-usd", type=float, default=1.0)
    args = ap.parse_args()

    locomo.MODEL = args.model
    locomo.PROVIDER_ORDER = ["Azure"]
    locomo.ALLOW_FALLBACKS = False
    locomo.MAX_COST_USD = args.max_cost_usd
    exe = args.tbrain_exe.resolve()
    raw = args.data.read_bytes()
    data = json.loads(raw)
    items = data
    if args.per_type:
        rng = random.Random(SEED)
        by_type = collections.defaultdict(list)
        for item in data:
            by_type[item["question_type"]].append(item)
        items = [x for t in TYPES for x in rng.sample(by_type[t], min(args.per_type, len(by_type[t])))]
    bin_sha = hashlib.sha256(exe.read_bytes()).hexdigest()[:16]
    run_fp = hashlib.sha256(json.dumps({"bin": bin_sha, "data": hashlib.sha256(raw).hexdigest()[:16],
                                        "model": args.model, "prompt": locomo.PROMPT_SHA256,
                                        "turns": args.max_turns, "budget": args.mem_budget},
                                       sort_keys=True).encode()).hexdigest()[:20]
    run_dir = args.out.resolve() / args.tag
    run_dir.mkdir(parents=True, exist_ok=True)
    spend_start = locomo.fetch_key_spend()
    print(f"START tag={args.tag} q={len(items)} bin={bin_sha} fp={run_fp} spend_start={spend_start}", flush=True)
    t0 = time.monotonic()
    rows = []
    with ThreadPoolExecutor(args.workers) as pool:
        futures = [pool.submit(run_one, item, run_dir, exe, bin_sha, run_fp, args) for item in items]
        for done, fut in enumerate(as_completed(futures), 1):
            rows.append(fut.result())
            if done % 10 == 0:
                print(f"  {done}/{len(items)} done, {round(time.monotonic() - t0)}s", flush=True)
    spend_end = locomo.fetch_key_spend()
    graded = [r for r in rows if "correct" in r]
    by = collections.defaultdict(list)
    for r in graded:
        by["abstention" if r["abstention"] else r["type"]].append(r["correct"])
    summary = {
        "tag": args.tag, "questions": len(items), "graded": len(graded),
        "accuracy": round(sum(r["correct"] for r in graded) / max(1, len(graded)), 4),
        "by_type": {k: {"n": len(v), "acc": round(sum(v) / len(v), 4)} for k, v in sorted(by.items())},
        "failed": [r for r in rows if "correct" not in r],
        "spend_usd": None if spend_start is None or spend_end is None else round(spend_end - spend_start, 4),
        "seconds": round(time.monotonic() - t0), "binary_sha256": bin_sha, "run_fingerprint": run_fp,
    }
    (run_dir / "rows.jsonl").write_text("\n".join(json.dumps(r, ensure_ascii=False) for r in rows), encoding="utf-8")
    (run_dir / "summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(summary, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    sys.exit(main())
