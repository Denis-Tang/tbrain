"""Headless Pi RPC client from bench/subscription at 99d5054, without its benchmark CLI."""
import json
import shutil
import subprocess
import threading
from pathlib import Path


class PiChat:
    """One pi process holding one conversation at a time."""

    def __init__(self, cli: str, model: str, thinking: str, system: str, cwd: Path):
        self.system, self.sent = system, 0
        self.proc = subprocess.Popen(
            [shutil.which("node"), cli, "--mode", "rpc", "--model", model, "--thinking", thinking,
             "--system-prompt", system, "--no-session", "--no-tools", "--no-extensions", "--no-mcp", "--no-skills",
             "--no-prompt-templates", "--no-context-files", "--no-approve"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, cwd=cwd)

    def _send(self, record: dict):
        self.proc.stdin.write(json.dumps(record).encode() + b"\n")
        self.proc.stdin.flush()

    def _events(self):
        for line in self.proc.stdout:  # bytes: splits on LF only, as the protocol requires
            event = json.loads(line)
            if event.get("type") == "response" and not event.get("success"):
                raise RuntimeError(f"pi: {event.get('error')}")
            yield event
        raise RuntimeError("pi exited")

    def reset(self):
        self._send({"type": "new_session"})
        next(e for e in self._events() if e.get("command") == "new_session")
        self.sent = 0

    def ask(self, text: str, timeout: int = 240) -> tuple[str, dict, str]:
        killer = threading.Timer(timeout, self.proc.kill)
        killer.start()
        try:
            self._send({"type": "prompt", "message": text})
            last = None
            for event in self._events():
                if event.get("type") == "message_end" and event["message"]["role"] == "assistant":
                    last = event["message"]
                elif event.get("type") == "agent_settled":
                    break
        finally:
            killer.cancel()
        if last is None or last.get("errorMessage"):
            raise RuntimeError((last or {}).get("errorMessage") or "no reply")
        out = "".join(p["text"] for p in last["content"] if p["type"] == "text")
        usage = {k: v for k, v in last["usage"].items() if isinstance(v, int)}
        if not out.strip():
            raise RuntimeError("empty reply")
        return out, {**usage, "model_" + last["model"]: 1}, last.get("stopReason", "")

    def close(self):
        self.proc.stdin.close()
        try:
            self.proc.wait(15)
        except subprocess.TimeoutExpired:
            self.proc.kill()
