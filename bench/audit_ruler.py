"""Offline audit of the 2026-12-25 Ruler study. No network or model calls."""
import argparse
from collections import Counter
from fractions import Fraction
from hashlib import sha256
import json
from pathlib import Path
from statistics import mean

DATA = Path(__file__).resolve().parents[1] / 'docs/eval/2026-12-26-ruler-audit.json'
ARMS = ('N0', 'N0_r2', 'N2', 'N4')
CATEGORIES = ('abstention', 'contradiction_resolution', 'event_ordering',
              'knowledge_update', 'temporal_reasoning')


def check(condition, message):
    if not condition:
        raise ValueError(message)


def extract(root, archive):
    """Only the custodian needs the original scores, traces and frozen summary."""
    frozen = json.loads(archive.read_bytes())['suites']
    out = {'suites': {}}
    for suite, n, controls in [('forensics', 60, 8), ('lme', 120, 23), ('beam100k', 200, 10)]:
        directory = root / ('run_' + suite)
        raw = (directory / 'scores.json').read_bytes()
        digest = sha256(raw).hexdigest()
        check(digest == frozen[suite]['scores_sha256'], suite + ': score hash')
        arms = ARMS if suite == 'beam100k' else ('N0', 'N0_r2', 'N1', 'N2', 'N3')
        rows = {arm: {} for arm in (*arms, 'N0_selfcheck')}
        trace = {}
        for row in json.loads(raw):
            arm, q = row['arm'], row['id']
            check(q not in rows[arm] and row['answer'].strip(), 'duplicate or empty answer')
            rows[arm][q] = row
            path = directory / 'traces' / f'{q}__{arm}.jsonl'
            events = [json.loads(line) for line in path.read_bytes().splitlines()]
            check(len(events) == row['tool_count'], 'trace count: ' + path.name)
            trace[arm, q] = events
        ids = sorted(rows['N0'])
        candidate = arms[-1]
        sub = sorted(rows['N0_selfcheck'])
        check(len(ids) == n and all(sorted(rows[a]) == ids for a in arms), suite + ': pairing')
        check(len(sub) == controls and sub == [q for q in ids if rows[candidate][q]['audit_triggered']],
              suite + ': selfcheck pairing')
        stats = out['suites'][suite] = {
            'scores_sha256': digest, 'answers': sum(map(len, rows.values())),
            'selfcheck_n': len(sub), 'candidate': candidate,
            'different_drafts': sum(rows['N0_selfcheck'][q]['draft_answer'] != rows['N0'][q]['draft_answer'] for q in sub),
            'subset_mean_tokens': {a: round(mean(rows[a][q]['tokens'] for q in sub))
                                   for a in ('N0_selfcheck', candidate)},
        }
        if suite == 'lme':
            temporal = [q for q in ids if rows['N0'][q]['split'] == 'temporal_backtest']
            stats['temporal_n'] = len(temporal)
            for key in ('requested', 'successful'):
                stats['measure_' + key] = sum(any(e['tool'] == 'ruler_measure' and
                    (key == 'requested' or e['ok']) for e in trace['N2', q]) for q in temporal)

        if suite == 'beam100k':
            beam_summary(out, frozen[suite], rows, trace, ids)
    return out


def beam_summary(out, frozen, rows, trace, ids):
    # Export only two-question conversation/category means, never text or IDs.
    out['mean_tokens'] = {a: round(mean(rows[a][q]['tokens'] for q in ids), 3) for a in ARMS}
    out['clusters'] = {}
    out['original_p'] = {}
    for c in CATEGORIES:
        out['original_p'][c] = {a: frozen['per_category_paired_vs_N0'][c][a]['cluster_perm_p']
                                for a in ('N2', 'N4')}
        groups = {}
        for q in ids:
            r = rows['N0'][q]
            if r['category'] == c:
                groups.setdefault(r['conv'], []).append(q)
        check(sorted(groups) == [f'{i:02}' for i in range(1, 21)] and all(len(g) == 2 for g in groups.values()), c)
        for a in ARMS:
            for conv, group in groups.items():
                for q in group:
                    r = rows[a][q]
                    check((r['conv'], r['category']) == (conv, c) and
                          mean(t['score'] for t in r['nuggets']) == r['score'], 'nugget mismatch')
        out['clusters'][c] = {a: [str(mean(mean(Fraction(t['score']) for t in rows[a][q]['nuggets'])
                                          for q in groups[k])) for k in sorted(groups)] for a in ARMS}
    ordering = [q for q in ids if rows['N0'][q]['category'] == 'event_ordering']
    out['ordering'] = {}
    for a in ('N0', 'N2'):
        logs = [trace[a, q] for q in ordering]
        out['ordering'][a] = {
            'requests_ge6': sum(len(log) >= 6 for log in logs),
            'admitted_ge6': sum(sum('blocked' not in e for e in log) >= 6 for log in logs),
            'ok_ge6': sum(sum(e['ok'] for e in log) >= 6 for log in logs),
            'clipped': sum(any(e.get('clipped') for e in log) for log in logs),
            'search_ok': sum(e['tool'] == 'archive_search' and e['ok'] for log in logs for e in log),
            'measure_events': dict(Counter('ok' if e['ok'] else e.get('blocked', 'error')
                                           for log in logs for e in log if e['tool'] == 'ruler_measure')),
        }
    wins = [q for q in ids if rows['N0'][q]['category'] == 'temporal_reasoning'
            and rows['N2'][q]['score'] > rows['N0'][q]['score']]
    tools = {'archive_follow', 'ruler_measure', 'ruler_verify_scope'}
    def patterns(questions):
        return dict(Counter('+'.join(sorted({e['tool'] for e in trace['N2', q]
                            if e['ok']} & tools)) or 'none' for q in questions))

    out['temporal_win_patterns'] = patterns(wins)
    out['refusal_to_full_patterns'] = patterns(q for q in wins if rows['N0'][q]['score'] == 0
        and rows['N2'][q]['score'] == 1 and rows['N0'][q]['answer'].strip() ==
        "I don't have enough information to answer this question.")


def sign_test(diffs):
    # Count every sign assignment, including ties, using exact rational arithmetic.
    distribution = Counter({Fraction(0): 1})
    for d in diffs:
        nxt = Counter()
        for value, count in distribution.items():
            nxt[value + d] += count
            nxt[value - d] += count
        distribution = nxt
    cutoff = abs(sum(diffs))
    return sum(n for v, n in distribution.items() if abs(v) >= cutoff) / 2**len(diffs)


def holm(ps):
    adjusted = {}
    last = 0
    for i, key in enumerate(sorted(ps, key=ps.get)):
        last = max(last, min(1, ps[key] * (len(ps) - i)))
        adjusted[key] = last
    return adjusted


def report(data):
    blocks = data['clusters']
    check(sorted(blocks) == list(CATEGORIES), 'categories')
    for block in blocks.values():
        check(set(block) == set(ARMS) and all(len(v) == 20 for v in block.values()), 'cluster shape')
    scores = {(c, a): list(map(Fraction, blocks[c][a])) for c in CATEGORIES for a in ARMS}
    check(all(0 <= v <= 1 for values in scores.values() for v in values), 'invalid score')
    print('BEAM means /100:', {a: round(float(100 * mean(v for c in CATEGORIES for v in scores[c, a])), 4)
                               for a in ARMS})
    exact, original, delta = {}, {}, {}
    for c in CATEGORIES:
        for a in ('N2', 'N4'):
            d = [x - y for x, y in zip(scores[c, a], scores[c, 'N0'])]
            delta[c, a] = float(100 * mean(d))
            exact[c, a] = sign_test(d)
            original[c, a] = data['original_p'][c][a]
    old_adj, adj = holm(original), holm(exact)
    print('category arm  delta  original-p  Holm  exact-p  exact-Holm')
    for k in exact:
        print(*k, *(f'{x[k]:.5f}' for x in (delta, original, old_adj, exact, adj)))
    for k in ('suites', 'mean_tokens', 'ordering', 'temporal_win_patterns', 'refusal_to_full_patterns'):
        print(k, data[k])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--verify-source', nargs=2, type=Path, metavar=('RUN_ROOT', 'FROZEN_JSON'))
    args = parser.parse_args()
    public = json.loads(DATA.read_bytes())
    if args.verify_source:
        check(extract(*args.verify_source) == public, 'source differs from public summary')
        print('Source matches public summary.')
    report(public)
