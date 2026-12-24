"""拿各宿主自己的会话记录，和 Tbrain 存下的用户原话逐条对账。只读，不调模型。

    python bench/reconcile.py [--since 2026-12-01] [--memory D:/TbrainMemory] [--show 3]

只比 Tbrain 里有的会话，从会话开始记录前 30 秒算起（宿主可能先记下第一句）。"漏存"是
宿主记录里有而 Tbrain 没有的，"多存"反过来，"宿主通知"是误当成用户原话存下的系统通知。--show N 每场最多列出 N 条的开头（会显示原话，默认不显示）。
"""
import argparse, collections, json, os, pathlib, re, sys
from datetime import datetime, timedelta

HOME = pathlib.Path.home()
# 宿主自己插入、不是用户说的话（与 crates/tbrain-core/src/origin.rs 对应）
NOTICE = re.compile(r"\s*(<(task-notification|command-|local-command|system-reminder|user_instructions|environment_context|"
                    r"turn_aborted|subagent_notification|bash-(input|stdout|stderr)|user_action)|\[Request interrupted|Caveat: The messages below|"
                    r"This session is being continued|# AGENTS\.md instructions|Side conversation boundary\.|"
                    r"Your claude\.ai usage limit has reset)")

# 只在 Claude Code 本地执行、不会发给模型的命令
LOCAL = {"/clear", "/compact", "/config", "/context", "/cost", "/effort", "/exit", "/fast", "/help", "/hooks", "/login",
         "/logout", "/mcp", "/memory", "/model", "/permissions", "/resume", "/rewind", "/status", "/tasks", "/theme", "/usage"}


def when(text):
    return datetime.fromisoformat(re.sub(r"\.(\d{1,6})\d*", lambda m: "." + m[1].ljust(6, "0"), text.replace("Z", "+00:00")))


def key(text):
    return re.sub(r"\s+", "", text)[:80]


def rows(path):
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        try:
            row = json.loads(line)
        except ValueError:
            continue
        if isinstance(row, dict):
            yield row


def texts(content):
    if isinstance(content, str):
        return content
    return "\n".join(c.get("text", "") for c in content or [] if isinstance(c, dict) and c.get("type") in ("text", "input_text"))


def claude(path):
    for r in rows(path):
        if r.get("type") == "user" and not (r.get("isMeta") or r.get("isSidechain") or r.get("isCompactSummary")):
            text = texts(r["message"].get("content"))
            command = re.search(r"<command-name>(.*?)</command-name>", text, re.S)
            if command and command[1] in LOCAL:
                continue
            if command:
                args = re.search(r"<command-args>(.*?)</command-args>", text, re.S)
                text = f"{command[1]} {args[1] if args else ''}"
            yield r["timestamp"], text
        # 干活途中补发的话先排队，记录里是另一种行
        elif r.get("type") == "attachment" and (r.get("attachment") or {}).get("type") == "queued_command":
            if r["attachment"].get("commandMode", "prompt") == "prompt":
                yield r["timestamp"], texts(r["attachment"].get("prompt"))


def codex(path):
    for r in rows(path):
        p = r.get("payload") or {}
        if r.get("type") == "response_item" and p.get("type") == "message" and p.get("role") == "user":
            yield r["timestamp"], texts(p.get("content"))


def pi(path):
    for r in rows(path):
        m = r.get("message") or {}
        if r.get("type") == "message" and m.get("role") == "user":
            yield r["timestamp"], texts(m.get("content"))


def antigravity(path):
    for r in rows(path):
        if r.get("type") == "USER_INPUT" and r.get("source") == "USER_EXPLICIT":
            found = re.search(r"<USER_REQUEST>(.*)</USER_REQUEST>", r.get("content") or "", re.S)
            yield r["created_at"], found[1] if found else ""


HOSTS = {
    "claude": (claude, lambda i: HOME.glob(f".claude/projects/*/{i}.jsonl")),
    "codex": (codex, lambda i: HOME.glob(f".codex/sessions/*/*/*/rollout-*{i}.jsonl")),
    "pi": (pi, lambda i: HOME.glob(f".pi/agent/sessions/*/*{i}.jsonl")),
    "antigravity": (antigravity, lambda i: HOME.glob(f".gemini/antigravity*/brain/{i}/.system_generated/logs/transcript_full.jsonl")),
}


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("--since", default="2026-12-01")
    ap.add_argument("--memory")
    ap.add_argument("--show", type=int, default=0)
    a = ap.parse_args()
    home = pathlib.Path(os.environ.get("TBRAIN_HOME") or HOME / ".tbrain")
    memory = pathlib.Path(a.memory or json.loads((home / "config.json").read_text(encoding="utf-8"))["memory_root"])
    total = collections.defaultdict(collections.Counter)
    for file in sorted(memory.glob("*/sessions/*/*.md")):
        if file.name[:10] < a.since:
            continue
        text = file.read_text(encoding="utf-8-sig").replace("\r\n", "\n")
        head = dict(re.findall(r"^- (host|host_session_id|started_at): `([^`]*)`", text, re.M))
        host = head.get("host", "").lower()
        if host not in HOSTS:
            continue
        read, find = HOSTS[host]
        log = next(iter(find(head["host_session_id"])), None)
        if log is None:
            total[host]["找不到宿主记录"] += 1
            continue
        since = when(head["started_at"]) - timedelta(seconds=30)
        said = collections.Counter(key(t) for at, t in read(log) if key(t) and not NOTICE.match(t) and when(at) >= since)
        body = re.findall(r"^### U[\d-]+ \[[^\]]+\]\n(.*?)(?=^### [UA]\d[\d-]* \[|\Z)", text, re.M | re.S)
        body = [re.sub(r"^\\(?=### )", "", t, flags=re.M) for t in body]
        kept = collections.Counter(key(t) for t in body if not NOTICE.match(t))
        lost, extra = said - kept, kept - said
        total[host].update({"会话": 1, "说过": sum(said.values()), "存下": sum(kept.values()),
                            "漏存": sum(lost.values()), "多存": sum(extra.values()),
                            "宿主通知": sum(bool(NOTICE.match(t)) for t in body)})
        for name, items in (("漏存", lost), ("多存", extra)):
            for item in list(items)[:a.show]:
                print(f"{name} {host} {file.parts[-4]} {file.stem} | {item[:50]}")
    for host, t in total.items():
        print(host, " ".join(f"{k} {t[k]}" for k in ("会话", "说过", "存下", "漏存", "多存", "宿主通知", "找不到宿主记录")))


if __name__ == "__main__":
    main()
