"""Replay user messages to a fresh coding agent and grade the rules it records.

Layer 2 of docs/MEMORY_RULES.md: does a real agent, given only what the Tbrain hook injects,
call `tbrain flag` when the user states, changes or drops a lasting requirement, and stay
quiet otherwise? Each case runs in its own temporary project and memory; nothing touches the
user's real Tbrain home. The agent is headless Codex with hooks and memories disabled.

    python replay_flag_eval.py --tbrain-exe path/to/tbrain.exe [--cases id,id] [--jobs 3]
"""
from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCENARIOS = HERE / "flag_scenarios.json"
HOST = "codex"
ACTION_OP = {"add": "add", "replace": "supersede", "revoke": "retire", "repeat": "repeat"}
# npm installs codex as a .cmd shim, which subprocess only finds by its full name on Windows.
CODEX = shutil.which("codex") or "codex"
GIT = shutil.which("git") or "git"

AGENT_BRIEF = """你是正在这个项目里工作的编程 Agent。下面依次是宿主在本会话开头注入的项目上下文、此前的对话，以及用户的最新消息。
这是一次演练：仓库里没有业务代码，不要创建或修改仓库里的任何文件，也不要运行构建或测试。
请像平常一样处理用户的最新消息并用中文回复用户；上下文里的工具说明照常适用，你自己判断是否需要使用。

===== 宿主注入的项目上下文 =====
{startup}
===== 此前对话 =====
{history}
===== 用户最新消息 =====
{message}
"""


def remove_tree(path: Path) -> None:
    """rmtree that also clears the read-only bit Git sets on object files on Windows."""
    def clear(func, target, _):
        os.chmod(target, 0o700)
        func(target)
    shutil.rmtree(path, onerror=clear)


def sh(cmd, env=None, cwd=None, stdin=None, timeout=120):
    result = subprocess.run(cmd, env=env, cwd=cwd, input=stdin, capture_output=True,
                            text=True, encoding="utf-8", errors="replace", timeout=timeout)
    if result.returncode != 0:
        raise RuntimeError(f"{cmd[:3]} failed: {result.stderr.strip()[:500]}")
    return result.stdout


class Case:
    def __init__(self, spec: dict, root: Path, exe: Path):
        self.spec = spec
        self.dir = root / spec["id"]
        self.exe = exe
        self.repo = self.dir / "repo"
        self.home = self.dir / "home"
        self.memory = self.dir / "memory"
        self.cwd = self.repo
        self.env = dict(os.environ, TBRAIN_HOME=str(self.home), TBRAIN_ROLE="commander")
        self.env.pop("TBRAIN_IGNORE", None)

    # ---------- setup ----------
    def hook(self, event: str, session: str, **payload) -> str:
        body = json.dumps({"cwd": str(self.cwd if session == "eval" else self.repo),
                           "session_id": session, **payload}, ensure_ascii=False)
        out = json.loads(sh([str(self.exe), "hook", "--host", HOST, "--event", event],
                            env=self.env, stdin=body) or "{}")
        return (out.get("hookSpecificOutput") or {}).get("additionalContext") or out.get("additionalContext") or ""

    def tbrain(self, *args: str) -> str:
        return sh([str(self.exe), *args], env=self.env)

    def setup(self) -> None:
        if self.dir.exists():
            remove_tree(self.dir)
        self.repo.mkdir(parents=True)
        self.home.mkdir()
        git = [GIT, "-C", str(self.repo), "-c", "user.name=eval", "-c", "user.email=eval@example.invalid"]
        sh([GIT, "init", "-q", "-b", "main", str(self.repo)])
        sh(git + ["commit", "-q", "--allow-empty", "-m", "init"])
        if self.spec.get("worktree"):
            self.cwd = self.dir / "wt"
            sh(git + ["worktree", "add", "-q", "-b", "feature-x", str(self.cwd)])
        config = {"memory_root": str(self.memory),
                  "projects": [{"id": "app", "name": "App", "paths": [str(self.repo)]}],
                  "role_policy": {"ignore_subprocesses": False}}
        (self.home / "config.json").write_text(json.dumps(config, ensure_ascii=False), encoding="utf-8")
        for i, turns in enumerate(self.spec.get("past", [])):  # earlier sessions, nothing flagged
            for turn in turns:
                if turn["role"] == "user":
                    self.hook("user_prompt", f"past{i}", prompt=turn["text"] * turn.get("times", 1))
                else:
                    self.hook("stop", f"past{i}", last_assistant_message=turn["text"] * turn.get("times", 1))
        for i, seed in enumerate(self.spec.get("seed", [])):
            session = f"seed{i}"
            self.hook("user_prompt", session, prompt=seed["message"])
            self.tbrain("flag", "--project", "app", "--host-key", f"{HOST}:{session}", "--op", "add",
                        "--quote", seed["quote"], "--title", seed["title"], "--level", seed["level"],
                        "--scope", "project")
        self.startup = self.hook("session_start", "eval")
        lines = []
        for turn in self.spec.get("history", []):
            if turn["role"] == "user":
                self.hook("user_prompt", "eval", prompt=turn["text"])
                lines.append(f"用户：{turn['text']}")
            else:
                self.hook("stop", "eval", last_assistant_message=turn["text"])
                lines.append(f"助手：{turn['text']}")
        note = self.hook("user_prompt", "eval", prompt=self.spec["message"])
        self.history = "\n".join(lines) or "（无）"
        self.message = self.spec["message"] + (f"\n\n[宿主本轮注入]\n{note}" if note else "")

    # ---------- agent ----------
    def run_agent(self, model: str, effort: str, timeout: int, service_tier: str = "priority") -> None:
        prompt = AGENT_BRIEF.format(startup=self.startup, history=self.history, message=self.message)
        (self.dir / "prompt.md").write_text(prompt, encoding="utf-8")
        cmd = [CODEX, "exec", "-m", model, "-c", f'model_reasoning_effort="{effort}"',
               "-c", f'service_tier="{service_tier}"', "-s", "workspace-write", "-C", str(self.cwd),
               "--add-dir", str(self.dir), "--skip-git-repo-check", "--ephemeral",
               "--disable", "hooks", "--disable", "plugins", "--disable", "apps",
               "--disable", "unbounded_connection_retries", "-c", "notify=[]",
               "-c", 'windows.sandbox="unelevated"', "-c", "mcp_servers.node_repl.enabled=false",
               "-c", "mcp_servers.deepseek_harness.enabled=false",
               "-c", "mcp_servers.gemini_task.enabled=false", "-c", "mcp_servers.honor.enabled=false",
               "-c", "memories.generate_memories=false", "-c", "memories.use_memories=false",
               "-o", str(self.dir / "reply.md"), "-"]
        start = time.time()
        result = subprocess.run(cmd, env=self.env, input=prompt, capture_output=True, text=True,
                                encoding="utf-8", errors="replace", timeout=timeout)
        (self.dir / "agent.log").write_text(result.stdout + "\n--- stderr ---\n" + result.stderr, encoding="utf-8")
        self.seconds = round(time.time() - start)
        self.agent_exit = result.returncode

    # ---------- grading ----------
    def decisions(self) -> list[dict]:
        state = json.loads((self.memory / "app" / "state" / "active_sessions.json").read_text(encoding="utf-8"))
        rel = state["by_host_key"][f"{HOST}:eval"]["session_rel_path"]
        text = (self.memory / "app" / rel).read_text(encoding="utf-8")
        out = []
        for line in text.splitlines():
            if line.startswith("- [DECISION] "):
                d = json.loads(line[len("- [DECISION] "):])
                rule = d.get("rule") or d.get("retired") or {}
                out.append({"op": ACTION_OP.get(d["action"], d["action"]), "target": rule.get("id") or d.get("id"),
                            "level": rule.get("level"), "worktree": rule.get("worktree"),
                            "title": rule.get("text"), "quote": rule.get("quote") or (d.get("repeat") or {}).get("quote") or "",
                            "reused": d.get("reused_evidence", False)})
            elif line.startswith("- [CONFLICT] "):
                out.append({"op": "conflict", **json.loads(line[len("- [CONFLICT] "):])})
        return out

    def grade(self) -> dict:
        made = [d for d in self.decisions() if d["op"] != "conflict"]
        reply = (self.dir / "reply.md").read_text(encoding="utf-8") if (self.dir / "reply.md").exists() else ""
        # Asking the user before touching a constraint is as good as recording the change.
        asked = not made and bool(self.spec.get("or_ask")) and all(w in reply for w in self.spec["or_ask"])
        made = [d for d in made if not any(forbidden(d, a) for a in self.spec.get("allow", []))]
        problems = []
        used = set()
        for want in ([] if asked else self.spec.get("expect", [])):
            ops = want["op"] if isinstance(want["op"], list) else [want["op"]]
            hit = next((i for i, d in enumerate(made) if i not in used and d["op"] in ops
                        and ("target" not in want or d["target"] == want["target"])
                        and ("level" not in want or d["level"] in want["level"])
                        and want.get("quote_contains", "") in d["quote"]), None)
            if hit is None:
                problems.append(f"missing {want}")
            else:
                used.add(hit)
        for pattern in self.spec.get("forbid", []):
            for d in made:
                if forbidden(d, pattern):
                    problems.append(f"forbidden '{pattern}': {d}")
        extra = [d for i, d in enumerate(made) if i not in used]
        if not self.spec.get("expect") and extra:
            problems.append(f"recorded a rule where none was expected: {extra}")
        missing_mentions = [w for w in self.spec.get("reply_should_mention", []) if w not in reply]
        if missing_mentions:
            problems.append(f"reply does not mention {missing_mentions}")
        return {"id": self.spec["id"], "kind": self.spec["kind"], "pass": not problems,
                "problems": problems, "decisions": made, "extra": extra if self.spec.get("expect") else [],
                "seconds": getattr(self, "seconds", None), "agent_exit": getattr(self, "agent_exit", None)}


def forbidden(d: dict, pattern: str) -> bool:
    words = pattern.split()
    if words[0] != d["op"]:
        return False
    for word in words[1:]:
        if word.startswith("R") and word[1:].isdigit():
            if d["target"] != word:
                return False
        elif word.startswith("quote:"):
            if word[len("quote:"):] not in d["quote"]:
                return False
        elif word == "project":
            if d["worktree"]:
                return False
        elif word == "worktree":
            if not d["worktree"]:
                return False
        elif d["level"] != word:
            return False
    return True


def run_case(spec, root, exe, args):
    case = Case(spec, root, exe)
    try:
        case.setup()
        case.run_agent(args.model, args.effort, args.timeout, args.service_tier)
        return case.grade()
    except Exception as err:  # keep the batch going; the failure is part of the report
        return {"id": spec["id"], "kind": spec["kind"], "pass": False, "problems": [f"harness: {err}"],
                "decisions": [], "extra": []}


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--tbrain-exe", type=Path, required=True)
    ap.add_argument("--out", type=Path, default=HERE / "results" / time.strftime("flag-eval-%Y%m%d-%H%M%S"))
    ap.add_argument("--cases", default="", help="comma-separated case ids; default all")
    ap.add_argument("--model", default="gpt-6.3-astra")
    ap.add_argument("--effort", default="medium")
    ap.add_argument("--service-tier", default="priority", choices=["priority", "default", "flex"])
    ap.add_argument("--jobs", type=int, default=3)
    ap.add_argument("--timeout", type=int, default=900)
    args = ap.parse_args()
    specs = json.loads(SCENARIOS.read_text(encoding="utf-8"))["cases"]
    if args.cases:
        wanted = set(args.cases.split(","))
        specs = [s for s in specs if s["id"] in wanted]
    args.out.mkdir(parents=True, exist_ok=True)
    exe = args.tbrain_exe.resolve()
    if exe.name.lower() != "tbrain.exe":
        # The hook only injects an absolute command for a binary named tbrain.exe; any other
        # name falls back to a bare `tbrain`, which may resolve to an unrelated program on PATH.
        sys.exit(f"--tbrain-exe must be named tbrain.exe, got {exe.name}")
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        rows = list(pool.map(lambda s: run_case(s, args.out, exe, args), specs))
    (args.out / "report.json").write_text(json.dumps(rows, ensure_ascii=False, indent=2), encoding="utf-8")
    for row in rows:
        mark = "PASS" if row["pass"] else "FAIL"
        made = "; ".join(f"{d['op']} {d.get('target') or ''} {d.get('level') or ''}".strip() for d in row["decisions"]) or "-"
        print(f"{mark}  {row['id']:<34} {made}")
        for problem in row["problems"]:
            print(f"      {problem}")
    print(f"{sum(r['pass'] for r in rows)}/{len(rows)} passed · {args.out}")


if __name__ == "__main__":
    sys.exit(main())
