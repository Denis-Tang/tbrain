"""After-the-fact diagnostics only: compare delivered counterfactuals, not used for selection."""
from collections import Counter
from bench_edge import PROMPT,load,save,digest,body,Path,sys,re
from bench_views import correct
from edge_cases_zh import cases


def audit(out):
    db=load(out/'cases.json');labels=load(out/'gold.json')
    src={r['key']:r for r in cases()}
    result={}
    for a in 'ABC':
        stats=Counter();hits={};plain={}
        for key,case in db.items():
            text=src[key]['text'];view=case['views'][a]
            inp=PROMPT+body(case['q'],view)
            assert key not in inp and 'zh-edge' not in inp
            r=load(out/f'{key}.{a}.json')
            assert r['input']==digest(inp.encode())
            hits[key]=correct(r['reply'],labels[key]['answer'])
            fragments=[]
            for part in view.split('\n',1)[1].split('\n…\n'):
                m=re.fullmatch(r'\[(\d+):(\d+)\] (.*)',part,re.S)
                assert m[3]==text[int(m[1]):int(m[2])]
                fragments.append(m[3]);stats['verified_ranges']+=1
            plain[key]='\n'.join(fragments)
            if key.endswith('-a'):
                identifiers=re.findall(r'`([^`]+)`',case['q'])
                if identifiers:
                    stats['named_positive']+=1
                    stats['named_positive_identity_visible']+=all(name in plain[key] for name in identifiers)
                    stats['correct_but_identity_absent']+=hits[key] and not all(name in plain[key] for name in identifiers)
        for k,case in db.items():
            if not k.endswith('-a'):continue
            neg=k[:-1]+'b';other=db[neg]
            assert case['q']==other['q'] and labels[k]['cluster']==labels[neg]['cluster']
            stats['identical_pair']+=other['views'][a]==case['views'][a]
            stats['both_correct']+=hits[k] and hits[neg]
            tok=r'(?<!\d)'+labels[k]['answer']+r'(?!\d)'
            stats['positive_contains_target']+=bool(re.search(tok,plain[k]))
            stats['negative_contains_target']+=bool(re.search(tok,plain[neg]))
            if re.search(tok,plain[neg]):stats['rejected_despite_target']+=hits[neg]
        result[a]=stats
    save(out/'audit.json',result);print(result)


if __name__=='__main__':audit(Path(sys.argv[1]))
