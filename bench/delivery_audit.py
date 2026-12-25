"""Read-only label availability diagnostics. Never used to retrieve or change scores."""
from collections import Counter
import re,sys
from pathlib import Path
from bench_delivery import candidates,clean,NUM,load,save
from bench_concordance import dates


def audit(beam,out):
    labels=load(out/'gold.json');cases=load(out/'cases.json')
    stats=Counter()
    for path in sorted((beam/'500K').glob('*.json')):
        obj=load(path);cache=load(beam/'retrieval-500K/tbrain_new'/path.name)['questions']
        raw={m['id']:(s['date'],clean(m['content']),m['role']) for s in obj['sessions'] for m in s['messages']}
        src={(s['date'],r):[m for m in s['messages'] if m['role']==r] for s in obj['sessions'] for r in ('user','assistant')}
        for q in obj['questions']:
            k=q['id']
            if k not in labels:continue
            refs=q['evidence'];answer=labels[k]['answer']
            rows=cache[k]['memories']
            pool=candidates(rows,src,Counter())
            users={i for i,(_,t,r) in pool.items() if r=='user'}
            cut={i for i in users if pool[i][1]!=raw[i][1]}
            stats['user_windows']+=len(users)
            stats['user_cut']+=len(cut)
            stats['user_cut_le240']+=sum(len(pool[i][1])<=240 for i in cut)
            stats['tasks_with_user_cut']+=bool(cut)
            stats['labelled_user_cut']+=len(cut.intersection(refs))
            stats['tasks_with_labelled_user_cut']+=bool(cut.intersection(refs))
            if labels[k]['group']=='missing':continue
            text='\n'.join(clean(r['text']) for r in rows)
            for cap in [6000,32000]:
                stats[f'raw_unbounded_header_prefix_{cap}_all_labels']+=all(raw[i][1] in text[:cap] for i in refs)
            if labels[k]['group']=='days':
                days={d for i in refs for _,_,d,_ in dates(raw[i][1],raw[i][0])}
                values={abs((x-y).days) for x in days for y in days if x!=y}
                stats['days_difference_present']+=int(answer) in values
                stats['two_dates']+=len(days)==2
                stats['two_dates_match']+=len(days)==2 and int(answer) in values
                continue
            def contains(t):
                return answer in NUM.findall(re.sub(r'(?<=\d),(?=\d{3}\b)','',t))
            stats['update_n']+=1
            stats['update_labeled_literal']+=any(contains(raw[i][1]) for i in refs)
            stats['update_last_label_literal']+=contains(raw[max(refs)][1])
            stats['update_user_raw_literal']+=any(contains(t) for _,t,role in raw.values() if role=='user')
            stats['update_user_pool_literal']+=any(contains(t) for _,t,role in pool.values() if role=='user')
            for a,v in cases[k]['views'].items():
                ids=[int(i) for i in re.findall(r'^M(\d+) user recorded=',v,re.M)]
                assert all(pool[i][1] in v for i in ids)
                stats[f'update_user_{a}_literal']+=any(contains(pool[i][1]) for i in ids)
    print(stats);save(out/'audit.json',stats)


if __name__=='__main__':audit(Path(sys.argv[1]),Path(sys.argv[2]))
