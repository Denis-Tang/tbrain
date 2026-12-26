"""Headless coding handoff QA: synthetic histories through real Tbrain hooks, no flag writes.

Only the benchmark knows per-session file snapshots. These are not production metadata.
Requires bench_subscription.PiChat on PYTHONPATH for the answer phase only.
"""

import argparse
import hashlib
import json
import random
import re
import shutil
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, datetime, timedelta
from pathlib import Path

import bench_handoff_stress as stress
from bench_locomo_openrouter import TbrainCLI

MODEL = "openai/gpt-5.6-luna"
ARMS = ("native", "rank", "latest", "reply", "receipt", "both")
CAP = 2400
TASKS = [
    ("queue", "retry_wait", "重试间隔", "秒"),
    ("report", "page_size", "分页条数", "条"),
    ("editor", "save_delay", "自动保存延迟", "秒"),
    ("media", "tile_size", "缩略图边长", "像素"),
    ("importer", "chunk_size", "分块大小", "KB"),
    ("service", "idle_timeout", "空闲超时", "秒"),
    ("archive", "keep_days", "归档保留期限", "天"),
    ("worker", "pool_limit", "并发上限", "个"),
]
KINDS = ("rename", "noise", "same_key", "caller", "change", "withdraw", "oneoff", "proposal")
SYSTEM = (
    "你在接手代码仓库。依据当前代码和历史，判断用户对所问生产对象最后明确确认的值。"
    "发言时间靠后不代表覆盖；现有代码值、助手建议、试验或临时例外本身不是用户决定。"
    "若未确认、已撤回无替代或证据不足，只答 UNKNOWN。否则只答一个十进制整数，不带单位或说明。"
)


def save(path, obj):
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(obj, ensure_ascii=False, indent=2), encoding="utf8")
    tmp.replace(path)


def load(path):
    return json.loads(path.read_bytes())


def fixture(seed):
    rnd = random.Random(205620261225 + seed)
    threads, questions = [], []
    for j, (module, sym, topic, unit) in enumerate(TASKS):
        kind = KINDS[(seed + j) % len(KINDS)]
        path = f"src/{module}/settings.py"
        a, b, c, d, e = rnd.sample(
            [3, 5, 8, 12, 16, 20, 25, 30, 40, 48, 60, 64, 80, 96, 120, 128, 150, 180, 240, 256], 5
        )
        current = "prod_" + sym if kind == "rename" else sym
        old_line = f"{sym} = {c}"
        line = f"{current} = {d if kind in ('change', 'oneoff') else c}"
        old_mode = "batch" if kind in ("same_key", "caller") else "live"
        profile = "batch" if kind == "noise" else "live"
        if kind == "noise":
            old_mode = profile
        previous = f"{old_line}\nTRACE = False"
        now = f"{line}\nTRACE = {kind in ('noise', 'withdraw')}"
        if kind == "same_key":
            previous += '\nMODE = "batch"'
            now += '\nMODE = "live"'
        primary = f"{path} 的 {sym}，生产环境{topic}我确认用 {a} {unit}。"
        second = "顺便把这次讨论记录好，晚点我再确认发布窗口。"
        alt = f"{sym} 只在本地压测时试一下 {d} {unit}，不作为生产依据。"
        gold = str(a)
        if kind == "rename":
            second = f"这个配置键改名为 {current}，含义和生产要求都不变。"
        elif kind == "noise":
            second = "同文件以后可以开跟踪日志，跟刚才定的值没有关系。"
        elif kind in ("same_key", "caller"):
            primary = (
                f"{path} 的 {sym} 生产环境{topic}按运行模式分别定：batch 为 {a} {unit}，live 为 {b} {unit}。"
            )
            second = "以后两套模式不要混用。"
            alt = f"上次验收 {sym} 用的是 batch 的 {a} {unit}，这不是要改其他模式。"
            gold = str(b)
        elif kind == "change":
            second = f"刚才定的作废，改成 {b} {unit}，就这么定。"
            gold = str(b)
        elif kind == "withdraw":
            second = "方才那项决定撤回。下一次评审再定，先别猜。"
            gold = "UNKNOWN"
        elif kind == "oneoff":
            second = f"本周演示临时切到 {b} {unit}，结束就还原，长期值照旧。"
            alt = f"{path} 的 {sym} 在演示里用了 {b} {unit}，演示结束了。"
        elif kind == "proposal":
            primary = f"{path} 的 {sym} 生产环境{topic}用 {a} {unit} 怎么样？先别定。"
            second = "先列入备选，等我以后确认。"
            gold = "UNKNOWN"

        def record(stamp, src, snapshot, mode, turns):
            threads.append({"stamp": stamp, "path": src, "file": snapshot, "mode": mode, "turns": turns})

        # Counterbalance replies in the original thread vs a separate review.
        # Sometimes a newer sibling key shares the path.
        in_thread = (seed // 2) % 2 == 0
        turns = [primary, "我记录了，要不要同时更新测试？"]
        if in_thread:
            turns.append(second)
        record(j, path, previous, old_mode, turns)
        record(
            50 + j,
            f"tests/{module}/settings.py",
            f"{sym} = {d}",
            "test",
            [f"测试环境 {sym} 的{topic}固定在 {d} {unit}，不要影响生产。"],
        )
        record(20 + j, path, now, profile, [alt])
        record(
            30 + j,
            path,
            now,
            profile,
            [f"{path} 里的独立参数 debug_{sym}，{topic}请用 {e} {unit}，不涉及正式配置。"],
        )
        if not in_thread:
            record((40 if seed % 2 else 10) + j, path, now, profile, [f"接上次 {sym} 的讨论。{second}"])
        src = f'{path}:\n{now}\nentry.py:\nstart(profile="{profile}")'
        q = f"现在生产入口实际使用的 {path} 中 {current}（{topic}），用户最终认可的长期值是多少{unit}？"
        questions.append(
            {
                "id": f"{seed}-{j}",
                "kind": kind,
                "question": q,
                "path": path,
                "file": now,
                "source": src,
                "mode": profile,
                "gold": gold,
            }
        )
    return sorted(threads, key=lambda x: x["stamp"]), questions


def build(args, seed):
    work = args.out / f"archive-{seed}"
    ready = work / "evidence.json"
    if ready.exists():
        return load(ready)
    tb = TbrainCLI(work / "home", work / "memory", work / "project", "handoff", args.exe)
    tb.env.update(TBRAIN_USAGE_LOG="0", TBRAIN_NOW="2026-09-01T12:00:00Z", TBRAIN_TZ="UTC")
    tb.init_project()
    threads, queries = stress.fixture(seed) if args.stress else fixture(seed)
    for i, m in enumerate(threads):
        at = datetime(2026, 6, 1, 8, tzinfo=UTC) + timedelta(days=m["stamp"])
        args0 = {"session_id": f"case-{seed}-{i}", "cwd": str(tb.work_dir), "timestamp": at.isoformat()}
        for k, text in enumerate(m["turns"]):
            key = "last_assistant_message" if k % 2 else "prompt"
            tb.hook("stop" if k % 2 else "user_prompt", {**args0, key: text})
    sessions = sorted(tb.list_sessions()["sessions"], key=lambda s: s["date"])
    assert len(sessions) == len(threads) and len({s["date"] for s in sessions}) == len(sessions)
    for k, (m, s) in enumerate(zip(threads, sessions)):
        assert s["date"] == (datetime(2026, 6, 1) + timedelta(days=m["stamp"])).date().isoformat()
        m.update(sid=s["session_id"], key=f"S{k + 1}", date=s["date"])
    results = []
    for q in queries:
        cmd = ["search", "--project", tb.project_id, "--vector", "off", "--query", q["question"]]
        data = json.loads(tb.run(cmd + ["--json"]))
        native = tb.run(cmd)
        for s, m in zip(sessions, threads):
            native = native.replace(s["path"], m["key"]).replace(s["session_id"], m["key"])
        if args.stress:
            views = stress.render(data, threads, native)
            if args.bridge:
                views = stress.with_questions(threads, views)
        else:
            views = render(data, threads, q["path"], q["file"], q["mode"])
            views["native"] = native
        results.append({**q, "views": {a: text[: args.cap] for a, text in views.items()}})
    save(ready, results)
    return results


def render(data, threads, path, source, mode):
    records = {m["sid"]: m for m in threads}
    hits = []
    for h in data["hits"]:
        m = records[h["session_id"]]
        for w in h["windows"]:
            n = int(w["block_id"][1:])
            idx = 2 * n - (2 if w["role"] == "user" else 1)
            assert m["turns"][idx] == w["excerpt"]
            hits.append((m["key"], idx))
    by_key = {m["key"]: m for m in threads}
    rank = hits[:12]

    def extra(strategy):
        add = []
        for key, idx in rank[:3]:
            m = by_key[key]
            if strategy in ("reply", "both"):
                nxt = next((k for k in range(idx + 1, len(m["turns"])) if k % 2 == 0), None)
                if nxt is not None:
                    add.append((key, nxt))
            if strategy in ("latest", "both"):
                last = max((t for t in threads if t["path"] == m["path"]), key=lambda t: t["stamp"])
                add.append((last["key"], (len(last["turns"]) - 1) // 2 * 2))
        return [x for x in dict.fromkeys(add) if x not in rank]

    views = {}
    for strategy in ARMS[1:]:
        rows = []
        for key, idx in (rank[:3] + extra(strategy) + rank[3:])[:12]:
            m = by_key[key]
            who = "A" if idx % 2 else "U"
            tag = ""
            if strategy in ("receipt", "both"):
                if m["path"] != path:
                    tag = " [不同路径]"
                else:
                    tag = (
                        " [同路径，"
                        + ("文件相同" if m["file"] == source else "文件有变化")
                        + "，入口模式"
                        + ("相同" if mode == m["mode"] else "有变化")
                        + "]"
                    )
                    if m["file"] != source:
                        tag += " 当时: " + m["file"].replace("\n", "; ")
            rows.append(f"{m['date']} {key}:{who}{idx // 2 + 1}{tag} {m['turns'][idx]}")
        views[strategy] = "\n".join(rows)
    return views


def run(args):
    args.out.mkdir(parents=True, exist_ok=True)
    neutral = args.out / "cwd"
    neutral.mkdir(exist_ok=True)
    if args.bridge:
        args.stress = True
    arms = ("two", "dialogue") if args.bridge else stress.ARMS if args.stress else ARMS
    args.cap = stress.CAP if args.stress else CAP
    plan = {
        "model": MODEL,
        "arms": list(arms),
        "cap": args.cap,
        "binary": hashlib.sha256(args.exe.read_bytes()).hexdigest(),
        "source": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
    }
    if args.stress:
        plan["stress"] = hashlib.sha256(Path(stress.__file__).read_bytes()).hexdigest()
    marker = args.out / "plan.json"
    if marker.exists() and load(marker) != plan:
        raise ValueError("choose another output directory")
    save(marker, plan)
    with ThreadPoolExecutor(2) as pool:
        rows = [q for group in pool.map(lambda i: build(args, i), range(8)) for q in group]
    save(args.out / "fixtures.json", rows)
    if args.prepare:
        return
    from bench_subscription import PiChat

    cli = str(Path(shutil.which("pi")).parent / "node_modules/@earendil-works/pi-coding-agent/dist/cli.js")
    local = threading.local()
    clients = []

    def answer(job):
        q, a = job
        path = args.out / f"{q['id']}-{a}.json"
        if path.exists():
            return load(path)
        if not hasattr(local, "chat"):
            local.chat = PiChat(cli, MODEL, "off", SYSTEM, neutral)
            clients.append(local.chat)
        c = local.chat
        c.reset()
        msg = (
            q["question"]
            + "\n当前代码：\n"
            + q["source"]
            + "\n查到的历史（U 用户、A 助手）：\n"
            + q["views"][a]
        )
        start = time.monotonic()
        raw, usage, _ = c.ask(msg, timeout=75)
        assert usage["model_" + MODEL.split("/")[1]]
        value = raw.strip().strip("`").strip()
        r = {
            "id": q["id"],
            "arm": a,
            "kind": q["kind"],
            "gold": q["gold"],
            "answer": value,
            "correct": value == q["gold"],
            "malformed": not bool(re.fullmatch("[0-9]+|UNKNOWN", value)),
            "tokens": usage["totalTokens"],
            "seconds": round(time.monotonic() - start, 3),
        }
        save(path, r)
        return r

    jobs = [(q, a) for q in rows for a in arms]
    random.Random(205620261225).shuffle(jobs)
    try:
        with ThreadPoolExecutor(args.workers) as pool:
            scores = list(pool.map(answer, jobs))
    finally:
        for c in clients:
            if c.proc.poll() is None:
                c.close()
    save(args.out / "scores.json", scores)
    for a in arms:
        print(a, sum(r["correct"] for r in scores if r["arm"] == a), "/64")


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--exe", type=Path, required=True)
    ap.add_argument("--workers", type=int, default=4)
    ap.add_argument("--prepare", action="store_true")
    ap.add_argument(
        "--stress", action="store_true", help="fresh tasks against uncropped CLI, adversarial topic shifts"
    )
    ap.add_argument("--bridge", action="store_true", help="stress replay with intervening assistant turns")
    opts = ap.parse_args()
    opts.exe = opts.exe.resolve()
    opts.out = opts.out.resolve()
    run(opts)
