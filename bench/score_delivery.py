"""Score both frozen delivery experiments, with no model calls.
The original run/score dispatch passed the run seed to a four-argument scorer.
Keep frozen inputs byte-identical; call the original scorer with its actual signature.
"""
from pathlib import Path
import sys
import bench_delivery as public
import bench_edge as edge
import delivery_audit
import edge_audit


def replay(base,beam):
    report={}
    for name,module,system in [('delivery',public,public.SYSTEM),('edge',edge,edge.PROMPT)]:
        out=base/name
        plan=public.load(out/'plan.json')
        assert plan['model']==module.MODEL and plan['seed']==module.SEED
        for f in module.sources(out):
            assert public.digest(f.read_bytes())==plan['hashes'][f.name],f.name
        public.score(out,public.load(out/'cases.json'),system,'ABC')
        if name=='edge':
            edge_audit.audit(out)
        else:
            delivery_audit.audit(beam,out)
        report[name]={key:public.load(out/f'{key}.json') for key in ['plan','checks','audit','summary']}
    public.save(base/'delivery-report.json',report)


if __name__=='__main__':
    replay(Path(sys.argv[1]),Path(sys.argv[2]))
