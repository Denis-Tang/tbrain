"""LoCoMo reader benchmark using the Rust Tbrain CLI and OpenRouter."""
from __future__ import annotations

import argparse
import collections
import hashlib
import json
import os
import random
import re
import shutil
import subprocess
import sys
import threading
import time
import traceback
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor, as_completed
from datetime import datetime, timezone
from pathlib import Path

from bench_support import (
    RESULTS, TOOL_CHAR_CAP, TRACE_VERSION, add_paths, add_sampling, check_sampling,
    dump_json, group_summary, load_json, require_file, tool_observation, write_json,
)
from replay import check_memory, seal_memory

EXPECTED_DATA_SHA256 = "79fa87e90f04081343b8c8debecb80a9a6842b76a7aa537dc9fdf651ea698ff4"

MODEL = "openai/gpt-4o-mini"
PROVIDER_ORDER: list[str] = ["Azure"]
ALLOW_FALLBACKS: bool = False
PROVIDER_HITS: collections.Counter = collections.Counter()
COST_USD: float = 0.0
MAX_COST_USD: float = 0.35
MAX_TOKENS = 4096
SEED = 20261207

# Generic, domain-neutral reader prompt (5 lines, zero task-specific heuristics or examples)
SYSTEM_PROMPT = """You are an AI assistant answering questions about past conversations using ONLY the project's Tbrain memory CLI commands (`list`, `search`, `read`).
Base your answer strictly on retrieved conversation logs; do not guess or invent unsupported facts.
If the conversation records do not contain enough information to answer the question (or its premise is not supported), clearly state that the information is not available in the conversation history.
Write search queries in the same language as the conversation logs, and give a concise, direct final answer.
Respond with ONLY a single JSON object containing `"action"`:
- {"action": "list", "since": "YYYY-MM-DD", "until": "YYYY-MM-DD", "with_preview": false}
- {"action": "search", "query": "keywords", "mode": "any" | "all", "group_by": "relevance" | "session", "page": 1, "limit": 8, "since": "YYYY-MM-DD", "until": "YYYY-MM-DD"}
- {"action": "read", "targets": [{"target": "sessions/...md or session_id", "view": "auto" | "raw" | "pruned", "start": 1, "limit": 160, "around_block": "U1"}]}
- {"action": "answer", "answer": "concise direct final answer"}"""

PROMPT_SHA256 = hashlib.sha256(SYSTEM_PROMPT.encode("utf-8")).hexdigest()[:16]

ABORT_EVENT = threading.Event()
QUOTA_EVENT = threading.Event()
QUOTA_DETAIL = ""
LOCK = threading.Lock()
DIRECT_OPENER = urllib.request.build_opener()


class QuotaExhaustedError(RuntimeError):
    pass


def is_quota_error(status: int, body: str) -> bool:
    low = (body or "").lower()
    if status == 402:
        return True
    markers = (
        "insufficient_quota",
        "quota exceeded",
        "exceeded your current quota",
        "insufficient balance",
        "credit balance",
        "out of credits",
        "no remaining quota",
        "billing",
        "account_deactivated",
        "quota_exhausted",
    )
    return any(m in low for m in markers)


def trip_quota(detail: str):
    global QUOTA_DETAIL
    with LOCK:
        if not QUOTA_DETAIL:
            QUOTA_DETAIL = detail[:500]
    QUOTA_EVENT.set()
    ABORT_EVENT.set()


def load_provider() -> tuple[str, str]:
    env_key = os.environ.get("OPENROUTER_API_KEY", "").strip()
    if env_key:
        return "https://openrouter.ai/api/v1", env_key
    home = Path.home() / ".pi" / "agent"
    auth = json.loads((home / "auth.json").read_text(encoding="utf-8"))
    entry = auth.get("openrouter")
    if isinstance(entry, dict):
        key = entry.get("key") or entry.get("apiKey") or entry.get("token")
    elif isinstance(entry, str):
        key = entry
    else:
        key = None
    if not key:
        raise RuntimeError("OpenRouter API key not found in ~/.pi/agent/auth.json or OPENROUTER_API_KEY")
    return "https://openrouter.ai/api/v1", key


_PROVIDER: tuple[str, str] | None = None


def provider() -> tuple[str, str]:
    global _PROVIDER
    with LOCK:
        if _PROVIDER is None:
            _PROVIDER = load_provider()
        return _PROVIDER


def fetch_key_spend() -> float | None:
    base_url, api_key = provider()
    try:
        req = urllib.request.Request(
            base_url + "/credits",
            headers={"Authorization": "Bearer " + api_key, "User-Agent": "tbrain-eval/1.0"},
        )
        with DIRECT_OPENER.open(req, timeout=15) as r:
            obj = json.loads(r.read().decode("utf-8", "replace"))
            data = obj.get("data") or {}
            spend = data.get("total_usage")
            return float(spend) if spend is not None else None
    except Exception:
        return None


class RateLimiter:
    def __init__(self, rpm=1200, tpm=25_000_000):
        self.lock = threading.Lock()
        self.events = collections.deque()
        self.rpm = rpm
        self.tpm = tpm
        self.cap = tpm
        self.hits = 0

    def acquire(self, est_tokens: int):
        while True:
            if QUOTA_EVENT.is_set():
                raise QuotaExhaustedError(QUOTA_DETAIL or "quota exhausted")
            if ABORT_EVENT.is_set():
                raise InterruptedError("aborted")
            with self.lock:
                now = time.monotonic()
                while self.events and self.events[0][0] < now - 60:
                    self.events.popleft()
                used = sum(t for _, t in self.events)
                if len(self.events) < self.rpm and used + est_tokens <= self.cap:
                    self.events.append((now, est_tokens))
                    return
            time.sleep(0.1)

    def note_success(self):
        with self.lock:
            if self.cap < self.tpm:
                self.cap = min(self.tpm, self.cap * 1.03 + 20_000)

    def note_throttle(self, retry_after: float | None):
        with self.lock:
            self.hits += 1
            self.cap = max(500_000, self.cap * 0.75)
        time.sleep(retry_after if retry_after else 3.0)


LIMITER = RateLimiter()


def _post(path: str, payload: dict, timeout: int = 240) -> dict:
    base_url, api_key = provider()
    body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
    req = urllib.request.Request(
        base_url + path,
        data=body,
        method="POST",
        headers={
            "Content-Type": "application/json",
            "Authorization": "Bearer " + api_key,
            "User-Agent": "tbrain-eval/1.0",
        },
    )
    with DIRECT_OPENER.open(req, timeout=timeout) as resp:
        raw = resp.read().decode("utf-8", errors="replace")
        data = json.loads(raw)
        if data.get("error") and is_quota_error(resp.status, raw):
            trip_quota(f"API error: {raw[:400]}")
            raise QuotaExhaustedError(raw[:400])
        return data


def llm_call(messages: list[dict], cache_dir: Path, label: str, effort: str = "none",
             max_tokens: int = MAX_TOKENS, retries: int = 6, *,
             temperature: float = 0.0, rep: int = 1) -> tuple[str, dict, str]:
    cache_dir.mkdir(parents=True, exist_ok=True)
    digest = hashlib.sha1(
        json.dumps({
            "m": MODEL,
            "provider_order": PROVIDER_ORDER,
            "allow_fallbacks": ALLOW_FALLBACKS,
            "label": label,
            "rep": rep,
            "temperature": temperature,
            "effort": effort,
            "max_tokens": max_tokens,
            "messages": messages,
        }, ensure_ascii=False).encode("utf-8")
    ).hexdigest()[:18]
    cache_file = cache_dir / f"{label}_{digest}.json"
    if cache_file.exists():
        cached = json.loads(cache_file.read_text(encoding="utf-8"))
        prov = cached.get("provider")
        if prov:
            with LOCK:
                PROVIDER_HITS[prov] += 1
        usage = dict(cached.get("usage", {}))
        usage["cost"] = 0.0
        return cached["text"], usage, cached.get("finish", "cached")

    est_tokens = max(int(sum(len(m.get("content", "")) for m in messages) / 3.5), 1)
    delay = 3.0
    last_err = "unknown"
    for _ in range(retries):
        if QUOTA_EVENT.is_set():
            raise QuotaExhaustedError(QUOTA_DETAIL or "quota exhausted")
        if ABORT_EVENT.is_set():
            raise InterruptedError("Aborted")
        LIMITER.acquire(est_tokens)
        payload = {
            "model": MODEL,
            "messages": messages,
            "max_tokens": max_tokens,
            "temperature": temperature,
        }
        if effort and effort != "none":
            payload["reasoning_effort"] = effort
        if PROVIDER_ORDER:
            payload["provider"] = {
                "order": PROVIDER_ORDER,
                "allow_fallbacks": ALLOW_FALLBACKS,
            }
        try:
            data = _post("/chat/completions", payload)
        except QuotaExhaustedError:
            raise
        except urllib.error.HTTPError as err:
            err_body = ""
            try:
                err_body = err.read().decode("utf-8", errors="replace")
            except Exception:
                pass
            last_err = f"HTTP {err.code}: {err_body[:200]}"
            if is_quota_error(err.code, err_body):
                trip_quota(f"HTTP {err.code}: {err_body[:400]}")
                raise QuotaExhaustedError(f"HTTP {err.code}: {err_body[:400]}")
            if err.code == 429:
                ra = (err.headers.get("retry-after") or "").strip()
                LIMITER.note_throttle(float(ra) if ra.replace(".", "").isdigit() else None)
                continue
            if err.code >= 500:
                time.sleep(delay)
                delay = min(delay * 2, 60)
                continue
            raise RuntimeError(f"HTTP {err.code}: {err_body[:300]}")
        except Exception as exc:
            last_err = f"{type(exc).__name__}: {str(exc)[:200]}"
            time.sleep(delay)
            delay = min(delay * 2, 60)
            continue

        choice = data["choices"][0]
        text = choice["message"].get("content") or ""
        usage = data.get("usage") or {}
        finish = choice.get("finish_reason") or ""
        prov = data.get("provider") or "unknown"
        if not text.strip():
            last_err = f"empty content (finish={finish})"
            time.sleep(delay)
            delay = min(delay * 2, 60)
            continue

        with LOCK:
            PROVIDER_HITS[prov] += 1
            global COST_USD
            req_cost = float(usage.get("cost") or 0.0)
            COST_USD += req_cost
        if MAX_COST_USD > 0 and COST_USD >= MAX_COST_USD:
            trip_quota(f"Budget cap reached: ${COST_USD:.4f} >= ${MAX_COST_USD:.4f}")
        cache_file.write_text(
            json.dumps({"text": text, "usage": usage, "finish": finish, "provider": prov, "id": data.get("id")}, ensure_ascii=False),
            encoding="utf-8",
        )
        LIMITER.note_success()
        return text, usage, finish

    raise RuntimeError(f"LLM call failed after {retries} retries ({label}): {last_err}")


def parse_json_obj(text: str) -> dict:
    s = text.strip()
    if s.startswith("```"):
        lines = s.splitlines()
        s = "\n".join(lines[1:-1] if len(lines) > 1 and lines[-1].strip().startswith("```") else lines[1:]).strip()
    idx = s.find("{")
    if idx != -1:
        obj, _ = json.JSONDecoder().raw_decode(s[idx:])
        if isinstance(obj, dict):
            return obj
    raise ValueError(f"Cannot parse JSON object from: {s[:200]}")


# ---------------------------------------------------------------- LoCoMo Time Parser

MONTHS = {
    "january": 1, "jan": 1, "february": 2, "feb": 2, "march": 3, "mar": 3,
    "april": 4, "apr": 4, "may": 5, "june": 6, "jun": 6, "july": 7, "jul": 7,
    "august": 8, "aug": 8, "september": 9, "sep": 9, "sept": 9,
    "october": 10, "oct": 10, "november": 11, "nov": 11, "december": 12, "dec": 12,
}
LOCOMO_DT_RE = re.compile(
    r"^\s*(\d{1,2}):(\d{2})\s*(am|pm)\s+on\s+(\d{1,2})\s+([A-Za-z]+),?\s+(\d{4})\s*$",
    re.IGNORECASE,
)


def parse_locomo_datetime(raw: str) -> str:
    m = LOCOMO_DT_RE.match(raw or "")
    if not m:
        raise ValueError(f"Unrecognized LoCoMo session_date_time: {raw!r}")
    hour = int(m.group(1))
    minute = int(m.group(2))
    ampm = m.group(3).lower()
    day = int(m.group(4))
    mon_str = m.group(5).lower()
    year = int(m.group(6))
    if mon_str not in MONTHS:
        raise ValueError(f"Unknown month {mon_str!r} in {raw!r}")
    if hour == 12:
        hour = 0 if ampm == "am" else 12
    elif ampm == "pm":
        hour += 12
    dt = datetime(year, MONTHS[mon_str], day, hour, minute, 0, tzinfo=timezone.utc)
    return dt.strftime("%Y-%m-%dT%H:%M:%SZ")


# ---------------------------------------------------------------- Real Rust Tbrain CLI

class TbrainCLI:
    def __init__(self, tbrain_home: Path, memory_root: Path, work_dir: Path, project_name: str, exe: Path):
        self.exe = exe
        self.last_command = None
        self.last_stdout = ""
        self.tbrain_home = tbrain_home
        self.memory_root = memory_root
        self.work_dir = work_dir
        self.project_name = project_name
        self.project_id = project_name
        self.env = os.environ.copy()
        self.env["TBRAIN_HOME"] = str(tbrain_home)
        self.env["TBRAIN_ROLE"] = "commander"
        self.env["TBRAIN_DISABLE_PUSH_RECALL"] = "1"
        # Dataset timestamps carry no zone and are stored as UTC; read local dates in UTC too.
        self.env["TBRAIN_TZ"] = "UTC"
        for pk in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"):
            self.env.pop(pk, None)
        self.env["NO_PROXY"] = "*"
        self.env["no_proxy"] = "*"

    def run(self, args: list[str], stdin_obj=None, timeout: int = 120) -> str:
        self.last_command = {"argv": args}
        if stdin_obj is not None:
            self.last_command["stdin_json"] = stdin_obj
        self.last_stdout = ""
        cmd = [str(self.exe), *args]
        inp = dump_json(stdin_obj).encode("utf-8") if stdin_obj is not None else None
        try:
            proc = subprocess.run(cmd, input=inp, capture_output=True, env=self.env,
                                  cwd=self.work_dir, timeout=timeout)
        except subprocess.TimeoutExpired as err:
            self.last_stdout = (err.stdout or b"").decode("utf-8", "replace")
            raise
        self.last_stdout = proc.stdout.decode("utf-8", "replace")
        if proc.returncode != 0:
            err = (proc.stderr or proc.stdout).decode("utf-8", "replace").strip()
            if "QUOTA_EXHAUSTED" in err or is_quota_error(0, err):
                trip_quota(f"tbrain: {err[:400]}")
                raise QuotaExhaustedError(err[:400])
            raise RuntimeError(f"tbrain {' '.join(args)} failed: {err[:400]}")
        return self.last_stdout.strip()

    def init_project(self, configure_llm: bool = False) -> Path:
        self.tbrain_home.mkdir(parents=True, exist_ok=True)
        self.memory_root.mkdir(parents=True, exist_ok=True)
        self.work_dir.mkdir(parents=True, exist_ok=True)
        cfg_args = ["config", "--memory-root", str(self.memory_root)]
        if configure_llm:
            base_url, api_key = provider()
            cfg_args += [
                "--base-url", base_url,
                "--api-key", api_key,
                "--model", MODEL,
                "--timeout-secs", "180",
            ]
        self.run(cfg_args)
        proj_out = self.run(["project", "add", self.project_name, str(self.work_dir)])
        proj = json.loads(proj_out)
        self.project_id = proj["id"]
        return self.memory_root / proj["id"]

    def hook(self, event: str, payload: dict) -> dict:
        out = self.run(["hook", "--host", "pi", "--event", event], stdin_obj=payload)
        return json.loads(out) if out else {}

    def list_sessions(self, since: str | None = None, until: str | None = None, with_preview: bool = False) -> dict:
        args = ["list", "--project", self.project_id, "--json"]
        if since:
            args += ["--since", since]
        if until:
            args += ["--until", until]
        if with_preview:
            args.append("--with-preview")
        return json.loads(self.run(args))

    def search(self, query: str, mode: str = "any", role: str = "all", view: str = "auto",
               since: str | None = None, until: str | None = None, limit: int = 8,
               max_windows: int = 3, snippet_chars: int = 900,
               group_by: str = "relevance", page: int = 1) -> dict:
        if isinstance(query, list):
            query = " ".join(str(x) for x in query)
        q = str(query or "").strip()
        if not q:
            return {"hits": [], "error": "empty query"}
        args = [
            "search", "--project", self.project_id, "--query", q,
            "--mode", mode if mode in ("any", "all") else "any",
            "--role", role if role in ("all", "user", "assistant") else "all",
            "--view", view if view in ("auto", "raw", "pruned") else "auto",
            "--limit", str(max(1, min(int(limit or 8), 12))),
            "--max-windows", str(max(1, min(int(max_windows or 3), 4))),
            "--snippet-chars", str(max(200, min(int(snippet_chars or 900), 1500))),
            "--group-by", group_by if group_by in ("relevance", "session") else "relevance",
            "--page", str(max(1, min(int(page or 1), 20))),
            "--json",
        ]
        if since:
            args += ["--since", since]
        if until:
            args += ["--until", until]
        return json.loads(self.run(args))

    def read_batch(self, requests: list[dict]) -> list[dict]:
        cleaned = []
        for req in requests[:5]:
            t = str(req.get("target") or req.get("path") or "").strip()
            if not t:
                continue
            item = {
                "target": t,
                "role": req.get("role") if req.get("role") in ("all", "user", "assistant") else "all",
                "view": req.get("view") if req.get("view") in ("auto", "raw", "pruned") else "auto",
                "start": max(1, int(req.get("start") or 1)),
                "limit": max(1, min(int(req.get("limit") or 160), 300)),
                "max_chars": max(500, min(int(req.get("max_chars") or 10000), 16000)),
                "start_char": max(0, int(req.get("start_char") or 0)),
            }
            if req.get("around_line") is not None:
                item["around_line"] = max(1, int(req["around_line"]))
            if req.get("around_block"):
                item["around_block"] = str(req["around_block"]).strip()
            cleaned.append(item)
        if not cleaned:
            return []
        return json.loads(self.run(["read", "--project", self.project_id, "--stdin-json", "--json"], stdin_obj=cleaned))

    def tool(self, kind: str, act: dict, cap: int):
        self.last_command, self.last_stdout = None, ""
        engine_truncated = False
        partial_error = False
        try:
            if kind == "list":
                obs = self.list_sessions(act.get("since"), act.get("until"),
                                         bool(act.get("with_preview", False)))
                obs["sessions"] = [row for row in obs.get("sessions", []) if row.get("user_blocks", 0) > 0]
            elif kind == "search":
                obs = self.search(
                    query=act.get("query", ""), mode=str(act.get("mode") or "any"),
                    role=str(act.get("role") or "all"), view=str(act.get("view") or "auto"),
                    since=act.get("since"), until=act.get("until"), limit=int(act.get("limit") or 8),
                    group_by=str(act.get("group_by") or "relevance"), page=int(act.get("page") or 1),
                )
            elif kind == "read":
                targets = act.get("targets")
                if not isinstance(targets, list):
                    targets = [act]
                obs = self.read_batch([target for target in targets if isinstance(target, dict)])
                engine_truncated = any(row.get("truncated", False) for row in obs)
                partial_error = any(row.get("error") for row in obs)
            else:
                obs = {"error": f"Unknown action: {kind}"}
            error = isinstance(obs, dict) and bool(obs.get("error"))
        except (QuotaExhaustedError, InterruptedError):
            raise
        except Exception as err:
            obs = {"error": str(err)[:350]}
            error = True
        command = self.last_command or {"argv": [], "requested": act}
        return tool_observation(kind, command, self.last_stdout, dump_json(obs), cap,
                                error=error, partial_error=partial_error, engine_truncated=engine_truncated)

    def dream(self, batch_size: int = 6) -> dict:
        args = [
            "dream", "--project", self.project_id, "--force",
            "--batch-size", str(batch_size), "--json",
        ]
        reports = json.loads(self.run(args, timeout=1800))
        return reports[0] if isinstance(reports, list) and reports else {}


def hash_raw_sessions(proj_mem_dir: Path) -> dict[str, str]:
    sdir = proj_mem_dir / "sessions"
    if not sdir.exists():
        return {}
    return {
        p.relative_to(proj_mem_dir).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in sorted(sdir.rglob("*.md"))
    }


def session_number_map(project_memory: Path, conv_idx: int) -> dict[int, str]:
    state = load_json(project_memory / "state" / "active_sessions.json")
    mapping = {}
    for host_key, session in state["by_host_key"].items():
        match = re.fullmatch(rf"pi:loc-c{conv_idx:02d}-s(\d+)", host_key)
        if match:
            mapping[int(match[1])] = session["session_id"]
    return mapping


def evidence_ids(qa: dict) -> dict[int, set[str]]:
    evidence = collections.defaultdict(set)
    for value in qa.get("evidence") or []:
        for dia_id, session in re.findall(r"\b(D(\d+):\d+)\b", str(value)):
            evidence[int(session)].add(dia_id)
    return dict(evidence)


def gold_evidence(qa: dict, conv: dict) -> dict[int, set[str]]:
    """Translate official dialogue IDs to the U blocks actually ingested by the harness."""
    gold = {}
    for number, ids in evidence_ids(qa).items():
        ingested = [turn for turn in conv[f"session_{number}"]
                    if (turn.get("text") or "").strip() or (turn.get("blip_caption") or "").strip()]
        gold[number] = {f"U{index}" for index, turn in enumerate(ingested, 1)
                        if str(turn.get("dia_id")).strip() in ids}
    return gold


def extract_sessions(conv_obj: dict) -> list[tuple[int, str, str, list[dict]]]:
    conv = conv_obj["conversation"]
    keys = sorted(
        [
            k for k in conv
            if k.startswith("session_")
            and not k.endswith("_date_time")
            and not k.endswith("_observation")
            and not k.endswith("_summary")
            and isinstance(conv[k], list)
        ],
        key=lambda x: int(x.split("_")[1]),
    )
    out = []
    for k in keys:
        idx = int(k.split("_")[1])
        dt_raw = conv[f"{k}_date_time"]
        dt_iso = parse_locomo_datetime(dt_raw)
        out.append((idx, dt_raw, dt_iso, conv[k]))
    return out


def ensure_conv_ingested(conv_idx: int, conv_obj: dict, conv_dir: Path, bin_sha: str, configure_llm: bool, exe: Path) -> tuple[TbrainCLI, Path, dict]:
    marker = conv_dir / "ingested.json"
    proj_name = f"locomo-c{conv_idx:02d}"
    tb = TbrainCLI(conv_dir / "tbrain_home", conv_dir / "memory", conv_dir / "work" / proj_name, proj_name, exe)
    if marker.exists():
        info = json.loads(marker.read_text(encoding="utf-8"))
        if info.get("binary_sha256") != bin_sha:
            raise RuntimeError(f"Ingest cache binary mismatch in {conv_dir}: {info.get('binary_sha256')} != {bin_sha}")
        check_memory(conv_dir)
        return tb, tb.memory_root / proj_name, info

    if conv_dir.exists():
        raise RuntimeError(f"Incomplete snapshot already exists: {conv_dir}; use a new output directory")
    proj_mem = tb.init_project(configure_llm=configure_llm)

    sessions = extract_sessions(conv_obj)
    expected_turns = 0
    date_audit = []
    for sidx, dt_raw, dt_iso, turns in sessions:
        sid = f"loc-c{conv_idx:02d}-s{sidx:02d}"
        tb.hook("session_start", {"session_id": sid, "cwd": str(tb.work_dir), "timestamp": dt_iso})
        date_audit.append({"session_num": sidx, "raw": dt_raw, "iso": dt_iso, "turns": len(turns)})
        for turn in turns:
            speaker = (turn.get("speaker") or "Speaker").strip()
            text = (turn.get("text") or "").strip()
            caption = (turn.get("blip_caption") or "").strip()
            parts = []
            if text:
                parts.append(f"{speaker}: {text}")
            if caption:
                parts.append(f"[Photo caption: {caption}]")
            body = "\n".join(parts).strip()
            if not body:
                continue
            tb.hook("user_prompt", {"session_id": sid, "cwd": str(tb.work_dir), "prompt": body, "timestamp": dt_iso})
            expected_turns += 1

    # Hard verification: zero dropped sessions or turns
    listed = tb.list_sessions()
    actual_sessions = [s for s in listed.get("sessions", []) if s.get("user_blocks", 0) > 0]
    actual_turns = sum(s.get("user_blocks", 0) for s in actual_sessions)
    if len(actual_sessions) != len(sessions) or actual_turns != expected_turns:
        raise RuntimeError(
            f"Ingest verification failed for conv[{conv_idx}]: "
            f"sessions {len(actual_sessions)}/{len(sessions)}, turns {actual_turns}/{expected_turns}"
        )
    # Verify list_sessions does not leak full key_facts
    if any(s.get("key_facts") for s in actual_sessions):
        raise RuntimeError("INVARIANT VIOLATION: tbrain list returned non-empty key_facts!")

    info = {
        "conv_idx": conv_idx,
        "sample_id": conv_obj.get("sample_id"),
        "binary_sha256": bin_sha,
        "sessions": len(sessions),
        "turns": expected_turns,
        "raw_hashes": hash_raw_sessions(proj_mem),
        "dates": date_audit,
    }
    seal_memory(conv_dir)
    marker.write_text(json.dumps(info, ensure_ascii=False, indent=2), encoding="utf-8")
    return tb, proj_mem, info


def ensure_conv_dreamed(conv_idx: int, conv_dir: Path, seed_nodream_dir: Path, bin_sha: str, batch_size: int, exe: Path) -> tuple[Path, dict]:
    dp = conv_dir / "dream_report.json"
    if dp.exists():
        rep = json.loads(dp.read_text(encoding="utf-8"))
        if rep.get("binary_sha256") != bin_sha:
            raise RuntimeError(f"Dream cache binary mismatch in {conv_dir}: {rep.get('binary_sha256')} != {bin_sha}")
        check_memory(conv_dir)
        return conv_dir / "memory", rep

    if conv_dir.exists():
        raise RuntimeError(f"Incomplete snapshot already exists: {conv_dir}; use a new output directory")
    shutil.copytree(seed_nodream_dir / "memory", conv_dir / "memory")
    proj_name = f"locomo-c{conv_idx:02d}"
    tb = TbrainCLI(conv_dir / "tbrain_home", conv_dir / "memory", conv_dir / "work" / proj_name, proj_name, exe)
    proj_mem = tb.init_project(configure_llm=True)
    before = hash_raw_sessions(proj_mem)
    spend_before = fetch_key_spend()
    t0 = time.monotonic()
    rep = tb.dream(batch_size=batch_size)
    elapsed = round(time.monotonic() - t0, 2)
    spend_after = fetch_key_spend()
    after = hash_raw_sessions(proj_mem)
    if before != after:
        raise RuntimeError(f"INVARIANT VIOLATION: raw session hashes mutated during dreaming on conv[{conv_idx}]!")
    rep["raw_immutable_ok"] = True
    rep["dream_seconds"] = elapsed
    rep["binary_sha256"] = bin_sha
    rep["spend_before"] = spend_before
    rep["spend_after"] = spend_after
    seal_memory(conv_dir)
    dp.write_text(json.dumps(rep, ensure_ascii=False, indent=2), encoding="utf-8")
    return conv_dir / "memory", rep


# ---------------------------------------------------------------- Answering Engine

def answer_one_question(
    qrec: dict,
    qdir: Path,
    source_mem_root: Path,
    proj_name: str,
    run_fp: str,
    max_turns: int,
    mem_budget_tokens: int,
    effort: str,
    max_tokens: int,
    exe: Path,
    *,
    extra_env: dict | None = None,
    temperature: float = 0.0,
    rep: int = 1,
) -> dict | None:
    if QUOTA_EVENT.is_set() or ABORT_EVENT.is_set():
        return None
    res_path = qdir / "result.json"
    if res_path.exists():
        cached = json.loads(res_path.read_text(encoding="utf-8"))
        if cached.get("run_fingerprint") != run_fp:
            raise RuntimeError(
                f"Cache fingerprint mismatch at {res_path}: {cached.get('run_fingerprint')} != {run_fp}"
            )
        if cached.get("status") == "complete" and (cached.get("hypothesis") or "").strip():
            return cached

    qdir.mkdir(parents=True, exist_ok=True)
    # Isolated per-question read-only memory clone so `session_start` never pollutes shared snapshot
    q_mem = qdir / "memory"
    if q_mem.exists():
        if q_mem.resolve().parent != qdir.resolve():
            raise RuntimeError(f"Unexpected question memory path: {q_mem.resolve()}")
        shutil.rmtree(q_mem)
    shutil.copytree(source_mem_root, q_mem)
    tb = TbrainCLI(qdir / "tbrain_home", q_mem, qdir / "work" / proj_name, proj_name, exe)
    tb.env.update(extra_env or {})

    started = time.monotonic()
    res = {
        "question_id": qrec["question_id"],
        "conv_idx": qrec["conv_idx"],
        "sample_id": qrec["sample_id"],
        "category": qrec["category"],
        "question": qrec["question"],
        "answer": qrec.get("answer"),
        "adversarial_answer": qrec.get("adversarial_answer"),
        "run_fingerprint": run_fp,
        "rep": rep,
        "trace_version": TRACE_VERSION,
        "status": "complete",
        "hypothesis": "",
        "trace": [],
    }
    try:
        tb.init_project()
        # Turn 0: ONLY real tbrain hook session_start output + original question (ZERO gimmicks!)
        mem_chars_cap = int(mem_budget_tokens * 3.5)
        try:
            boot = tb.hook("session_start", {"session_id": "eval-qa", "cwd": str(tb.work_dir)})
            boot_error = bool(boot.get("error"))
            boot_text = boot.get("additionalContext", "")
        except (QuotaExhaustedError, InterruptedError):
            raise
        except Exception:
            boot_error, boot_text = True, ""
        boot_ctx, boot_tool = tool_observation(
            "session_start", tb.last_command, tb.last_stdout, boot_text, mem_chars_cap,
            error=boot_error,
        )
        res["startup_tool"] = boot_tool
        init_user = (
            f"{boot_ctx}\n\n"
            f"Question: {qrec['question']}\n\n"
            "Use JSON actions (`list`, `search`, `read`) to inspect the conversation history, then return your final JSON `answer`."
        )
        messages = [
            {"role": "system", "content": SYSTEM_PROMPT},
            {"role": "user", "content": init_user},
        ]
        mem_chars_used = len(boot_ctx)
        usage_total = collections.Counter()
        trace = res["trace"]
        trunc_events = int(boot_tool["truncated"])
        final_ans = ""
        final_state = "answered"

        for turn in range(max_turns):
            force = (turn == max_turns - 1) or (mem_chars_used >= mem_chars_cap)
            if force:
                messages.append({
                    "role": "user",
                    "content": "Final turn or memory budget reached. Tool calls are disabled now. Respond ONLY with {\"action\": \"answer\", \"answer\": \"...\"}.",
                })

            raw_text, usage, finish = llm_call(
                messages, qdir / "llm_cache", f"t{turn}", effort=effort, max_tokens=max_tokens,
                temperature=temperature, rep=rep
            )
            for k, v in usage.items():
                if isinstance(v, (int, float)):
                    usage_total[k] += v

            try:
                act = parse_json_obj(raw_text)
            except Exception:
                if force:
                    final_ans = raw_text.strip()
                    final_state = "forced_raw_text"
                    trace.append({"turn": turn + 1, "action": "raw_answer", "finish": finish})
                    break
                messages.append({"role": "assistant", "content": raw_text})
                messages.append({"role": "user", "content": "Invalid JSON. Output ONLY one valid JSON action object."})
                trace.append({"turn": turn + 1, "action": "invalid_json", "finish": finish})
                continue

            kind = str(act.get("action") or "").strip().lower()
            if not kind:
                if "answer" in act:
                    kind = "answer"
                elif "targets" in act or "target" in act:
                    kind = "read"
                elif "query" in act:
                    kind = "search"
                elif "with_preview" in act:
                    kind = "list"
                if kind:
                    act = {"action": kind, **act}

            messages.append({"role": "assistant", "content": json.dumps(act, ensure_ascii=False)})

            if kind == "answer":
                final_ans = str(act.get("answer", "")).strip()
                trace.append({"turn": turn + 1, "action": "answer", "finish": finish})
                break

            if force:
                final_ans = str(act.get("answer") or "").strip()
                final_state = "budget_or_turn_exhausted_no_answer" if not final_ans else "forced_answer"
                trace.append({"turn": turn + 1, "action": kind, "forced_stop": True, "finish": finish})
                break

            cap = min(TOOL_CHAR_CAP, max(0, mem_chars_cap - mem_chars_used))
            obs_str, tool = tb.tool("search" if kind == "grep" else kind, act, cap)
            trunc_events += int(tool["truncated"] or tool["engine_truncated"])
            mem_chars_used += len(obs_str)
            trace.append({"turn": turn + 1, "action": act, "tool": tool, "finish": finish})
            messages.append({
                "role": "user",
                "content": f"Tool result ({max_turns - 1 - turn} turns left, ~{max(0, int((mem_chars_cap - mem_chars_used)/3.5))} mem tokens left):\n{obs_str}",
            })
        else:
            final_state = "turns_exhausted"

        res.update({
            "hypothesis": final_ans,
            "final_state": final_state,
            "turns": len(trace),
            "mem_chars_used": mem_chars_used,
            "mem_tokens_est": round(mem_chars_used / 3.5, 1),
            "trunc_events": trunc_events,
            "usage": dict(usage_total),
            "seconds": round(time.monotonic() - started, 2),
            "boot_ctx_chars": len(boot_ctx),
            "trace": trace,
        })
    except QuotaExhaustedError as err:
        trip_quota(str(err))
        return None
    except InterruptedError:
        return None
    except Exception as err:
        res["status"] = "failed"
        res["error"] = f"{type(err).__name__}: {str(err)[:350]}"
        (qdir / "error.txt").write_text(traceback.format_exc(), encoding="utf-8")
    finally:
        # Clean up cloned memory dir per question to save disk space while preserving result & llm_cache
        try:
            if q_mem.exists() and q_mem.resolve().parent == qdir.resolve():
                shutil.rmtree(q_mem)
        except Exception:
            pass

    res_path.write_text(json.dumps(res, ensure_ascii=False, indent=1), encoding="utf-8")
    return res


def build_question_records(data: list[dict]) -> list[dict]:
    records = []
    cats = collections.Counter()
    c5_both = 0
    for cidx, conv in enumerate(data):
        sid = conv.get("sample_id") or f"conv-{cidx:02d}"
        for qidx, qa in enumerate(conv["qa"]):
            cat = int(qa["category"])
            cats[cat] += 1
            if cat == 5 and "answer" in qa and "adversarial_answer" in qa:
                c5_both += 1
            records.append({
                "question_id": f"{sid}_q{qidx:03d}",
                "conv_idx": cidx,
                "sample_id": sid,
                "category": cat,
                "question": str(qa["question"]),
                "answer": str(qa["answer"]) if "answer" in qa and qa["answer"] is not None else None,
                "adversarial_answer": str(qa["adversarial_answer"]) if "adversarial_answer" in qa and qa["adversarial_answer"] is not None else None,
            })
    assert len(records) == 1986, f"Expected 1986 QAs, got {len(records)}"
    assert dict(sorted(cats.items())) == {1: 282, 2: 321, 3: 96, 4: 841, 5: 446}, f"Unexpected category counts: {cats}"
    assert c5_both == 2, f"Expected 2 Cat-5 items with both answer & adversarial_answer, got {c5_both}"
    return records


def select_proportional_subset(records: list[dict], total_n: int, seed: int = SEED) -> list[dict]:
    """Largest-remainder proportional stratification matching exact natural category weights."""
    by_cat = collections.defaultdict(list)
    for r in records:
        by_cat[r["category"]].append(r)
    total = len(records)
    raw_quotas = {c: len(v) * total_n / total for c, v in by_cat.items()}
    quotas = {c: int(raw_quotas[c]) for c in by_cat}
    rem = total_n - sum(quotas.values())
    for c in sorted(by_cat, key=lambda k: (raw_quotas[k] - quotas[k], -k), reverse=True)[:rem]:
        quotas[c] += 1
    rng = random.Random(seed)
    chosen = []
    for c in sorted(by_cat):
        pool = sorted(by_cat[c], key=lambda x: x["question_id"])
        chosen.extend(rng.sample(pool, quotas[c]))
    chosen.sort(key=lambda x: x["question_id"])
    return chosen


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--mode", choices=["nodream", "dream"], required=True)
    ap.add_argument("--tag", required=True)
    ap.add_argument("--convs", default="all", help="'all' or comma-separated conv indices e.g. '2' for pilot conv-41")
    ap.add_argument("--subset-n", type=int, default=0, help="Proportional natural subset size (e.g. 100 for dream ablation)")
    ap.add_argument("--qids-file", default="", help="Optional frozen JSON list of question_ids")
    ap.add_argument("--max-q", type=int, default=0, help="Optional cap for smoke test (e.g. 2)")
    ap.add_argument("--workers", type=int, default=16)
    ap.add_argument("--rpm", type=int, default=1200)
    ap.add_argument("--max-turns", type=int, default=6)
    ap.add_argument("--mem-budget", type=int, default=16000)
    ap.add_argument("--model", default="openai/gpt-4o-mini")
    ap.add_argument("--provider-order", default="Azure", help="Comma-separated OpenRouter provider order, e.g. 'Azure' or ''")
    ap.add_argument("--allow-fallbacks", choices=["true", "false"], default="false")
    ap.add_argument("--max-cost-usd", type=float, default=0.35, help="Hard live cost stop threshold in USD (0 disables)")
    ap.add_argument("--effort", choices=["none", "low", "medium", "high"], default="none")
    ap.add_argument("--max-tokens", type=int, default=MAX_TOKENS)
    ap.add_argument("--batch-size", type=int, default=6)
    ap.add_argument("--seed-ingest-dir", default="", help="Shared ingested conversations dir (defaults to the run output snapshots/nodream)")
    add_paths(ap, tbrain=True, locomo=True, out=RESULTS)
    add_sampling(ap)
    args = ap.parse_args()
    check_sampling(ap, args)
    exe = require_file(ap, args.tbrain_exe, "--tbrain-exe", "TBRAIN_EXE")
    dataset = require_file(ap, args.locomo, "--locomo", "LOCOMO_JSON")
    if args.max_turns < 1 or args.mem_budget < 1:
        ap.error("--max-turns and --mem-budget must be positive")

    global MODEL, PROVIDER_ORDER, ALLOW_FALLBACKS, MAX_COST_USD
    MODEL = args.model
    PROVIDER_ORDER = [x.strip() for x in args.provider_order.split(",") if x.strip()]
    ALLOW_FALLBACKS = args.allow_fallbacks == "true"
    MAX_COST_USD = args.max_cost_usd

    LIMITER.rpm = max(10, args.rpm)

    # 1. Verify dataset SHA-256 and exact schema
    raw_data = dataset.read_bytes()
    data_sha = hashlib.sha256(raw_data).hexdigest()
    if data_sha != EXPECTED_DATA_SHA256:
        raise RuntimeError(f"locomo10.json SHA-256 mismatch: {data_sha} != {EXPECTED_DATA_SHA256}")
    data = json.loads(raw_data.decode("utf-8"))
    all_records = build_question_records(data)

    bin_sha = hashlib.sha256(exe.read_bytes()).hexdigest()[:16]
    fp_payload = {
        "binary_sha256": bin_sha,
        "dataset_sha256": data_sha[:16],
        "prompt_sha256": PROMPT_SHA256,
        "mode": args.mode,
        "model": MODEL,
        "provider_order": PROVIDER_ORDER,
        "allow_fallbacks": ALLOW_FALLBACKS,
        "effort": args.effort,
        "max_tokens": args.max_tokens,
        "max_turns": args.max_turns,
        "mem_budget": args.mem_budget,
        "trace_version": TRACE_VERSION,
        "temperature": args.temperature,
    }
    run_fp = hashlib.sha256(json.dumps(fp_payload, sort_keys=True).encode("utf-8")).hexdigest()[:20]

    run_dir = args.out.resolve() / args.tag
    run_dir.mkdir(parents=True, exist_ok=True)
    manifest_path = run_dir / "manifest.json"
    if manifest_path.exists():
        prev = json.loads(manifest_path.read_text(encoding="utf-8"))
        if prev.get("run_fingerprint") != run_fp:
            raise RuntimeError(f"Tag {args.tag} manifest fingerprint mismatch! Create a new tag instead of mixing versions.")
    else:
        manifest_path.write_text(
            json.dumps({**fp_payload, "run_fingerprint": run_fp, "created_at_utc": datetime.now(timezone.utc).isoformat()}, ensure_ascii=False, indent=2),
            encoding="utf-8",
        )

    # 2. Select questions cleanly
    if args.qids_file:
        wanted = set(json.loads(Path(args.qids_file).read_text(encoding="utf-8")))
        selected = [r for r in all_records if r["question_id"] in wanted]
    elif args.subset_n > 0:
        selected = select_proportional_subset(all_records, args.subset_n, seed=SEED)
    else:
        selected = list(all_records)

    if args.convs != "all":
        conv_set = {int(x.strip()) for x in args.convs.split(",") if x.strip()}
        selected = [r for r in selected if r["conv_idx"] in conv_set]

    if args.max_q > 0:
        selected = selected[:args.max_q]

    needed_convs = sorted({r["conv_idx"] for r in selected})
    cat_dist = dict(sorted(collections.Counter(r["category"] for r in selected).items()))
    spend_start = fetch_key_spend()
    print(
        f"START tag={args.tag} mode={args.mode} fp={run_fp} bin={bin_sha} "
        f"q={len(selected)} convs={needed_convs} cats={cat_dist} "
        f"budget={args.mem_budget} turns={args.max_turns} effort={args.effort} spend_start={spend_start}",
        flush=True,
    )

    # 3. Ingest (and optionally dream) needed conversations
    ingest_root = Path(args.seed_ingest_dir).resolve() if args.seed_ingest_dir else run_dir / "snapshots" / f"nodream_{bin_sha}"
    ingest_root.mkdir(parents=True, exist_ok=True)
    mem_roots: dict[int, Path] = {}
    dream_reports: dict[int, dict] = {}

    for cidx in needed_convs:
        cdir = ingest_root / f"conv_{cidx:02d}"
        _, _, info = ensure_conv_ingested(cidx, data[cidx], cdir, bin_sha, configure_llm=False, exe=exe)
        if args.mode == "nodream":
            mem_roots[cidx] = cdir / "memory"
        else:
            ddir = run_dir / "snapshots" / f"dream_{bin_sha}" / f"conv_{cidx:02d}"
            dmem, drep = ensure_conv_dreamed(cidx, ddir, cdir, bin_sha, batch_size=args.batch_size, exe=exe)
            mem_roots[cidx] = dmem
            dream_reports[cidx] = drep
            print(
                f"DREAMED conv[{cidx}] sessions={drep.get('sessions_processed')} "
                f"facts={drep.get('facts_indexed')} pruned={drep.get('pruned_blocks')} "
                f"tokens={drep.get('total_tokens')} immutable={drep.get('raw_immutable_ok')}",
                flush=True,
            )

    write_json(run_dir / "memory_snapshots.json", {
        str(cidx): str(root.parent) for cidx, root in mem_roots.items()
    })

    # 4. Run QA in parallel with live spend tracking
    qstore = run_dir / "questions"
    qstore.mkdir(parents=True, exist_ok=True)
    results = []
    total = len(selected) * args.reps
    t0 = time.monotonic()

    # Bounded rolling submission to avoid over-committing in-flight spend when budget cap hits
    with ThreadPoolExecutor(max_workers=args.workers) as pool:
        it = ((qrec, rep) for rep in range(1, args.reps + 1) for qrec in selected)
        pending = {}

        def _submit_next():
            if QUOTA_EVENT.is_set() or ABORT_EVENT.is_set():
                return False
            try:
                qrec, rep = next(it)
            except StopIteration:
                return False
            fut = pool.submit(
                answer_one_question,
                qrec,
                qstore / qrec["question_id"] / f"rep_{rep:03d}",
                mem_roots[qrec["conv_idx"]],
                f"locomo-c{qrec['conv_idx']:02d}",
                run_fp,
                args.max_turns,
                args.mem_budget,
                args.effort,
                args.max_tokens,
                exe,
                temperature=args.temperature,
                rep=rep,
            )
            pending[fut] = qrec
            return True

        for _ in range(args.workers):
            if not _submit_next():
                break

        while pending:
            done_futs = []
            for fut in as_completed(list(pending.keys())):
                done_futs.append(fut)
                break
            for fut in done_futs:
                pending.pop(fut, None)
                r = fut.result()
                if r is not None:
                    results.append(r)
                    if len(results) % 10 == 0 or len(results) == total:
                        fails = sum(1 for x in results if x["status"] != "complete")
                        empties = sum(1 for x in results if not (x.get("hypothesis") or "").strip())
                        pin = sum((x.get("usage") or {}).get("prompt_tokens", 0) for x in results)
                        pout = sum((x.get("usage") or {}).get("completion_tokens", 0) for x in results)
                        print(
                            f"PROGRESS {len(results)}/{total} fails={fails} empty={empties} "
                            f"cost=${COST_USD:.4f} avg_in={pin/len(results):,.0f} avg_out={pout/len(results):,.0f} "
                            f"elapsed={time.monotonic()-t0:.1f}s",
                            flush=True,
                        )
                if QUOTA_EVENT.is_set():
                    for pf in list(pending.keys()):
                        pf.cancel()
                    print(f"STOP_QUOTA_EXHAUSTED detail={QUOTA_DETAIL}", flush=True)
                    pending.clear()
                    break
                _submit_next()

    spend_end = fetch_key_spend()
    results.sort(key=lambda x: (x["question_id"], x["rep"]))

    # Export hypotheses JSONL (for offline Codex blind judge & deterministic F1)
    suffix = f"c{args.convs.replace(',', '_')}" if args.convs != "all" else f"n{len(selected)}"
    hyp_path = run_dir / f"hypotheses_{suffix}.jsonl"
    hyp_lines = [
        json.dumps({
            "question_id": r["question_id"],
            "rep": r["rep"],
            "conv_idx": r["conv_idx"],
            "sample_id": r["sample_id"],
            "category": r["category"],
            "question": r["question"],
            "answer": r.get("answer"),
            "adversarial_answer": r.get("adversarial_answer"),
            "hypothesis": r.get("hypothesis", ""),
            "status": r.get("status"),
            "final_state": r.get("final_state"),
            "turns": r.get("turns", 0),
            "mem_tokens_est": r.get("mem_tokens_est", 0),
            "trunc_events": r.get("trunc_events", 0),
            "usage": r.get("usage", {}),
            "run_fingerprint": r.get("run_fingerprint"),
        }, ensure_ascii=False)
        for r in results
    ]
    hyp_path.write_text("\n".join(hyp_lines) + ("\n" if hyp_lines else ""), encoding="utf-8")

    reader_usage = collections.Counter()
    dream_usage = collections.Counter()
    for r in results:
        for k, v in (r.get("usage") or {}).items():
            if isinstance(v, (int, float)):
                reader_usage[k] += v
    for dr in dream_reports.values():
        for k in ("prompt_tokens", "completion_tokens", "total_tokens", "facts_indexed", "pruned_blocks", "rules_rejected"):
            dream_usage[k] += dr.get(k, 0)

    n_done = len(results)
    summary = {
        **fp_payload,
        "run_fingerprint": run_fp,
        "tag": args.tag,
        "convs": args.convs,
        "target": total,
        "reps": args.reps,
        "by_category": group_summary(
            results, lambda r: f"cat{r['category']}", lambda r: r["question_id"],
            {"turns": lambda r: r.get("turns"), "mem_tokens_est": lambda r: r.get("mem_tokens_est"),
             "trunc_events": lambda r: r.get("trunc_events"),
             "answered": lambda r: bool(r.get("hypothesis", "").strip())},
            {"answer": lambda r: " ".join(r["hypothesis"].casefold().split())},
        ),
        "completed": n_done,
        "failed": sum(1 for r in results if r["status"] != "complete"),
        "empty_answers": sum(1 for r in results if not (r.get("hypothesis") or "").strip()),
        "avg_turns": round(sum(r.get("turns", 0) for r in results) / n_done, 2) if n_done else 0.0,
        "avg_mem_tokens_est": round(sum(r.get("mem_tokens_est", 0) for r in results) / n_done, 1) if n_done else 0.0,
        "trunc_events_total": sum(r.get("trunc_events", 0) for r in results),
        "reader_usage": dict(reader_usage),
        "dream_usage": dict(dream_usage),
        "spend_start": spend_start,
        "spend_end": spend_end,
        "spend_delta": round(spend_end - spend_start, 4) if (spend_start is not None and spend_end is not None) else None,
        "cat_counts": cat_dist,
        "live_cost_usd": round(COST_USD, 6),
        "max_cost_usd": MAX_COST_USD,
        "provider_hits": dict(PROVIDER_HITS),
        "rate_limit_hits": LIMITER.hits,
        "quota_stopped": QUOTA_EVENT.is_set(),
        "elapsed_sec": round(time.monotonic() - t0, 1),
        "updated_at_utc": datetime.now(timezone.utc).isoformat(),
    }
    summary_path = run_dir / f"summary_{suffix}.json"
    summary_path.write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")
    print("RUN_DONE", json.dumps(summary, ensure_ascii=False), flush=True)
    return 3 if QUOTA_EVENT.is_set() else 0


if __name__ == "__main__":
    raise SystemExit(main())
