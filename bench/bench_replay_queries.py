"""Replay the searches real readers made in earlier paid runs against two binaries. No model calls.

Every `search` action in the saved traces is re-run, with the same arguments, against a read-only
snapshot by each binary. Per question we keep the best rank any evidence session reached across
its searches, whether all evidence sessions appeared, and (LoCoMo "when" questions) whether the
gold date was shown as a message date or a resolved `dates` entry. This is closer to real use than
searching with the question text, but the readers wrote these queries without the new startup
hint, so it says nothing about whether readers would phrase queries differently.

    python bench/bench_replay_queries.py --base <tbrain.exe> --new <tbrain.exe> --out <report.json>
"""
from __future__ import annotations

import argparse
import collections
import glob
import json
import os
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
from pathlib import Path

import bench_locomo_dates as dates_check
from replay import check_memory

ROOT = Path("D:/TbrainBench")
LOCOMO_DATA = ROOT / "eval-v24-openrouter/locomo10.json"
LOCOMO_SNAP = ROOT / "eval-v27/v27readfix_n100/snapshots/nodream_e82ffa3f372703f5"
LOCOMO_RUNS = ["v27readfix_n100", "v27fix_n100", "v27_n100", "v24bin_n100_again"]
LME_DATA = ROOT / "longmemeval/longmemeval_s_cleaned.json"
LME_SNAPS = ROOT / "retrieval/questions"
LME_RUNS = ["lme_pilot60"]
HOST = re.compile(r"^- host_session_id: `([^`]+)`$", re.M)


def host_ids(memory: Path) -> dict[str, str]:
    out = {}
    for path in memory.rglob("sessions/*/*.md"):
        m = HOST.search(path.read_text(encoding="utf-8")[:2000])
        if m:
            out[path.stem] = m.group(1)
    return out


def run_search(exe: str, snap: Path, project: str, argv: list[str], now: str | None) -> dict:
    env = dict(os.environ, TBRAIN_HOME=str(snap / "tbrain_home"), TBRAIN_ROLE="commander",
               TBRAIN_DISABLE_PUSH_RECALL="1", TBRAIN_TZ="UTC")
    if now:
        env["TBRAIN_NOW"] = now
    args = list(argv)
    args[args.index("--project") + 1] = project
    proc = subprocess.run([exe, *args], capture_output=True, env=env, cwd=snap / "work" / project)
    if proc.returncode != 0:
        return {"error": proc.stderr.decode("utf-8", "replace")[:200]}
    return json.loads(proc.stdout.decode("utf-8"))


def judge(res: dict, ids: dict, gold_hosts: set, gold_span, exact) -> dict:
    hits = res.get("hits", []) + res.get("partial_hits", [])
    ranked = [ids.get(h["session_id"]) for h in hits]
    ranks = [i for i, h in enumerate(ranked) if h in gold_hosts]
    out = {"rank": ranks[0] + 1 if ranks else None, "all": gold_hosts <= set(ranked),
           "time_words": [m["text"] for m in (res.get("time_window") or {}).get("mentions", [])]}
    if gold_span:
        windows = [w for h in hits[:3] for w in h["windows"]]
        said, resolved = dates_check.shown_dates(windows)
        out["date_said"] = dates_check.hits(gold_span, said, exact)
        out["date_any"] = dates_check.hits(gold_span, said + resolved, exact)
    return out


def questions():
    """(run, question_id, snapshot, project, now, gold_hosts, gold_span, exact, searches)"""
    convs = json.loads(LOCOMO_DATA.read_text(encoding="utf-8"))
    by_sample = {c["sample_id"]: (i, c) for i, c in enumerate(convs)}
    for run in LOCOMO_RUNS:
        for f in sorted(glob.glob(str(ROOT / "eval-v27" / run / "questions/*/rep_*/result.json"))):
            r = json.loads(Path(f).read_text(encoding="utf-8"))
            sample, q = r["question_id"].rsplit("_q", 1)
            ci, conv = by_sample[sample]
            qa = conv["qa"][int(q)]
            assert qa["question"] == r["question"], f
            gold_hosts = {f"loc-c{ci:02d}-s{int(e.split(':')[0][1:]):02d}" for e in qa.get("evidence", [])
                          if re.match(r"^D\d+:", e)}
            span = dates_check.gold_span(qa.get("answer")) if qa.get("category") == 2 else None
            exact = span is not None and dates_check.GOLD.match(str(qa["answer"])) is not None
            yield (run, r["question_id"], f"locomo-c{ci}", LOCOMO_SNAP / f"conv_{ci:02d}", f"locomo-c{ci:02d}",
                   None, gold_hosts, span, exact, searches(r))
    lme = {x["question_id"]: x for x in json.loads(LME_DATA.read_bytes())}
    for run in LME_RUNS:
        for f in sorted(glob.glob(str(ROOT / "eval-v27" / run / "questions/*/qa/result.json"))):
            r = json.loads(Path(f).read_text(encoding="utf-8"))
            item = lme[r["question_id"]]
            q_date = datetime.strptime(item["question_date"].split(" (")[0] + " " + item["question_date"].split(") ")[-1],
                                       "%Y/%m/%d %H:%M").strftime("%Y-%m-%dT%H:%M:00Z")
            yield (run, r["question_id"], item["question_type"], LME_SNAPS / r["question_id"] / "snapshot", "lme",
                   q_date, set(item["answer_session_ids"]), None, False, searches(r))


def searches(result: dict) -> list[list[str]]:
    return [t["tool"]["command"]["argv"] for t in result.get("trace", [])
            if isinstance(t.get("action"), dict) and t["action"].get("action") == "search"
            and t.get("tool", {}).get("command", {}).get("argv")]


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--base", required=True)
    ap.add_argument("--new", required=True)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--workers", type=int, default=6)
    args = ap.parse_args()
    items = list(questions())
    id_cache: dict[Path, dict] = {}

    def one(item):
        run, qid, kind, snap, project, now, gold_hosts, span, exact, calls = item
        if snap not in id_cache:
            id_cache[snap] = host_ids(snap / "memory")
        ids = id_cache[snap]
        if run in LME_RUNS:  # LongMemEval host ids carry an "lme-NNN-" prefix
            ids = {k: v.split("-", 2)[-1] for k, v in ids.items()}
        row = {"run": run, "question_id": qid, "kind": kind, "searches": len(calls), "calls": []}
        for argv in calls:
            call = {"query": argv[argv.index("--query") + 1]}
            for name, exe in (("base", args.base), ("new", args.new)):
                res = run_search(exe, snap, project, argv, now)
                call[name] = {"error": res["error"]} if "error" in res else judge(res, ids, gold_hosts, span, exact)
            row["calls"].append(call)
        return row

    with ThreadPoolExecutor(args.workers) as pool:
        rows = list(pool.map(one, items))
    for snap in id_cache:
        check_memory(snap)

    def best(row, name, key):
        vals = [c[name].get(key) for c in row["calls"] if "error" not in c[name]]
        if key == "rank":
            vals = [v for v in vals if v]
            return min(vals) if vals else None
        return any(vals) if vals else False

    report = {}
    for group in sorted({(r["run"]) for r in rows}):
        rs = [r for r in rows if r["run"] == group and r["calls"]]
        calls = [c for r in rs for c in r["calls"]]
        g = {"questions": len(rs), "searches": len(calls),
             "searches_with_time_words": sum(bool(c["new"].get("time_words")) for c in calls),
             "errors": sum("error" in c["base"] or "error" in c["new"] for c in calls)}
        for name in ("base", "new"):
            ranks = [best(r, name, "rank") for r in rs]
            g[name] = {"evidence_rank1": sum(x == 1 for x in ranks), "evidence_top3": sum(x is not None and x <= 3 for x in ranks),
                       "evidence_any": sum(x is not None for x in ranks), "all_evidence": sum(best(r, name, "all") for r in rs)}
            dated = [r for r in rs if r["calls"] and "date_any" in r["calls"][0][name]]
            if dated:
                g[name]["when_questions"] = len(dated)
                g[name]["date_shown_said"] = sum(best(r, name, "date_said") for r in dated)
                g[name]["date_shown_any"] = sum(best(r, name, "date_any") for r in dated)
        changed = []
        for r in rs:
            b, n = best(r, "base", "rank"), best(r, "new", "rank")
            if b != n:
                changed.append({"question_id": r["question_id"], "base_rank": b, "new_rank": n,
                                "time_words": sorted({w for c in r["calls"] for w in c["new"].get("time_words", [])})})
        g["rank_changed"] = changed
        report[group] = g
    args.out.write_text(json.dumps({"report": report, "rows": rows}, ensure_ascii=False, indent=1), encoding="utf-8")
    for group, g in report.items():
        print(f"== {group}: {g['questions']} questions, {g['searches']} searches, "
              f"{g['searches_with_time_words']} with time words, errors {g['errors']}")
        for name in ("base", "new"):
            print(f"   {name}: {json.dumps(g[name], ensure_ascii=False)}")
        better = sum(1 for c in g["rank_changed"] if c["new_rank"] and (not c["base_rank"] or c["new_rank"] < c["base_rank"]))
        print(f"   best evidence rank changed on {len(g['rank_changed'])} questions: better {better}, worse {len(g['rank_changed']) - better}")


if __name__ == "__main__":
    sys.exit(main())
