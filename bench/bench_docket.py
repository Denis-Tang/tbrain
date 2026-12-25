"""Headless synthetic ticket lookups. Requires the subscription branch's PiChat. See research log."""
import argparse
import hashlib
import json
import random
import re
import shutil
import statistics
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from bench_locomo_openrouter import TbrainCLI
from bench_subscription import PiChat

MODEL = 'openai/gpt-5.6-luna'
SYSTEM = ('你查阅开发档案。S 是会话，U 为用户，A 为助手。只有用户确认的正式生产事实算数。'
          '同一会话也可能换话题。补丁号可以追溯工单，但多个工单可能共用文件。候选线索不等于事实。'
          '只输出一个版本号（例如 v2.1.3）；证据不足只输出 UNKNOWN。')
ARMS = ('search', 'literal', 'thread', 'pivot')
CAP = 2400
PATCH = re.compile(r'\bPX\d{6}\b', re.ASCII)
FILE = re.compile(r'\b[a-z]+/\w+\.rs\b', re.ASCII)


def corpus():
    rng = random.Random(3721)
    cases, sessions = [], []
    numbers = rng.sample(range(1000, 9999), 36)
    patches = rng.sample(range(100000, 999999), 36)
    versions = iter(rng.sample(range(100, 999), 180))
    for i, n in enumerate(numbers):
        kind = ('explicit', 'follow', 'patch', 'shared', 'absent', 'switch')[i % 6]
        ticket, patch = f'OPS-{n}', f'PX{patches[i]}'
        files = f'lib/x{i}.rs 与 core/z{i}.rs'
        plan, actual, fake, old, other = [f'v{next(versions)}.1.0' for _ in range(5)]
        start = f'{ticket} 对应补丁 {patch}，改动 {files}。预计发 {plan}，还没投产。'
        done = rng.choice(['生产核实过了，目前运行的是{}。', '我刚查了正式环境，已上线{}。', '发布记录确认：生产最终部署{}。']).format(actual)
        assistant = f'我估计 {ticket} 正式上线的是 {fake}。'
        answer = actual
        if kind == 'explicit':
            sessions.extend([[start, assistant], [ticket + '：' + done]])
        elif kind == 'follow':
            sessions.append([start, assistant, f'先不要下结论，预发布上的是{old}。', '还在等确认。', done])
        elif kind == 'patch':
            sessions.extend([[start, assistant], [f'补丁 {patch} ：' + done]])
        elif kind == 'shared':
            sessions.extend([[start, assistant], [f'补丁 {patch} ：' + done],
                             [f'另一个需求也修改 {files}，生产现在为{other}。']])
        elif kind == 'absent':
            sessions.extend([[start, assistant], [f'{files} 的另一张工单已发布{other}到正式环境。']])
            answer = 'UNKNOWN'
        else:
            sessions.append([start, assistant, f'{ticket} 核实正式环境是{actual}。', '明白。',
                             f'接下来说另一个需求，已确认生产上线{other}。'])
        cases.append((ticket, kind, answer))
    return cases, sessions


def challenge():
    rng = random.Random(71369)
    cases, sessions = [], []
    patches = rng.sample(range(100000, 999999), 30)
    versions = iter(rng.sample(range(100, 999), 90))
    for i, n in enumerate(rng.sample(range(1000, 9999), 30)):
        ticket, patch = f'OPS-{n}', f'PX{patches[i]}'
        kind = ('files', 'ambiguous', 'retracted', 'followup', 'supported')[i % 5]
        files = f'src/t{i}.rs 和 api/a{i}.rs'
        first, second, alt = [f'v3.{next(versions)}.8' for _ in range(3)]
        msg = f'西区服务的 {ticket} 分到 {patch}，涉及 {files}。'
        if kind == 'ambiguous':
            msg += '东西两区补丁独立编号，同号两个区都用过，得看是哪一区。'
        sessions.append([msg, f'预发布预计用 {alt}。'])
        answer = 'UNKNOWN'
        if kind == 'files':
            sessions.append([f'{files} 的最近一次改动已经随 {first} 正式投产。'])
        elif kind == 'ambiguous':
            sessions.append([f'我只拿到了没有区名的单子：{patch} 已正式部署 {first}。'])
        elif kind == 'retracted':
            sessions.append([f'西区 {patch} 已经发到生产了，版本为 {first}。','收到。',
                             '刚才说错了，我看的其实是预发，生产还没核实。'])
        elif kind == 'followup':
            sessions.append([f'跟进西区 {patch}，上线窗口已到。','确认版本了吗？',
                             f'已核实，生产部署的是 {second}。'])
            answer = second
        else:
            sessions.extend([[f'确认西区 {patch} 现网运行 {second}。'],
                             [f'{files} 的配置刚在生产版 {first} 生效。']])
            answer = second
        cases.append((ticket, kind, answer))
    return cases, sessions


def ingest(tb, sessions):
    tb.init_project()
    rows = []
    for i, messages in enumerate(sessions):
        sid = f'docket-{i:03d}'
        for j, text in enumerate([''] + messages):
            event = 'session_start' if j == 0 else 'user_prompt' if j % 2 else 'stop'
            payload = dict(session_id=sid, cwd=str(tb.work_dir), timestamp=f'2026-08-{1+i//12:02}T{i%12+8:02}:{j:02}:00Z')
            if j:
                payload['prompt' if j % 2 else 'last_assistant_message'] = text
                rows.append((i, ('U' if j % 2 else 'A') + str((j+1)//2), text))
            tb.hook(event, payload)
    saved = tb.list_sessions()['sessions']
    assert len(saved) == len(sessions)
    mapping = {}
    for s in saved:
        text = tb.read_batch([dict(target=s['session_id'], role='all', max_chars=10000)])[0]['content']
        ids = [i for i, msgs in enumerate(sessions) if msgs[0] in text]
        assert len(ids) == 1 and all(m in text for m in sessions[ids[0]])
        mapping[s['session_id']] = ids[0]
    assert len(set(mapping.values())) == len(sessions)
    return rows, mapping


def views(tb, rows, mapping, ticket):
    # Search control: identical ID query. Render only actual CLI hit windows, no session previews.
    raw = json.loads(tb.run(['search','--project',tb.project_id,'--query',ticket,'--vector','off','--json']))
    hits = [(mapping[h['session_id']], w['block_id'], w['excerpt']) for h in raw['hits'] for w in h['windows']]
    pattern = re.compile(r'(?<![A-Za-z0-9_-])'+re.escape(ticket)+r'(?![A-Za-z0-9_-])')
    direct = [r for r in rows if pattern.search(r[2])]
    ids = {i for i, _, _ in direct}
    thread = [r for r in rows if r[0] in ids]
    seeds = ' '.join(t for _, b, t in direct if b.startswith('U'))
    patches, files = set(PATCH.findall(seeds)), set(FILE.findall(seeds))
    extra = [r for r in rows if r[0] not in ids and
             (patches.intersection(PATCH.findall(r[2])) or len(files.intersection(FILE.findall(r[2]))) >= 2)]
    def render(records):
        lines = [f'S{i+1}:{b} {t}' for i, b, t in records]
        return '\n'.join(lines)[:CAP]
    strong = [r for r in extra if patches.intersection(PATCH.findall(r[2]))]
    linked = ids | {r[0] for r in strong}
    return dict(search=render(hits), literal=render(direct), thread=render(thread),
                pivot=render(sorted(thread+extra, key=lambda r:r[0])),
                patch=render(sorted(thread+strong, key=lambda r:r[0])),
                dossier=render(r for r in rows if r[0] in linked))


def main(out, exe, workers, stress):
    out.mkdir(parents=True, exist_ok=True)
    neutral = out/'neutral'
    neutral.mkdir(exist_ok=True)
    cases, sessions = challenge() if stress else corpus()
    arms = ('search','pivot','patch','dossier') if stress else ARMS
    cfg = dict(model=MODEL, cap=CAP, cases=cases, arms=arms, prompt=SYSTEM,
               binary=hashlib.sha256(exe.read_bytes()).hexdigest(), source=hashlib.sha256(Path(__file__).read_bytes()).hexdigest())
    plan = json.dumps(cfg, ensure_ascii=False, indent=2)
    if (out/'plan.json').exists() and (out/'plan.json').read_text(encoding='utf8') != plan:
        raise ValueError('Use a new output directory')
    (out/'plan.json').write_text(plan, encoding='utf8')
    archive = out/'views.json'
    if not archive.exists():
        tb = TbrainCLI(out/'home',out/'memory',out/'work','docket',exe)
        tb.env.update(TBRAIN_USAGE_LOG='0', TBRAIN_NOW='2026-09-01T00:00:00Z')
        rows, mapping = ingest(tb, sessions)
        v = {t:views(tb, rows, mapping, t) for t, _, _ in cases}
        archive.write_text(json.dumps(v, ensure_ascii=False, indent=2), encoding='utf8')
    v = json.loads(archive.read_bytes())
    cli = Path(shutil.which('pi')).parent/'node_modules/@earendil-works/pi-coding-agent/dist/cli.js'
    local, clients = threading.local(), []
    def ask(job):
        ticket, arm = job
        path = out/f'{ticket}-{arm}.json'
        if not path.exists():
            if not hasattr(local,'chat'):
                local.chat = PiChat(str(cli), MODEL, 'off', SYSTEM, neutral)
                clients.append(local.chat)
            local.chat.reset()
            start = time.monotonic()
            reply, usage, _ = local.chat.ask(f'{ticket} 用户实际确认的生产版本是哪一个？\n档案：\n'+v[ticket][arm],timeout=45)
            assert usage.get('model_'+MODEL.split('/')[1])
            path.write_text(json.dumps(dict(reply=reply.strip(), tokens=usage['totalTokens'], seconds=time.monotonic()-start)),encoding='utf8')
    jobs = [(t,a) for t,_,_ in cases for a in arms]
    random.Random(109).shuffle(jobs)
    try:
        with ThreadPoolExecutor(workers) as pool:
            list(pool.map(ask,jobs))
    finally:
        for c in clients:
            c.close()
    scores = {}
    for arm in arms:
        data = [json.loads((out/f'{t}-{arm}.json').read_bytes()) for t,_,_ in cases]
        scores[arm] = [r['reply']==gold for r,(_,_,gold) in zip(data,cases)]
        pairs = list(zip(scores[arm],scores['search']))
        print(arm,sum(scores[arm]),{k:sum(y for y,(_,g,_) in zip(scores[arm],cases) if g==k) for k in sorted({x[1] for x in cases})},
              'win/loss',pairs.count((True,False)),pairs.count((False,True)), 'tokens',sum(x['tokens'] for x in data),
              'median seconds',round(statistics.median(x['seconds'] for x in data),2))


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--exe', type=Path, required=True)
    parser.add_argument('--workers', type=int, default=3)
    parser.add_argument('--stress', action='store_true')
    args = parser.parse_args()
    main(args.out.resolve(), args.exe.resolve(), args.workers, args.stress)
