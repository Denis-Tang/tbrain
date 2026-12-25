"""Supplement agreed before scoring: single lookup of the user-only list, no route choice.
The same exact USER payload as B/C, same tool description as A/D, fresh calls. Compare
B and D to E as diagnostics, no change to frozen primary tests. Separate run, not interleaved.
"""
import random
import time
import sys
from pathlib import Path
from bench_views import ALL, USER, Worker, files, load, save, digest


def run(out):
    plan = load(out/'plan.json')
    for p in files(out):
        if p.name!='gold.json':
            assert digest(p.read_bytes())==plan['hashes'][p.name]
    items = load(out/'cases.json')
    order = sorted(items)
    random.Random(89137).shuffle(order)
    cfg = dict(hash=digest(Path(__file__).read_bytes()),order=order)
    if (out/'extra.json').exists():
        assert load(out/'extra.json')==cfg
    save(out/'extra.json',cfg)
    worker = Worker('E',out)
    try:
        for k in order:
            path = out/f'{k}.E.json'
            if path.exists():
                continue
            i = items[k]
            i['index'][ALL] = i['index'][USER]
            result = worker.lookup(i,out/f'{k}.E.{time.time_ns()}.trace')
            save(path,result)
    finally:
        worker.close()


if __name__=='__main__':
    run(Path(sys.argv[1]))
