"""Verify native tool deliveries and compare the supplementary single user-only lookup."""
from collections import Counter
from pathlib import Path
import sys
import re
from bench_views import ALL, USER, load, save, digest, render, correct, paired, clusters


def audit(out):
    assert load(out/'extra.json')['hash'] == digest(Path(__file__).with_name('views_user_control.py').read_bytes())
    items = load(out/'cases.json')
    assert all((out/f'{k}.{a}.json').exists() for k in items for a in 'ABCDE')
    gold = load(out/'gold.json')
    data = {a:{k:load(out/f'{k}.{a}.json') for k in items} for a in 'ABCDE'}
    scores = {a:{k:correct(r['reply'],gold[k]['answer']) for k,r in answers.items()} for a,answers in data.items()}
    summary = load(out/'summary.json')
    details = {}
    for a,answers in data.items():
        served = Counter()
        supplementary = Counter()
        for k,r in answers.items():
            calls = r['calls']
            if calls:
                path = {'A':ALL,'D':'merged','E':USER}.get(a,calls[0]['path'])
                assert not calls[0]['used'] and all(t['used'] for t in calls[1:])
                text = render(items[k],path)
                assert calls[0]['length']==len(text.encode('utf-16-le'))//2
                served[path] += 1
                supplementary['extra_calls'] += len(calls)-1
            if gold[k]['answer']!='UNKNOWN' and scores[a][k]:
                supplementary['numeric_correct'] += 1
                supplementary['numeric_correct_bare'] += int(bool(re.fullmatch(r'\d+(?:\.\d+)?\.?',r['reply'])))
            supplementary['knowledge_or_days_correct'] += int(scores[a][k] and gold[k]['answer']!='UNKNOWN')
        if a!='E':
            assert sum(scores[a].values())==summary[a]['correct']
        details[a] = dict(correct=sum(scores[a].values()),tokens=sum(x['tokens'] for x in answers.values()),
                          by_group={t:sum(scores[a][k] for k in items if gold[k]['group']==t) for t in sorted({g['group'] for g in gold.values()})},
                          served=dict(served),checks=dict(supplementary),unknown=sum(x['reply'].upper().rstrip('.')=='UNKNOWN' for x in answers.values()))
    for a in 'ABCD':
        rows = [dict(group='beam',cluster=gold[k]['cluster'],delta=int(scores[a][k])-int(scores['E'][k])) for k in items]
        ds = [r['delta'] for r in rows]
        details[a+'E'] = dict(win_loss_tie=[ds.count(v) for v in [1,-1,0]],p=paired(ds),cluster=clusters(rows))
    by_choice = Counter()
    for k in items:
        b,c = [data[a][k]['calls'] for a in 'BC']
        same = bool(b and c and b[0]['path']==c[0]['path'])
        outcome = 'same_answer_score' if scores['B'][k]==scores['C'][k] else ('B_win' if scores['B'][k] else 'C_win')
        by_choice[('same_view' if same else 'different_or_no_view')+'_'+outcome] += 1
    details['route_score_overlap'] = dict(by_choice)
    print(details)
    save(out/'audit.json',details)


if __name__=='__main__':
    audit(Path(sys.argv[1]))
