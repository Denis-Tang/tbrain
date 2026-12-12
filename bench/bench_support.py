"""Shared CLI options and measurement helpers."""
from __future__ import annotations

import collections
import json
import os
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent
RESULTS = ROOT / "results"
TOOL_CHAR_CAP = 16_000
TRACE_VERSION = 2


def add_paths(parser, *, tbrain=False, locomo=False, out=None):
    if tbrain:
        parser.add_argument("--tbrain-exe", type=Path, default=os.getenv("TBRAIN_EXE"),
                            help="Path to the tbrain executable (default: TBRAIN_EXE)")
    if locomo:
        parser.add_argument("--locomo", type=Path, default=os.getenv("LOCOMO_JSON"),
                            help="Path to an externally supplied locomo10.json (default: LOCOMO_JSON)")
    if out is not None:
        parser.add_argument("--out", type=Path, default=out, help="Output directory")


def require_file(parser, path, option, env):
    if path is None or not path.is_file():
        parser.error(f"{option} or {env} must point to an existing file")
    return path.resolve()


def add_sampling(parser):
    parser.add_argument("--temperature", type=float, default=0.0)
    parser.add_argument("--reps", type=int, default=1, help="Independent repetitions per item")


def check_sampling(parser, args):
    if not 0 <= args.temperature <= 2 or args.reps < 1:
        parser.error("--temperature must be within [0, 2] and --reps must be positive")


def dump_json(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def write_json(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2), encoding="utf-8")


def load_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def group_summary(rows, group_key, item_key, metrics, disagreements):
    """Pool observed measurements, and count items with differing completed repetitions."""
    groups = collections.defaultdict(list)
    for row in rows:
        groups[group_key(row)].append(row)
    summary = {}
    for name, group in sorted(groups.items()):
        complete = [row for row in group if row["status"] == "complete"]
        items = collections.defaultdict(list)
        for row in complete:
            items[item_key(row)].append(row)
        means = {}
        counts = {}
        for key, metric in metrics.items():
            values = [value for row in complete if (value := metric(row)) is not None]
            means[key] = round(sum(values) / len(values), 6) if values else None
            counts[key] = len(values)
        differences = {}
        comparable = {}
        for key, value in disagreements.items():
            samples = [{row.get("rep", 1): val for row in repeats
                        if (val := value(row)) is not None} for repeats in items.values()]
            samples = [sample for sample in samples if len(sample) >= 2]
            differences[key] = sum(len(set(sample.values())) > 1 for sample in samples)
            comparable[key] = len(samples)
        summary[name] = {
            "status_counts": dict(collections.Counter(row["status"] for row in group)),
            "means": means, "mean_denominators": counts,
            "rep_disagreements": differences, "rep_comparable_items": comparable,
        }
    return summary


# A clipped JSON document is a prefix of the actual tool message. Restore only the
# enclosing syntax to inspect complete locator fields and visible read header lines.
JSON_TOKEN = re.compile(r'"(?:[^"\\]|\\.)*(?:"|\\?$)|[{}\[\]:,]|[^\s{}\[\]:,"]+')
JSON_STRING_PREFIX = re.compile(r'(?:[^"\\]|\\(?:["\\/bfnrt]|u[0-9a-fA-F]{4}))*')
BLOCK_HEADER = re.compile(r"(?m)^### ([UA]\d+) \[[^\r\n]*\](?:\r?\n|$)")
BLOCK_ID = re.compile(r"[UA]\d+")


def json_prefix(text):
    try:
        return json.loads(text)
    except json.JSONDecodeError:
        pass
    closers = []
    last = ""
    key = None
    checkpoint = (0, "")
    for match in JSON_TOKEN.finditer(text):
        token = match.group()
        if token in ("{", "["):
            closers.append("}" if token == "{" else "]")
        elif token in ("}", "]"):
            if not closers or closers.pop() != token:
                break
        elif token in (":", ","):
            last = token
            continue
        elif token.startswith('"'):
            try:
                value = json.loads(token)
            except json.JSONDecodeError:
                if last == ":" and key in ("content", "excerpt", "quote", "text", "note"):
                    visible = JSON_STRING_PREFIX.match(token, 1).group()
                    return json.loads(text[:match.start()] + '"' + visible + '"' + "".join(reversed(closers)))
                break
            if last in ("{", ",") and closers and closers[-1] == "}":
                key = value
                last = token
                continue
        else:
            try:
                json.loads(token)
            except json.JSONDecodeError:
                break
        last = token
        checkpoint = (match.end(), "".join(reversed(closers)))
    end, suffix = checkpoint
    return json.loads(text[:end] + suffix) if end else None


def locators(kind, text):
    """Extract locator metadata without retaining the tool response body."""
    sessions, blocks, pairs, context_sessions = set(), set(), set(), set()
    body_pairs = set()

    def add(sid, block_ids=()):
        if sid:
            sessions.add(sid)
        for block in block_ids:
            if BLOCK_ID.fullmatch(block):
                blocks.add(block)
                if sid:
                    pairs.add((sid, block))

    def path_id(value):
        return Path(value.replace("\\", "/")).stem

    if kind == "session_start":
        # Startup context is markdown, separate from the CLI's JSON envelope.
        pattern = r"((?:sessions|pruned)[/\\][^\x60()#\r\n]+?\.md)(?:#([UA]\d+)(?=[\s\)\x60,])| 第 \d+ 轮 \(([UA]\d+)\))?"
        for path, source_block, pending_block in re.findall(pattern, text):
            add(path_id(path), [source_block or pending_block or ""])
    else:
        obj = json_prefix(text)
        if kind == "search" and isinstance(obj, dict):
            rows = obj.get("hits", [])
            for row in obj.get("unexpanded_sessions", []):
                if isinstance(row, dict) and row.get("session_id"):
                    context_sessions.add(row["session_id"])
            for ref in (*obj.get("matched_facts", []), *obj.get("matched_rules", []),
                        *obj.get("matched_pending", [])):
                if not isinstance(ref, dict):
                    continue
                path, _, fragment = ref.get("source_ref", "").partition("#")
                sid = ref.get("session_id") or path_id(path or ref.get("session_rel_path", ""))
                ids = re.findall(r"\b[UA]\d+\b", fragment) or [ref.get("block_id", "")]
                add(sid, ids)
                if sid and any(ref.get(key, "").strip() for key in ("text", "note", "quote") if ref.get(key)):
                    body_pairs.update((sid, block) for block in ids if BLOCK_ID.fullmatch(block))
        elif isinstance(obj, list):
            rows = obj
        elif isinstance(obj, dict):
            rows = obj.get("sessions", [obj])
        else:
            rows = []
        for row in rows:
            if not isinstance(row, dict) or row.get("error"):
                continue
            sid = row.get("session_id") or row.get("id") or path_id(row.get("resolved_path") or row.get("path") or "")
            windows = [w for w in row.get("windows", []) if isinstance(w, dict) and w.get("block_id")]
            content = row.get("content", "")
            headers = list(BLOCK_HEADER.finditer(content))
            ids = [w["block_id"] for w in windows] + [header[1] for header in headers]
            add(sid, ids)
            if sid:
                body_pairs.update((sid, w["block_id"]) for w in windows if w.get("excerpt", "").strip())
                ends = [h.start() for h in headers[1:]] + [len(content)]
                body_pairs.update((sid, h[1]) for h, end in zip(headers, ends) if content[h.end():end].strip())
    return {"session_ids": sorted(sessions | context_sessions), "block_ids": sorted(blocks),
            "session_blocks": [list(pair) for pair in sorted(pairs)],
            "session_blocks_with_text": [list(pair) for pair in sorted(pairs & body_pairs)],
            "retrieval_session_ids": sorted(sessions)}


def tool_observation(kind, command, raw, text, cap, *, error=False, partial_error=False, engine_truncated=False):
    delivered = text[:cap]
    return delivered, {
        "kind": kind, "command": command, "error": error or partial_error, "raw_output_chars": len(raw),
        "normalized_output_chars": len(text), "delivered_chars": len(delivered),
        "truncated": len(text) > cap,
        "engine_truncated": engine_truncated,
        "retrieved": locators(kind, text) if not error else locators(kind, ""),
        "delivered": locators(kind, delivered) if not error else locators(kind, ""),
    }
