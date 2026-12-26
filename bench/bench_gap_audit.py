"""Offline English calendar-gap consistency check. Flags, never edits, model answers."""
import argparse
import json
import re
from datetime import date
from pathlib import Path

MONTHS = 'January February March April May June July August September October November December'.split()
STAMP = re.compile(r'\b(?:[0-9]{4}-[0-9]{2}-[0-9]{2}|(?:'+'|'.join(MONTHS)+r') [0-9]{1,2},? [0-9]{4})\b', re.I)
DAYS = re.compile(r'\b([0-9]+)\s+days?\b', re.I)
EXCLUDE = re.compile(r'\b(?:working|business|inclusive|including|approximately|around|about|roughly|ago|later|before|after|weekdays?)\b',re.I)


def parse_day(s):
    if '-' in s:
        return date.fromisoformat(s)
    m,d,y = s.replace(',','').split()
    return date(int(y), MONTHS.index(m.title())+1, int(d))


def check(text):
    dates,counts = STAMP.findall(text),DAYS.findall(text)
    if len(dates)!=2 or len(counts)!=1 or EXCLUDE.search(text):
        return None
    if not re.search(r'\b(?:from|between|elapsed|passed|apart|difference)\b',text,re.I):
        return None
    try:
        a,b = map(parse_day,dates)
        n = int(counts[0])
    except ValueError:
        return None
    return dict(dates=dates, stated=n, elapsed=abs((b-a).days))


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('scores',type=Path)
    opts=p.parse_args()
    for row in json.loads(opts.scores.read_bytes()):
        if row['arm']=='direct':
            gap=check(row['answer'])
            if gap is not None:
                print(json.dumps(dict(id=row['id'],**gap)))
