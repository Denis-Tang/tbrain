"""10-question Oracle Evidence Control on gpt-4o-mini (Azure).
Feeds ONLY the exact raw evidence sessions from locomo10.json directly to gpt-4o-mini (single-turn, no Tbrain)
to measure pure model ceiling vs Tbrain retrieval/protocol gap.
"""
from __future__ import annotations

import argparse
import re

import bench_locomo_openrouter as blo
from bench_support import (
    ROOT, RESULTS, add_paths, add_sampling, check_sampling, group_summary, load_json,
    require_file, write_json,
)


def format_session(conv_obj: dict, sn: int) -> str:
    dt = conv_obj.get(f"session_{sn}_date_time", "")
    turns = conv_obj.get(f"session_{sn}", [])
    lines = [f"=== Session {sn} ({dt}) ==="]
    for t in turns:
        spk = t.get("speaker", "")
        txt = t.get("text", "")
        cap = t.get("blip_caption", "")
        line = f"{spk}: {txt}"
        if cap:
            line += f" [Photo caption: {cap}]"
        lines.append(line)
    return "\n".join(lines)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    add_paths(ap, locomo=True, out=RESULTS / "oracle")
    add_sampling(ap)
    args = ap.parse_args()
    check_sampling(ap, args)
    dataset = require_file(ap, args.locomo, "--locomo", "LOCOMO_JSON")
    data = load_json(dataset)
    qids = set(load_json(ROOT / "dev_oracle10_qids.json"))
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    records = blo.build_question_records(data)
    selected = [r for r in records if r["question_id"] in qids]

    out_rows = []
    for r, rep in ((r, rep) for r in selected for rep in range(1, args.reps + 1)):
        conv_obj = data[r["conv_idx"]]["conversation"]
        m_q = re.search(r"_q(\d+)$", r["question_id"])
        qa = data[r["conv_idx"]]["qa"][int(m_q.group(1))]
        ev_sessions = sorted(blo.gold_evidence(qa, conv_obj))
        if not ev_sessions:
            # For Cat 5 without evidence sessions, skip oracle (cannot feed entire 30-session history as "minimal evidence")
            out_rows.append({
                "question_id": r["question_id"],
                "status": "not_run",
                "rep": rep,
                "category": r["category"],
                "question": r["question"],
                "answer": r.get("answer"),
                "adversarial_answer": r.get("adversarial_answer"),
                "evidence_sessions": [],
                "oracle_answer": "[SKIPPED: Cat 5 has no ground-truth evidence session]",
                "cost": 0.0,
            })
            continue

        ctx = "\n\n".join(format_session(conv_obj, sn) for sn in ev_sessions)
        messages = [
            {
                "role": "system",
                "content": (
                    "Answer the question strictly based on the provided conversation excerpts. "
                    "Do not guess or invent unsupported facts. Give a concise, direct answer."
                ),
            },
            {
                "role": "user",
                "content": f"{ctx}\n\nQuestion: {r['question']}",
            },
        ]
        raw, usage, _ = blo.llm_call(messages, out / "oracle_cache" / r["question_id"], "oracle",
                                     max_tokens=512, temperature=args.temperature, rep=rep)
        ans = raw.strip()
        out_rows.append({
            "question_id": r["question_id"],
            "status": "complete",
            "rep": rep,
            "category": r["category"],
            "question": r["question"],
            "answer": r.get("answer"),
            "adversarial_answer": r.get("adversarial_answer"),
            "evidence_sessions": ev_sessions,
            "oracle_answer": ans,
            "usage": usage,
        })

    write_json(out / "oracle10.json", {
        "total_cost": round(blo.COST_USD, 6), "temperature": args.temperature, "reps": args.reps,
        "by_category": group_summary(
            out_rows, lambda r: f"cat{r['category']}", lambda r: r["question_id"],
            {"answered": lambda r: bool(r["oracle_answer"])},
            {"answer": lambda r: " ".join(r["oracle_answer"].casefold().split())},
        ),
        "rows": out_rows,
    })
    print(f"ORACLE10_DONE count={len(out_rows)} cost=${blo.COST_USD:.5f}")


if __name__ == "__main__":
    main()
