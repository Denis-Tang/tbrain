"""Independent post-hoc source audit, not used to change predictions. Public LME snapshots only."""
import json
import os
import re
import subprocess
import sys
from collections import Counter
from pathlib import Path

from bench_ruler import digest, iso, load, save, check_memory

HEADER = re.compile(r'^### ([UA]\d+) \[([^\n]+)\]\n',re.M)


def audit(root,exe,out):
    plan = load(out/'plan.json')
    assert digest(exe.read_bytes())==plan['exe']
    assert digest((out/'cases.json').read_bytes())==plan['cases']
    frozen = load(out/'cases.json')
    counts,links = Counter(),{}
    for q in load(root/'longmemeval/longmemeval_s_cleaned.json'):
        key = 'L-'+q['question_id']
        if key not in frozen:
            continue
        item = frozen[key]
        snap = root/'retrieval/questions'/q['question_id']/'snapshot'
        check_memory(snap)
        now = iso(q['question_date'])
        env = dict(os.environ,TBRAIN_HOME=str(snap/'tbrain_home'),TBRAIN_TZ='UTC',TBRAIN_ROLE='commander',
                   TBRAIN_USAGE_LOG='0',TBRAIN_DISABLE_PUSH_RECALL='1',TBRAIN_NOW=now)
        raw = subprocess.check_output([str(exe),'search','--project','lme','--query',q['question'],'--json','--vector','off'],env=env,timeout=20)
        sources = {}
        for i,h in enumerate(json.loads(raw)['hits'],1):
            path = snap/'memory/lme'/h['path']
            assert path.stem==h['session_id']
            data = path.read_bytes()
            text = data.decode('utf8').replace('\r\n','\n')
            headers = list(HEADER.finditer(text))
            for j,w in enumerate(h['windows'],1):
                label = f"S{i}:{w['block_id']}#{j} {w['role']}"
                matches = [(idx,m) for idx,m in enumerate(headers) if m[1]==w['block_id']]
                loc = None
                if len(matches)==1:
                    idx,m = matches[0]
                    body = text[m.end():headers[idx+1].start() if idx+1<len(headers) else len(text)]
                    if (m[2]==w['timestamp'] and {'U':'user','A':'assistant'}[m[1][0]]==w['role']
                            and body.count(w['excerpt'])==1 and w['excerpt'] in item['archive']):
                        loc = dict(session=h['session_id'],block=m[1],role=w['role'],stamp=m[2],sha256=digest(data),
                                   excerpt_start=body.index(w['excerpt']),excerpt_length=len(w['excerpt']))
                sources[label] = loc,w
        links[key] = {}
        for ref,a in item['anchors'].items():
            counts['anchors']+=1
            if a['kind']=='today':
                assert a['date']==now[:10]
                counts['query_date']+=1
                continue
            loc,w = sources[a['source']]
            if not loc:
                counts['unbound']+=1
                continue
            approx = False
            if a['offset'] is None:
                assert a['date']==w['timestamp'][:10]
            else:
                start = a['offset']
                assert w['excerpt'][start:start+len(a['quote'])]==a['quote']
                counts['quotes']+=1
                if a['kind']=='CLI interpretation' and any(n.get('approx') and n['text']==a['quote'] for n in w['dates']):
                    counts['approx_cli']+=1
                    approx = True
            links[key][ref]=dict(loc,mention_offset=a['offset'],approx_cli=approx)
            counts['resolved']+=1
        check_memory(snap)
    save(out/'links.json',links)
    print(len(links),counts)


if __name__=='__main__':
    audit(*map(Path,sys.argv[1:]))
