"""Offline LoCoMo check: for "When did ..." questions, is the gold date shown in the search results?

No LLM is called. For each category-2 question with a day-precise gold answer ("7 May 2023"), every
binary searches the ingested conversation with the question text. A question counts as
"date shown" when the gold date appears in the top-k hits, either as a message's own date or (for
binaries that have them) as a resolved date in a window's `dates`. "said only" counts message dates
alone, which is what a reader had before resolved dates existed.

    python bench/bench_locomo_dates.py --data locomo10.json --snapshots <dir with conv_NN> \
        --search base=<tbrain.exe> --search new=<tbrain.exe>
"""
from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from datetime import date, timedelta
from pathlib import Path

from replay import check_memory

MONTHS = {m: i for i, m in enumerate(["january", "february", "march", "april", "may", "june", "july", "august",
                                      "september", "october", "november", "december"], 1)}
GOLD = re.compile(r"^\s*(\d{1,2}) (" + "|".join(MONTHS) + r"),? (\d{4})\s*$", re.I)


WEEKDAYS = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"]
RELATIVE = re.compile(r"^\s*(?:on )?the (day|week|weekend|" + "|".join(WEEKDAYS) + r") before (.+?)\s*$", re.I)


def gold_span(answer) -> tuple[date, date] | None:
    """Gold answer as an inclusive day span, computed here independently of Tbrain's parser.
    "7 May 2023" is one day; "the sunday before 25 May 2023" the latest Sunday before it;
    "the week before X" any day of the 13 before X, since annotators wrote it for "last week"."""
    text = str(answer)
    m = GOLD.match(text)
    if m:
        d = date(int(m[3]), MONTHS[m[2].lower()], int(m[1]))
        return d, d
    m = RELATIVE.match(text)
    if not m:
        return None
    ref = GOLD.match(m[2])
    if not ref:
        return None
    d = date(int(ref[3]), MONTHS[ref[2].lower()], int(ref[1]))
    unit = m[1].lower()
    if unit == "day":
        return d - timedelta(1), d - timedelta(1)
    if unit == "week":
        return d - timedelta(13), d - timedelta(1)
    if unit == "weekend":
        sun = d - timedelta((d.weekday() - 6) % 7 or 7)
        return sun - timedelta(1), sun
    back = (d.weekday() - WEEKDAYS.index(unit)) % 7 or 7
    return d - timedelta(back), d - timedelta(back)


def shown_dates(hit_windows: list[dict]) -> tuple[list, list]:
    said, resolved = [], []
    for w in hit_windows:
        d = date.fromisoformat(w["timestamp"][:10])
        said.append((d, d))
        for note in w.get("dates", []):
            a, _, b = note["date"].partition("..")
            resolved.append((date.fromisoformat(a), date.fromisoformat(b or a)))
    return said, resolved


def hits(gold: tuple[date, date], spans: list, exact: bool) -> bool:
    """Exact golds need that very day shown; relative golds need a shown span inside the gold span."""
    g0, g1 = gold
    return any(g0 <= a and b <= g1 for a, b in spans) if not exact else any(a == b == g0 for a, b in spans)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--data", type=Path, required=True)
    ap.add_argument("--snapshots", type=Path, required=True)
    ap.add_argument("--search", action="append", required=True, help="name=path/to/tbrain.exe")
    ap.add_argument("--k", type=int, default=3)
    args = ap.parse_args()
    convs = json.loads(args.data.read_text(encoding="utf-8"))
    searchers = dict(spec.partition("=")[::2] for spec in args.search)
    tally = {name: {"said": 0, "any": 0} for name in searchers}
    rows, n, n_exact = [], 0, 0
    for ci, conv in enumerate(convs):
        snap = args.snapshots / f"conv_{ci:02d}"
        project = f"locomo-c{ci:02d}"
        for q in conv["qa"]:
            gold = gold_span(q.get("answer")) if q.get("category") == 2 else None
            if gold is None:
                continue
            n += 1
            exact = GOLD.match(str(q["answer"])) is not None
            n_exact += exact
            row = {"conv": ci, "question": q["question"], "gold": str(q["answer"])}
            for name, exe in searchers.items():
                env = dict(os.environ, TBRAIN_HOME=str(snap / "tbrain_home"), TBRAIN_ROLE="commander",
                           TBRAIN_DISABLE_PUSH_RECALL="1", TBRAIN_TZ="UTC")
                out = subprocess.run([exe, "search", "--project", project, "--query", q["question"], "--json"],
                                     capture_output=True, env=env, cwd=snap / "work" / project, check=True)
                res = json.loads(out.stdout.decode("utf-8"))
                windows = [w for h in res.get("hits", [])[:args.k] for w in h["windows"]]
                said, resolved = shown_dates(windows)
                row[name] = {"said": hits(gold, said, exact), "any": hits(gold, said + resolved, exact)}
                tally[name]["said"] += row[name]["said"]
                tally[name]["any"] += row[name]["any"]
            rows.append(row)
        check_memory(snap)
    print(f"temporal questions with a checkable gold: {n} ({n_exact} exact days, {n - n_exact} relative) (top {args.k} hits)")
    for name, t in tally.items():
        print(f"  {name:6s} gold date as a message date {t['said']:3d} ({t['said'] / n:.1%})   "
              f"as message or resolved date {t['any']:3d} ({t['any'] / n:.1%})")
    names = list(searchers)
    if len(names) == 2:
        a, b = names
        gained = [r for r in rows if r[b]["any"] and not r[a]["any"]]
        lost = [r for r in rows if r[a]["any"] and not r[b]["any"]]
        print(f"  {b} shows the date where {a} does not: {len(gained)}; the reverse: {len(lost)}")
        for r in gained[:8]:
            print("    +", r["gold"], r["question"])
        for r in lost[:8]:
            print("    -", r["gold"], r["question"])


if __name__ == "__main__":
    sys.exit(main())
