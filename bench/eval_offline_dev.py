"""Zero-cost offline diagnostic check on Dev conversations + stratified Dev-50 / Holdout-40 split generator.

Strict anti-overfitting guarantee:
- DEV_CONVS = [0, 1, 3, 6, 7, 8, 9] (all conversations previously touched during smoke/n20)
- HOLDOUT_CONVS = [2, 4, 5] (3 untouched conversations with all 5 categories; NEVER inspected here!)
"""
from __future__ import annotations

import argparse
import collections
import hashlib
import json
import random
import re
from contextlib import ExitStack

import bench_locomo_openrouter as blo
from bench_support import RESULTS, TOOL_CHAR_CAP, add_paths, require_file, write_json
from replay import probe_copy

DEV_CONVS = [0, 1, 3, 6, 7, 8, 9]
HOLDOUT_CONVS = [2, 4, 5]

STOPWORDS = {
    "what", "when", "where", "who", "whom", "whose", "which", "why", "how", "did", "does", "do",
    "was", "were", "is", "are", "be", "been", "being", "has", "have", "had", "the", "a", "an",
    "in", "on", "at", "to", "for", "of", "with", "about", "from", "by", "as", "into", "that",
    "this", "these", "those", "and", "or", "but", "not", "so", "if", "then", "than", "after",
    "before", "during", "between", "her", "his", "their", "she", "he", "they", "them", "it",
    "its", "would", "could", "should", "can", "will", "just", "also", "very", "much", "many",
    "some", "any", "all", "both", "each", "more", "most", "other", "such", "only", "same",
    "kind", "type", "sort", "thing", "things", "like", "likely", "might", "ever", "since",
}


def question_to_query(q: str) -> str:
    toks = re.findall(r"[A-Za-z0-9'\-]+", q)
    kept = [t.strip("'") for t in toks if len(t.strip("'")) >= 2 and t.lower().strip("'") not in STOPWORDS]
    return " ".join(kept[:10]) if kept else q


def build_records(data: list[dict]) -> list[dict]:
    records = []
    for cidx, conv in enumerate(data):
        sid = conv.get("sample_id") or f"conv-{cidx:02d}"
        for qidx, qa in enumerate(conv["qa"]):
            evidence_sessions = sorted(blo.evidence_ids(qa))
            records.append({
                "question_id": f"{sid}_q{qidx:03d}",
                "conv_idx": cidx,
                "sample_id": sid,
                "category": int(qa["category"]),
                "question": qa["question"],
                "evidence_sessions": evidence_sessions,
                "qa": qa,
            })
    return records


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    add_paths(ap, tbrain=True, locomo=True, out=RESULTS / "offline_dev")
    args = ap.parse_args()
    exe = require_file(ap, args.tbrain_exe, "--tbrain-exe", "TBRAIN_EXE")
    dataset = require_file(ap, args.locomo, "--locomo", "LOCOMO_JSON")
    raw_data = dataset.read_bytes()
    data_sha = hashlib.sha256(raw_data).hexdigest()
    if data_sha != blo.EXPECTED_DATA_SHA256:
        ap.error(f"locomo10.json SHA-256 mismatch: {data_sha}")
    data = json.loads(raw_data)
    out_dir = args.out.resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    bin_sha = hashlib.sha256(exe.read_bytes()).hexdigest()[:16]
    records = build_records(data)

    # 1. Generate frozen Dev-50 (10 per category from DEV_CONVS) and Holdout-40 (8 per category from HOLDOUT_CONVS)
    rng = random.Random(2026121101)
    dev_by_cat = collections.defaultdict(list)
    hold_by_cat = collections.defaultdict(list)
    for r in records:
        if r["conv_idx"] in DEV_CONVS:
            dev_by_cat[r["category"]].append(r)
        else:
            hold_by_cat[r["category"]].append(r)

    dev50 = []
    for c in range(1, 6):
        pool = sorted(dev_by_cat[c], key=lambda x: x["question_id"])
        dev50.extend(rng.sample(pool, 10))
    dev50.sort(key=lambda x: x["question_id"])

    hold40 = []
    for c in range(1, 6):
        pool = sorted(hold_by_cat[c], key=lambda x: x["question_id"])
        hold40.extend(rng.sample(pool, 8))
    hold40.sort(key=lambda x: x["question_id"])

    # Also pick 10 oracle-control qids from dev50 (2 per category)
    oracle10 = []
    for c in range(1, 6):
        c_pool = [r for r in dev50 if r["category"] == c]
        oracle10.extend(c_pool[:2])
    oracle10.sort(key=lambda x: x["question_id"])

    split_dir = out_dir / "splits"
    split_dir.mkdir(exist_ok=True)
    for name, rows in (("dev50", dev50), ("holdout40", hold40), ("dev_oracle10", oracle10)):
        write_json(split_dir / f"{name}_qids.json", [r["question_id"] for r in rows])

    # Run fixed queries on scratch copies, using the same per-tool budget as the reader.
    ingest_root = out_dir / "snapshots" / f"nodream_{bin_sha}"
    stats = collections.defaultdict(collections.Counter)
    misses = []
    with ExitStack() as copies:
        snap_info = {}
        for cidx in DEV_CONVS:
            cdir = ingest_root / f"conv_{cidx:02d}"
            _, project, info = blo.ensure_conv_ingested(cidx, data[cidx], cdir, bin_sha,
                                                        configure_llm=False, exe=exe)
            mapping = blo.session_number_map(project, cidx)
            if len(mapping) != info["sessions"]:
                raise ValueError(f"Incomplete session id mapping for conversation {cidx}")
            copied = copies.enter_context(probe_copy(cdir, out_dir))
            tb = blo.TbrainCLI(copied / "diagnostic_home", copied / "memory", copied / "diagnostic_work",
                               project.name, exe)
            tb.init_project()
            snap_info[cidx] = tb, mapping

        for r in dev50:
            if r["category"] == 5 or not r["evidence_sessions"]:
                continue
            tb, mapping = snap_info[r["conv_idx"]]
            q = question_to_query(r["question"])
            action = {"query": q, "mode": "any", "group_by": "session", "limit": 8}
            _, tool = tb.tool("search", action, TOOL_CHAR_CAP)
            if tool["error"]:
                raise RuntimeError(f"Tbrain search failed for {r['question_id']}")
            hit_rows = json.loads(tb.last_stdout).get("hits", [])
            hits = [row["session_id"] for row in hit_rows]
            gold = {mapping[number] for number in r["evidence_sessions"]}
            delivered = set(tool["delivered"]["retrieval_session_ids"])
            gold_evidence = blo.gold_evidence(r["qa"], data[r["conv_idx"]]["conversation"])
            blocks = {(mapping[number], block) for number, ids in gold_evidence.items() for block in ids}
            delivered_blocks = {tuple(pair) for pair in tool["delivered"]["session_blocks_with_text"]}
            st = stats[r["category"]]
            st["n"] += 1
            for k in (5, 8):
                retrieved = set(hits[:k])
                st[f"any@{k}"] += bool(gold & retrieved)
                st[f"full@{k}"] += gold <= retrieved
            st["cov@8"] += len(gold & set(hits[:8])) / len(gold)
            st["delivered_any@8"] += bool(gold & delivered)
            st["delivered_full@8"] += gold <= delivered
            if blocks:
                st["block_n"] += 1
                st["delivered_all_gold_blocks@8"] += blocks <= delivered_blocks
            if not gold <= set(hits[:8]) or not gold <= delivered:
                misses.append({
                    "question_id": r["question_id"], "category": r["category"], "query": q,
                    "evidence_sessions": r["evidence_sessions"],
                    "hits_top8": [number for sid in hits[:8] for number, mapped in mapping.items() if sid == mapped],
                    "retrieved_full@8": gold <= set(hits[:8]),
                    "delivered_gold_sessions": sorted(gold & delivered), "tool": tool,
                })

    def rates(st):
        return {**{k: round(st[k] / st["n"], 3) for k in (
                    "any@5", "full@5", "any@8", "full@8", "cov@8",
                    "delivered_any@8", "delivered_full@8")},
                "n": st["n"], "block_n": st["block_n"],
                "delivered_all_gold_blocks@8": (
                    round(st["delivered_all_gold_blocks@8"] / st["block_n"], 3)
                    if st["block_n"] else None)}

    total = collections.Counter()
    summary = {}
    for cat, st in sorted(stats.items()):
        summary[f"cat{cat}"] = rates(st)
        total.update(st)
    summary["overall_cat1_4"] = rates(total)
    report = {
        "binary_sha256": bin_sha,
        "dev_convs": DEV_CONVS,
        "holdout_convs_untouched": HOLDOUT_CONVS,
        "dev50_count": len(dev50),
        "holdout40_count": len(hold40),
        "offline_recall_dev50_cat1_4": summary,
        "misses_at_8": [row for row in misses if not row["retrieved_full@8"]],
        "delivery_misses_at_8": [row for row in misses if len(row["delivered_gold_sessions"]) < len(row["evidence_sessions"])],
    }
    write_json(out_dir / "offline_dev50_report.json", report)
    print("OFFLINE_RECALL_SUMMARY:", json.dumps(summary, ensure_ascii=False, indent=2))
    print(f"MISSES_AT_8_COUNT: {len(report['misses_at_8'])} / {total['n']}")


if __name__ == "__main__":
    main()
