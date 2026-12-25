"""Offline source-window diagnostic and scoring of saved docket replies. No model calls."""
import json
import sys
from collections import Counter
from pathlib import Path


def sources(path):
    items = json.loads(path.read_bytes())
    counts = Counter(items=len(items))
    for item in items:
        gold, window = set(), set()
        for sid, turns in zip(item['haystack_session_ids'], item['haystack_sessions']):
            if sid not in item['answer_session_ids']:
                continue
            # Replicate stored_turns from the original run (not available at 50ad7ae).
            rows = []
            last = None
            for turn in turns:
                text = (turn.get('content') or '').strip()
                pair = turn['role'], text
                if text and pair != last:
                    rows.append((turn, text))
                    last = pair
            users = {i:' '.join(t.split()) for i,(m,t) in enumerate(rows) if m['role']=='user'}
            for i,text in users.items():
                if not rows[i][0].get('has_answer'):
                    continue
                gold.add((sid,i))
                end = i+int(i+1<len(rows) and rows[i+1][0]['role']=='assistant')
                window.update((sid,j) for j in users if end-3<=j<=end)
                unique = False
                for width in (8,16,32,64,None):
                    hits = [j for j,v in users.items() if text[:width] in v]
                    suffix = str(width or 'full')
                    counts['ambiguous_'+suffix] += len(hits)>1
                    counts['other_'+suffix] += hits[-1]!=i
                    if not unique and len(hits)==1:
                        counts['first_unique_'+suffix] += 1
                        unique = True
        counts['questions'] += bool(gold)
        counts['gold'] += len(gold)
        counts['window'] += len(window)
        counts['extra_questions'] += bool(window-gold)
        counts['extra'] += len(window-gold)
        counts['missing'] += len(gold-window)
    return counts


def answers(folder):
    plan = json.loads((folder/'plan.json').read_bytes())
    result = {}
    for arm in plan['arms']:
        data = [json.loads((folder/f'{ticket}-{arm}.json').read_bytes()) for ticket,_,_ in plan['cases']]
        hits = [r['reply']==gold for r,(_,_,gold) in zip(data,plan['cases'])]
        if arm=='search':
            baseline = hits
        pairs = list(zip(hits,baseline))
        result[arm] = dict(n=len(data),correct=sum(hits),tokens=sum(r['tokens'] for r in data),
                           wins=pairs.count((True,False)),losses=pairs.count((False,True)),
                           by_case={g:sum(h for h,(_,kind,_) in zip(hits,plan['cases']) if g==kind)
                                    for g in sorted({row[1] for row in plan['cases']})})
    return dict(model=plan['model'],binary=plan['binary'],source=plan['source'],scores=result)


if __name__=='__main__':
    dataset,base = map(Path,sys.argv[1:])
    report = dict(sources=sources(dataset),run=answers(base/'run'),stress=answers(base/'stress'))
    print(json.dumps(report,indent=2))
