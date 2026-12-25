"""Audit frozen inputs, require complete pairs and compute predeclared accuracy tests."""
import math
import random
import re
import statistics
import sys
from collections import Counter, defaultdict
from datetime import date
from pathlib import Path

from bench_ruler import FINAL, SELECT, digest, load, parse, receipt, save


def value(text):
    m = re.fullmatch(r'(UNKNOWN|[0-9]+(?:\s*days?)?)\.?',str(text).strip(),re.I)
    if not m:
        return None
    return 'UNKNOWN' if m[1].upper()=='UNKNOWN' else str(int(re.match('[0-9]+',m[1])[0]))


def paired(deltas):
    win,loss = deltas.count(1),deltas.count(-1)
    n = win+loss
    return min(1.,2*sum(math.comb(n,i) for i in range(min(win,loss)+1))/2**n)


def clusters(rows):
    # Exact sign flips by independent archive, including zero-net archives.
    groups = defaultdict(list)
    for r in rows:
        groups[r['group'],r['cluster']].append(r['delta'])
    distribution = Counter({0:1})
    for group in groups.values():
        nxt = Counter()
        for v,n in distribution.items():
            nxt[v+sum(group)] += n
            nxt[v-sum(group)] += n
        distribution = nxt
    threshold = abs(sum(r['delta'] for r in rows))
    p = sum(n for v,n in distribution.items() if abs(v)>=threshold)/sum(distribution.values())
    rng = random.Random(3491)
    samples = list(groups.values())
    def draw():
        ds = [d for g in rng.choices(samples,k=len(samples)) for d in g]
        return round(100*sum(ds)/len(ds),2)
    boots = sorted(draw() for _ in range(5000))
    return len(groups),round(p,7),[boots[125],boots[4874]]


def summary(rows):
    d = [r['delta'] for r in rows]
    arms = ('select','control','ruler')
    result = dict(n=len(rows),correct=[sum(r[a] for r in rows) for a in arms],
                  tokens=[sum(r[a+'_tokens'] for r in rows) for a in arms],
                  median_seconds=[round(statistics.median(r[a+'_seconds'] for r in rows),2) for a in arms],
                  invalid=[sum(r[a+'_invalid'] for r in rows) for a in arms],
                  win_loss_tie=[d.count(x) for x in (1,-1,0)], delta_pp=round(100*sum(d)/len(d),2),
                  p=round(paired(d),8),cluster_n_p_ci=clusters(rows),
                  measured=sum(r['measured'] for r in rows),correct_measure=sum(r['correct_measure'] for r in rows),
                  false_answers=[sum(r['missing'] and not r[a] for r in rows) for a in arms])
    return result


def audit(out):
    plan = load(out/'plan.json')
    for name in ['cases','gold']:
        assert digest((out/(name+'.json')).read_bytes()) == plan[name]
    for name in ('bench_ruler.py','ruler_protocol.md'):
        assert digest(Path(__file__).with_name(name).read_bytes())==plan['files'][name]
    cases = load(out/'cases.json')
    arms = ('select','control','ruler')
    missing = [f'{k}.{a}' for k in cases for a in arms if not (out/f'{k}.{a}.json').is_file()]
    if missing:
        raise SystemExit(f'Missing {len(missing)} responses, no interim scoring')
    gold = load(out/'gold.json')
    assert cases.keys()==gold.keys()
    rows = []
    for key,item in cases.items():
        target = gold[key]
        row = dict(key=key, group=target['group'],cluster=target['cluster'],missing=target['answer']=='UNKNOWN')
        result = {a:load(out/f'{key}.{a}.json') for a in arms}
        draft = parse(result['select']['reply'])
        refs = draft.get('refs')
        anchors = item['anchors']
        row['measured'] = receipt(refs,anchors,False)!='No bound pair.'
        row['correct_measure'] = False
        if row['measured']:
            x,y = (date.fromisoformat(anchors[r]['date']).toordinal() for r in refs)
            row['correct_measure'] = str(abs(x-y))==target['answer']
        for a in arms:
            body = 'Question: '+item['question']+'\nArchive:\n'+item['archive']
            if a!='select':
                body += '\nReceipt:\n'+receipt(refs,anchors,a=='ruler')
            system = SELECT if a=='select' else FINAL
            assert digest((system+body).encode())==result[a]['input']
            number = value(draft.get('answer') if a=='select' else result[a]['reply'])
            row[a] = number==target['answer']
            row[a+'_invalid'] = number is None
            row[a+'_tokens'] = result[a]['tokens']
            row[a+'_seconds'] = result[a]['seconds']
        row['delta'] = int(row['ruler'])-int(row['control'])
        rows.append(row)
    save(out/'audit.json',rows)
    results = {}
    for group in ['release','missing','lme','beam','transfer']:
        subset = [r for r in rows if (r['group'] in ('lme','beam') if group=='transfer' else r['group']==group)]
        results[group] = summary(subset)
        print(group,results[group])
    save(out/'summary.json',results)


if __name__=='__main__':
    audit(Path(sys.argv[1]))
