"""Post-hoc cost sensitivity, same 44 questions, NOT independent replication.

Freeze before new calls. Both arms fresh, one call each, same prompt. D loses trailing whole
source lines until no larger than A on BOTH characters and o200k_base question+body tokens.
Retain calendar only for displayed dates. Require no higher total billed token count and
>=5 pp gain, paired exact McNemar and archive sign flip both <.05. Never pool with round 2.
"""
import argparse
import random
import re
from pathlib import Path

import tiktoken
import bench_concordance as study
from bench_concordance import load, save, digest, prompt, paired, clusters, value


def prepare(base, out):
    out.mkdir(parents=True,exist_ok=False)
    enc = tiktoken.get_encoding('o200k_base')
    plan = load(base/'plan.json')
    for path in study.paths(base):
        assert digest(path.read_bytes())==plan['hashes'][path.name]
    cases = load(base/'cases.json')
    keys = list(cases)
    random.Random(64519).shuffle(keys)
    frozen,counts = {},{}
    for k in keys:
        q = cases[k]
        a = prompt(q,'A')
        cap = len(enc.encode_ordinary(a))
        c,d = q['views']['C'],q['views']['D']
        assert d.startswith(c)
        table = d[len(c):]
        rows = re.split(r'\n(?=s\d+:M\d+ USER record=)',c)
        original = len(rows)
        while rows:
            body = '\n'.join(rows)
            assert set(re.findall(r'\bD\d+\b',table)) <= set(re.findall(r'\bD\d+(?==)',body))
            item = dict(q=q['q'],views=dict(A=q['views']['A'],D=body+table))
            text = prompt(item,'D')
            used = len(enc.encode_ordinary(text))
            if used<=cap and len(text)<=len(a):
                frozen[k] = item
                counts[k] = [cap,used,original-len(rows)]
                break
            rows.pop()
        assert rows
    save(out/'cases.json',frozen)
    save(out/'counts.json',counts)
    save(out/'plan.json',dict(previous=plan['hashes'],script=digest(Path(__file__).read_bytes()),
         cases=digest((out/'cases.json').read_bytes()),counts=digest((out/'counts.json').read_bytes())))
    print('paired cap',len(frozen),'cases, truncated',sum(x[2]>0 for x in counts.values()))


def score(base,out,items):
    assert all((out/f'{k}.{a}.json').exists() for k in items for a in 'AD')
    assert digest((base/'gold.json').read_bytes())==load(out/'plan.json')['previous']['gold.json']
    gold = load(base/'gold.json')
    totals,rows = {},[]
    for a in 'AD':
        results = {k:load(out/f'{k}.{a}.json') for k in items}
        assert all(digest((study.PROMPT+prompt(items[k],a)).encode())==r['input'] for k,r in results.items())
        totals[a] = dict(tokens=sum(r['tokens'] for r in results.values()),
                        invalid=sum(value(r['reply']) is None for r in results.values()),
                        correct=sum(value(r['reply'])==gold[k]['gold'] for k,r in results.items()))
    for k in items:
        ac,dc = [value(load(out/f'{k}.{a}.json')['reply'])==gold[k]['gold'] for a in 'AD']
        rows.append(dict(group='500K',cluster=gold[k]['cluster'],delta=int(dc)-int(ac)))
    ds = [r['delta'] for r in rows]
    totals['DA'] = dict(win_loss_tie=[ds.count(v) for v in [1,-1,0]],p=paired(ds),cluster_n_p_ci=clusters(rows))
    save(out/'summary.json',totals)
    print(totals)


if __name__=='__main__':
    p = argparse.ArgumentParser()
    p.add_argument('action',choices=['prepare','run','score'])
    p.add_argument('base',type=Path)
    p.add_argument('out',type=Path)
    a = p.parse_args()
    if a.action=='prepare':
        prepare(a.base,a.out)
    else:
        plan = load(a.out/'plan.json')
        assert plan['script']==digest(Path(__file__).read_bytes())
        for source in study.paths(a.base):
            if source.suffix!='.json':
                assert digest(source.read_bytes())==plan['previous'][source.name]
        assert digest((a.out/'cases.json').read_bytes())==plan['cases']
        items = load(a.out/'cases.json')
        if a.action=='run':
            study.ARMS = 'AD'
            study.run(a.out,items)
        else:
            score(a.base,a.out,items)
