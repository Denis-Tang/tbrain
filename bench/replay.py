"""Verify saved memory and replay diagnostic commands on an isolated copy."""
from __future__ import annotations

import argparse
import hashlib
import shutil
import tempfile
from contextlib import contextmanager
from pathlib import Path

from bench_support import add_paths, dump_json, load_json, write_json

MANIFEST = "memory_manifest.json"


def memory_hashes(probe):
    memory = probe / "memory"
    if not memory.is_dir():
        raise FileNotFoundError(memory)
    hashes = {}
    for path in sorted(memory.rglob("*")):
        if path.is_file():
            with path.open("rb") as stream:
                hashes[path.relative_to(memory).as_posix()] = hashlib.file_digest(stream, "sha256").hexdigest()
    return hashes


def seal_memory(probe):
    manifest = probe / MANIFEST
    if manifest.exists():
        check_memory(probe)
        return
    write_json(manifest, {"sha256": memory_hashes(probe)})


def check_memory(probe):
    expected = load_json(probe / MANIFEST)["sha256"]
    try:
        actual = memory_hashes(probe)
    except FileNotFoundError as err:
        raise ValueError(f"证据目录被修改或已移除 {probe / 'memory'}") from err
    changed = sorted(name for name in expected.keys() | actual.keys()
                     if expected.get(name) != actual.get(name))
    if changed:
        raise ValueError(f"证据目录被修改 {probe / 'memory'}: {', '.join(changed)}")


@contextmanager
def probe_copy(probe, temp_parent=None):
    check_memory(probe)
    try:
        with tempfile.TemporaryDirectory(prefix="tbrain-replay-", dir=temp_parent) as tmp:
            copied = Path(tmp) / "probe"
            copied.mkdir()
            shutil.copytree(probe / "memory", copied / "memory")
            for name in (MANIFEST, "result.json", "qa/result.json"):
                if (probe / name).is_file():
                    (copied / name).parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(probe / name, copied / name)
            check_memory(copied)
            yield copied
    finally:
        check_memory(probe)


def recorded_tool(copied, turn):
    path = copied / "qa" / "result.json"
    if not path.is_file():
        path = copied / "result.json"
    if path.is_file():
        for step in load_json(path).get("trace", []):
            if step.get("turn") == turn and step.get("tool"):
                return step["tool"]["command"]
    raise ValueError(f"第 {turn} 轮没有已记录的工具命令")


def replay_tool(probe, exe=None, turn=None, *, temp_parent=None):
    with probe_copy(probe, temp_parent) as copied:
        flat_corpus = copied / "memory" / "flat_memory.json"
        if flat_corpus.is_file():
            from bench_pollution_v3_openrouter import UnprotectedFlatMemory

            mem = UnprotectedFlatMemory()
            mem.docs = load_json(flat_corpus)
            command = recorded_tool(copied, turn) if turn is not None else {"argv": ["list"]}
            return dump_json(mem.tool(command["argv"][0], command.get("requested", {})))

        from bench_locomo_openrouter import TbrainCLI

        if exe is None or not exe.is_file():
            raise ValueError("--tbrain-exe 或 TBRAIN_EXE 必须指向现有的 tbrain 可执行文件")
        projects = [p.name for p in (copied / "memory").iterdir() if (p / "INDEX.md").is_file()]
        if len(projects) != 1:
            raise ValueError(f"需要恰好一个项目目录，找到 {projects}")
        project = projects[0]
        tb = TbrainCLI(copied / "replay_home", copied / "memory", copied / "replay_work", project, exe.resolve())
        tb.init_project()
        if turn is None:
            return tb.run(["list", "--project", tb.project_id, "--json"])
        command = recorded_tool(copied, turn)
        args = command.get("argv") or []
        if not args or args[0] not in ("list", "search", "read") or "--project" not in args:
            raise ValueError(f"第 {turn} 轮没有可回放的 list/search/read 命令")
        args[args.index("--project") + 1] = tb.project_id
        requests = command.get("stdin_json")
        for request in requests or []:
            target = Path(request["target"])
            if target.is_absolute():
                roots = (probe / "memory" / project, probe / "qa" / "memory" / project)
                matched_root = next((root for root in roots if target.is_relative_to(root)), None)
                if matched_root is None:
                    raise ValueError(f"第 {turn} 轮读取目标不在原项目内 {target}")
                request["target"] = target.relative_to(matched_root).as_posix()
        return tb.run(args, stdin_obj=requests)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--probe", type=Path, required=True, help="Saved probe or LoCoMo snapshot directory")
    parser.add_argument("--turn", type=int, help="Replay this recorded list/search/read turn (default: list)")
    parser.add_argument("--verify-only", action="store_true", help="Check the original manifest without running tbrain")
    add_paths(parser, tbrain=True)
    args = parser.parse_args()
    try:
        if args.verify_only:
            check_memory(args.probe)
            print("证据清单校验通过")
        else:
            print(replay_tool(args.probe.resolve(), args.tbrain_exe, args.turn))
    except (OSError, RuntimeError, ValueError) as err:
        parser.exit(1, f"警告 {err}\n")


if __name__ == "__main__":
    main()
