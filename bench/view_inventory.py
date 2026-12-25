"""Read-only layout diagnostics, not a query engine or a timing benchmark.
Compare whole-record membership with labels on visible excerpts. Count each source once.
"""
from collections import Counter, defaultdict
from pathlib import Path
import sys
from bench_views import ALL, USER, DATE, NUMBER, LATEST, PATHS, tasks, clean, MENTION, NUM, load, save


def inventory(folder,out):
    cases = load(out/'cases.json')
    queries = defaultdict(list)
    for f,_,key,question,_ in tasks(folder):
        assert cases[key]['q']==question
        queries[f].append(key)
    totals = Counter()
    for source,keys in queries.items():
        canonical = {}
        for s in load(source)['sessions']:
            for m in s['messages']:
                key = f"{s['id']}:M{m['id']}"
                assert key not in canonical
                text = clean(m['content'])
                is_user = m['role']=='user'
                dated = is_user and bool(MENTION.search(text))
                numbered = is_user and bool(NUM.search(text))
                canonical[key] = (s['date'],m['role'],text,dated,numbered)
                totals['messages'] += 1
                totals['users'] += is_user
                totals['date'] += dated
                totals['number'] += numbered
                totals['both'] += dated and numbered
                totals['text_bytes'] += len(text.encode())
                # Logical payload if three user categories each embedded a full copy, not actual disk use.
                totals['duplicate_payload_bytes'] += (is_user+dated+numbered)*len(text.encode())
        for k in keys:
            item = cases[k]
            index = item['index']
            for ids in index.values():
                assert len(set(ids))==len(ids) and set(ids)<=item['messages'].keys()
            assert set(index[USER])==set(index[LATEST])
            counts = Counter(key for path in PATHS for key in index[path])
            totals['view_entries'] += sum(counts.values())
            totals['distinct_per_question'] += len(counts)
            totals['shared_entries'] += sum(v>1 for v in counts.values())
            for key,row in item['messages'].items():
                stamp,role,text,dated,numbered = canonical[key]
                prefix = f'{key} {role} said={stamp} '
                assert row.startswith(prefix)
                excerpt = row[len(prefix):].strip('…')
                assert excerpt in text
                totals['matched_excerpts'] += 1
                totals['dates_not_shown'] += dated and not MENTION.search(excerpt)
                totals['numbers_not_shown'] += numbered and not NUM.search(excerpt)
                totals['flat_assistant'] += key in index[ALL] and role=='assistant'
                totals['flat'] += key in index[ALL]
    totals['archives'] = len(queries)
    print(totals)
    save(out/'inventory.json',totals)


if __name__=='__main__':
    inventory(Path(sys.argv[1]),Path(sys.argv[2]))
