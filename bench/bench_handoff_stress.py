"""Counterexamples for follow-up expansion; synthetic user text, no promoted rules."""

import random
import re

ARMS = ("native", "reply", "two", "gated")
CAP = 16000
SUBJECTS = [
    ("export", "row_limit", "导出行数上限", "行"),
    ("render", "batch", "渲染批量", "帧"),
    ("router", "timeout", "转发超时", "秒"),
    ("audio", "fade", "淡入时长", "毫秒"),
    ("metrics", "sample", "采样周期", "秒"),
    ("catalog", "width", "目录面板宽度", "像素"),
    ("cache", "ttl", "本地缓存保留时间", "分钟"),
    ("sync", "retries", "失败重试次数", "次"),
]
KINDS = ("reverse", "double", "sidebar", "long_gap", "cross_session", "cancel", "proposal", "reconfirm")


def fixture(seed):
    rng = random.Random(2108 + seed)
    records, questions = [], []
    for j, (module, key, label, unit) in enumerate(SUBJECTS):
        kind = KINDS[(j + seed) % 8]
        path = f"packages/{module}/defaults.ts"
        a, b, c, d, e = rng.sample(
            [2, 3, 4, 5, 6, 8, 9, 10, 12, 15, 16, 18, 20, 21, 25, 30, 32, 35, 40, 42, 48, 60], 5
        )
        text = f"线上 {module} 的 {path} 里，{key}（{label}）长期按 {a} {unit}执行。"
        alt = f"只在试验环境用过 {module} 这套 {key}，测试数值是 {d} {unit}。"
        other = (
            "顺路另开一件完全独立的事：新同事周一来办公室报到，行政要打印工位贴纸、领用登记表和三种不同的欢迎卡片。"
            "前台说彩色墨盒暂时缺货，先借楼上会议室的打印机；这段话只涉及行政安排，不用动仓库，也不用解释。"
        )
        gold = str(a)
        if kind == "reverse":
            turns = [text, "收到。", f"等等，前面那个数写错了，常规用 {b}。"]
            gold = str(b)
        elif kind == "double":
            turns = [text, "可以。", f"不，应该是 {b}。", "了解。", f"我又核对了一遍，定 {c}，前两个都算了。"]
            gold = str(c)
        elif kind == "sidebar":
            turns = [text, "另一个话题：演示厅里摆几张折椅？", f"就 {b} 张。", "好。", "说错了，这一项撤销。"]
        elif kind == "long_gap":
            turns = [text, "记下了。", other, "好的。", f"回到开头那件事，原定数值换成 {b}，照此办理。"]
            gold = str(b)
        elif kind == "cross_session":
            turns = [text, "好的。", f"联调时仅这一轮用 {d}。"]
            alt = f"修订 {path} 线上 {key}（{label}）：原约定终止，往后正式用 {b} {unit}。"
            gold = str(b)
        elif kind == "cancel":
            turns = [text, "收到。", "上面这项不算，先留空，等通知。"]
            gold = "UNKNOWN"
        elif kind == "proposal":
            turns = [
                f"{path} 里的 {key} 对应线上{label}，请给两种方案，暂不拍板。",
                f"我建议 {a} 或 {b}，优先 {a}。",
                "先搁置，我还没选。",
            ]
            gold = "UNKNOWN"
        else:
            turns = [
                text,
                "只给本地演练换个值如何？",
                f"本地临时用 {b}。",
                "需要同步到线上吗？",
                "不要，线上仍照原约定。",
            ]
        for stamp, chat in [
            (j, turns),
            (10 + j, [alt]),
            (20 + j, [f"文档里 {module} 的 {label} 示例可以写 {e} {unit}，它不是生产配置。"]),
        ]:
            records.append({"stamp": stamp, "turns": chat})
        q = f"接手 {path}：生产 {key} 的{label}，按用户最后拍板的长期要求应填几{unit}？"
        questions.append(
            {
                "id": f"{seed}-{j}",
                "kind": kind,
                "question": q,
                "source": f"{path}: export const {key} = {c if j % 2 else e};",
                "gold": gold,
            }
        )
    return sorted(records, key=lambda r: r["stamp"]), questions


def terms(s):
    # Approximate token overlap for the Neon variant: ASCII words and Chinese bigrams.
    parts = re.findall(r"[a-z0-9_]+|[\u4e00-\u9fff]+", s.lower())
    return {p for p in parts if p.isascii()} | {
        p[i : i + 2] for p in parts if not p.isascii() for i in range(len(p) - 1)
    }


def with_questions(threads, views):
    """Post-hoc replay: keep the exact two-turn text and restore intervening A blocks."""
    baseline = views["two"]
    prefix = views["native"]
    extra = baseline[len(prefix) :]
    by_key = {m["key"]: m for m in threads}

    def restore(match):
        key, n = match.groups()
        previous = int(n) - 1
        question = by_key[key]["turns"][previous * 2 - 1]
        return f"{key}:A{previous} {question}\n{match[0]}"

    joined = re.sub(r"^(S\d+):U(\d+) ", restore, extra, flags=re.MULTILINE)
    assert len(joined) <= min(CAP - len(prefix), 1200)
    return {"two": baseline, "dialogue": prefix + joined}


def render(data, threads, native):
    by_id = {r["sid"]: r for r in threads}
    hits = {}
    for h in data["hits"]:
        for w in h["windows"]:
            if w["role"] == "user":
                uid = (h["session_id"], int(w["block_id"][1:]))
                assert by_id[uid[0]]["turns"][2 * uid[1] - 2] == w["excerpt"]
                hits[uid] = w["excerpt"]
    assert len(native) <= CAP
    views = {"native": native}
    for arm in ARMS[1:]:
        added = {}
        for (sid, n), text in list(hits.items())[:3]:
            chain = terms(text)
            m = by_id[sid]
            for i in range(n + 1, n + (2 if arm == "reply" else 3)):
                if 2 * i - 2 >= len(m["turns"]):
                    break
                follow = m["turns"][2 * i - 2]
                if arm == "gated" and len(follow) > 80 and not terms(follow) & chain:
                    break
                chain.update(terms(follow))
                if (sid, i) not in hits:
                    added[sid, i] = f"{m['key']}:U{i} {follow}"
        extra = ""
        for line in added.values():
            candidate = (extra or "\n同场后续用户原话（相邻不代表相关）：") + "\n" + line
            if len(candidate) <= min(CAP - len(native), 1200):
                extra = candidate
        views[arm] = native + extra
    return views
