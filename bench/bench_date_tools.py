"""Ephemeral date-tool experiments, not a production archive API. No persistence or eval."""
import json
import re
from collections import defaultdict
from datetime import date
from itertools import combinations, pairwise

ARMS = ('direct', 'inline', 'clerk', 'register')
INSTRUCTIONS = {
    'inline': '''For exact arithmetic or chronological order, send a FINAL calculation instead of mental math. It becomes the answer without another turn. Use one JSON object:
{"gap":["YYYY-MM-DD","YYYY-MM-DD"],"unit":"days"} for elapsed days (or weeks), {"first":[["event label","YYYY-MM-DD"],...]} for earliest, {"order":[["label","YYYY-MM-DD"],...]} for chronological list, or {"sum":[2,4],"unit":"weeks"} for an integer total.
Use supported event dates, not message dates by default. For uncertain operands, ambiguous ties, non-exact questions or other answers use normal answer or investigation.\n''',
    'clerk': '''For any date-difference, ordering, or count/sum question, pass relevant S#:U# items to timeline_calc instead of mental arithmetic or sorting.
One optional lookup is {"items":[{"id":"S1:U2","date":"YYYY-MM-DD","val":1},...]} (date and val optional; actual event dates in ISO format only).
Read ordered, first, last, span_days, gaps, count and sum from the result. Equal dates do not imply event order.
Produce your final JSON answer using the computed values.\n''',
}


def day(value):
    if not isinstance(value, str) or not re.fullmatch(r'[0-9]{4}-[0-9]{2}-[0-9]{2}', value):
        raise ValueError('need YYYY-MM-DD')
    return date.fromisoformat(value)


def integer(v):
    if type(v) is not int or abs(v) > 10**9:
        raise ValueError('need a bounded integer')
    return v


def inline(action):
    op, = set(action) - {'unit'}
    vals = action[op]
    if not isinstance(vals, list) or not 1 <= len(vals) <= 32:
        raise ValueError('invalid argument list')
    if op == 'gap':
        a, b = map(day, vals)
        n = abs((b-a).days)
        if action.get('unit', 'days') == 'weeks':
            weeks, extra = divmod(n, 7)
            return f'{weeks} weeks' + (f' and {extra} days' if extra else '')
        if action.get('unit', 'days') != 'days':
            raise ValueError('unsupported gap unit')
        return f'{n} days'
    if op == 'sum':
        unit = action.get('unit','')
        if not isinstance(unit, str) or not re.fullmatch('[A-Za-z ]{0,30}', unit):
            raise ValueError('invalid unit')
        return f'{sum(map(integer, vals))} {unit}'.strip()
    if op not in ('first', 'order') or 'unit' in action or len(vals)<2:
        raise ValueError('unknown operation or missing events')
    entries = []
    for pair in vals:
        if not isinstance(pair, list) or len(pair)!=2 or not isinstance(pair[0],str) or not 1<=len(pair[0].strip())<=180:
            raise ValueError('need label and date')
        entries.append((day(pair[1]),pair[0].strip()))
    entries.sort()
    if len({d for d,_ in entries}) != len(entries):
        raise ValueError('no total ordering within a day')
    return entries[0][1] if op=='first' else ' → '.join(label for _,label in entries)


def clerk(items):
    if not isinstance(items,list) or not 1<=len(items)<=32:
        raise ValueError('need 1–32 records')
    values, dates, ids = [], [], set()
    for item in items:
        if not isinstance(item,dict) or set(item)-{'id','val','date'}:
            raise ValueError('invalid fields')
        key = item.get('id')
        if not isinstance(key,str) or not re.fullmatch(r'S[1-9][0-9]*:[UA][1-9][0-9]*',key) or key in ids:
            raise ValueError('use distinct S#:U# or S#:A# ids')
        ids.add(key)
        if 'date' in item:
            dates.append((day(item['date']),key))
        if 'val' in item:
            values.append(integer(item['val']))
    result = {'count':len(items)}
    if len(values)==len(items):
        result['sum'] = sum(values)
    if len(dates)==len(items):
        dates.sort()
        keys = [k for d,k in dates]
        result.update(ordered=keys,first=keys[0] if len(keys)==1 or dates[0][0]!=dates[1][0] else None,
                      last=keys[-1] if len(keys)==1 or dates[-1][0]!=dates[-2][0] else None,
                      span_days=(dates[-1][0]-dates[0][0]).days,
                      gaps=[[i,j,(b-a).days] for (a,i),(b,j) in pairwise(dates)])
    return result


def register(text):
    # Adapter for the frozen CLI text on this public benchmark, not trusted metadata.
    entries = defaultdict(set)
    session = ref = None
    for line in text.splitlines():
        if re.fullmatch(r'S[0-9]+',line):
            session,ref = line,None
        m = re.match(r'^\[(?:USER|ASSISTANT)\] ([UA]\d+) (\d{4}-\d\d-\d\d)',line)
        if m and session:
            ref = session+':'+m[1]
            entries[day(m[2])].add(ref+'/said')
        elif ref and line.startswith('（日期：'):
            for v in re.findall(r'”= (\d{4}-\d\d-\d\d)(?=[；）])',line):
                try:
                    entries[day(v)].add(ref+'/mention')
                except ValueError:
                    continue
    if not entries:
        return ''
    days = sorted(entries)
    pairs = combinations(days,2) if len(days)<=6 else pairwise(days)
    lines = [f'{i}={d} '+','.join(sorted(entries[d])) for i,d in enumerate(days,1)]
    ordinal = {d:i for i,d in enumerate(days,1)}
    gaps = ' '.join(f'{ordinal[a]}->{ordinal[b]}:{(b-a).days}d' for a,b in pairs)
    return 'Date index: said = message, mention = resolved text, neither guarantees event date.\n'+'\n'.join(lines)+'\nDay gaps by index: '+gaps+'\n'


def observe(archive, arm, action, cap, trace):
    if arm=='clerk' and 'items' in action:
        try:
            out = clerk(action['items'])
        except ValueError as e:
            out = {'error':str(e)}
        trace['calculation'] = out
        return 'timeline_calc: '+json.dumps(out,ensure_ascii=False)
    text = archive.act(action,cap)
    if arm=='register' and action.get('find'):
        header = register(text)
        trace['header_chars'] = len(header)
        return header+text
    return text
