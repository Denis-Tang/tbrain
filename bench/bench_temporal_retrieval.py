"""Offline retrieval check on LongMemEval: does `tbrain search` put the evidence sessions on top?

No LLM is called. Each question's haystack is ingested once through the real hook path (same as
bench_longmemeval.py), then each candidate binary searches with the question text as the query and
`TBRAIN_NOW` set to the question date. The score is where the answer sessions land in the ranked
session list: recall_any@k (at least one evidence session in the top k), recall_all@k and MRR.

    python bench/bench_temporal_retrieval.py --data longmemeval_s_cleaned.json --out D:/TbrainBench/retrieval \
        --ingest-exe <tbrain.exe> --search base=<tbrain.exe> --search new=<tbrain.exe> --types temporal-reasoning

This is a proxy: the reader writes its own queries in the end-to-end bench. Use it to catch
regressions and to compare retrieval changes for free before paying for an end-to-end run.
"""
from __future__ import annotations

import argparse
import collections
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
from pathlib import Path

import bench_longmemeval as lme
from replay import check_memory

HOST_ID = re.compile(r"^- host_session_id: `lme-\d{3}-(.+)`$", re.M)


def session_map(memory: Path) -> dict[str, str]:
    """Tbrain session id -> dataset session id, read from the stored transcripts."""
    out = {}
    for path in (memory / lme.PROJECT / "sessions").rglob("*.md"):
        head = path.read_text(encoding="utf-8")[:2000]
        m = HOST_ID.search(head)
        if m:
            out[path.stem] = m.group(1)
    return out


def now_of(item: dict) -> str:
    return lme.iso(item["question_date"])


def user_evidence(item: dict) -> set[tuple[str, str, str]]:
    """Gold user messages, following the same turn numbering as lme.ingest."""
    gold = set()
    for sid, turns in zip(item['haystack_session_ids'], item['haystack_sessions']):
        if sid not in item['answer_session_ids']:
            continue
        users = ((t, text) for t, text in lme.stored_turns(turns) if t['role'] == 'user')
        for n, (turn, text) in enumerate(users, 1):
            if turn.get('has_answer'):
                gold.add((sid, f'U{n}', text))
    return gold


def search(exe: Path, snap: Path, query: str, now: str, limit: int) -> list[dict]:
    env = dict(os.environ, TBRAIN_HOME=str(snap / "tbrain_home"), TBRAIN_ROLE="commander",
               TBRAIN_DISABLE_PUSH_RECALL="1", TBRAIN_NOW=now, TBRAIN_TZ="UTC")
    proc = subprocess.run([str(exe), "search", "--project", lme.PROJECT, "--query", query, "--json",
                           "--limit", str(limit)], capture_output=True, env=env, cwd=snap / "work" / lme.PROJECT)
    if proc.returncode != 0:
        raise RuntimeError(proc.stderr.decode("utf-8", "replace")[:400])
    res = json.loads(proc.stdout.decode("utf-8"))
    return res.get("hits", []) + res.get("partial_hits", [])


def score(ranked: list[str], gold: set[str], ks: list[int]) -> dict:
    row = {}
    for k in ks:
        top = set(ranked[:k])
        row[f"any@{k}"] = bool(top & gold)
        row[f"all@{k}"] = gold <= top
    first = next((i for i, s in enumerate(ranked) if s in gold), None)
    row["rr"] = 0.0 if first is None else 1.0 / (first + 1)
    return row


class NotCached(Exception):
    pass


def run_one(item, out: Path, ingest_exe: Path, ingest_sha: str, searchers: dict, ks: list[int],
            only_cached: bool = False) -> dict:
    qdir = out / "questions" / item["question_id"]
    if only_cached and not (qdir / "snapshot" / "ingested.json").exists():
        raise NotCached(item["question_id"])
    qdir.mkdir(parents=True, exist_ok=True)
    memory = lme.ingest(item, qdir, ingest_exe, ingest_sha)
    snap = memory.parent
    ids = session_map(memory)
    gold_src = set(item["answer_session_ids"])
    gold = {tid for tid, src in ids.items() if src in gold_src}
    row = {"question_id": item["question_id"], "type": item["question_type"], "question": item["question"],
           "gold": len(gold)}
    evidence = user_evidence(item)
    for name, exe in searchers.items():
        hits = search(exe, snap, item["question"], now_of(item), max(ks))
        ranked = list(dict.fromkeys(h['session_id'] for h in hits))
        row[name] = score(ranked, gold, ks)
        if evidence:
            full = {(ids[h['session_id']], w['block_id'], w['excerpt'].strip())
                    for h in hits for w in h.get('windows', [])
                    if w.get('role') == 'user' and not w.get('truncated')}
            row[name]['user_full'] = evidence <= full
        row[name]["top"] = [ids.get(s, s) for s in ranked[:max(ks)]]
    check_memory(snap)
    return row


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--data", type=Path, required=True)
    ap.add_argument("--out", type=Path, required=True, help="snapshot cache directory, reused across runs")
    ap.add_argument("--ingest-exe", type=Path, required=True)
    ap.add_argument("--search", action="append", default=[], help="name=path/to/tbrain.exe, repeatable")
    ap.add_argument("--types", nargs="*", default=lme.TYPES)
    ap.add_argument("--per-type", type=int, default=0)
    ap.add_argument("--workers", type=int, default=8)
    ap.add_argument("--k", type=int, nargs="*", default=[1, 3, 5, 10])
    ap.add_argument("--tag", default=datetime.now().strftime("%Y%m%d_%H%M%S"))
    ap.add_argument("--only-cached", action="store_true", help="score only questions already ingested")
    args = ap.parse_args()

    searchers = {}
    for spec in args.search:
        name, _, path = spec.partition("=")
        searchers[name] = Path(path).resolve()
    ingest_exe = args.ingest_exe.resolve()
    ingest_sha = hashlib.sha256(ingest_exe.read_bytes()).hexdigest()[:16]
    data = json.loads(args.data.read_bytes())
    items = [x for x in data if x["question_type"] in args.types and x["answer_session_ids"]]
    if args.per_type:
        import random
        rng = random.Random(lme.SEED)
        by = collections.defaultdict(list)
        for x in items:
            by[x["question_type"]].append(x)
        items = [x for t in args.types for x in rng.sample(by[t], min(args.per_type, len(by[t])))]
    out = args.out.resolve()
    print(f"START q={len(items)} ingest={ingest_sha} search={list(searchers)}", flush=True)
    t0 = time.monotonic()
    rows, failed = [], []
    with ThreadPoolExecutor(args.workers) as pool:
        futures = {pool.submit(run_one, x, out, ingest_exe, ingest_sha, searchers, args.k, args.only_cached): x
                   for x in items}
        skipped = 0
        for n, fut in enumerate(futures, 1):
            try:
                rows.append(fut.result())
            except NotCached:
                skipped += 1
            except Exception as err:  # keep going; report at the end
                failed.append({"question_id": futures[fut]["question_id"], "error": str(err)[:300]})
            if n % 10 == 0:
                print(f"  {n}/{len(items)} {round(time.monotonic() - t0)}s", flush=True)

    summary = {"tag": args.tag, "questions": len(items), "scored": len(rows), "skipped": skipped, "failed": failed,
               "seconds": round(time.monotonic() - t0), "by_searcher": {}}
    for name in searchers:
        per = collections.defaultdict(list)
        for r in rows:
            per[r["type"]].append(r[name])
            per["ALL"].append(r[name])
        summary["by_searcher"][name] = {
            t: {"n": len(v), "user_full_n": sum('user_full' in x for x in v),
                "user_full_pass": sum(x.get('user_full', False) for x in v),
                **{m: round(sum(x[m] for x in v) / len(v), 4)
                   for m in v[0] if m not in ('top', 'user_full')}} for t, v in sorted(per.items())}
    if len(searchers) >= 2:
        a, b = list(searchers)[:2]
        k = 5 if 5 in args.k else args.k[0]
        m = f"any@{k}"
        summary["paired"] = {
            "metric": m, "base": a, "new": b,
            "only_base": [r["question_id"] for r in rows if r[a][m] and not r[b][m]],
            "only_new": [r["question_id"] for r in rows if r[b][m] and not r[a][m]],
        }
    run_dir = out / "runs" / args.tag
    run_dir.mkdir(parents=True, exist_ok=True)
    (run_dir / "rows.jsonl").write_text("\n".join(json.dumps(r, ensure_ascii=False) for r in rows), encoding="utf-8")
    (run_dir / "summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({k: v for k, v in summary.items() if k != "failed"}, ensure_ascii=False, indent=2))
    print(f"failed: {len(failed)}")


if __name__ == "__main__":
    sys.exit(main())
