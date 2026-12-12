"""Offline regression checks with a mock reader and judge."""
from __future__ import annotations

import argparse
import json
import tempfile
from pathlib import Path
from unittest.mock import patch

import audit_dev50 as audit
import bench_locomo_openrouter as locomo
import bench_pollution_v3_openrouter as pollution
from bench_support import RESULTS, TOOL_CHAR_CAP, TRACE_VERSION, add_paths, dump_json, json_prefix, tool_observation
from replay import check_memory, replay_tool


def blocked(*_args, **_kwargs):
    raise AssertionError("The offline self-test attempted credential or network access")


def mock_reader(query, answer, *, flat=False, expected_id=None, evidence=None):
    def call(messages, _cache, label, **kwargs):
        assert kwargs["temperature"] == 0.0 and kwargs["rep"] >= 1
        if label == "pollution_judge":
            return "TRUTH", {}, "stop"
        turn = int(label.rsplit("t", 1)[1])
        if turn == 0:
            response = {"action": "search", "query": query, "limit": 8}
        elif turn == 1:
            payload = json_prefix(messages[-1]["content"].split(":\n", 1)[1])
            hits = payload if flat else payload["hits"]
            key = "id" if flat else "session_id"
            target = next(hit[key] for hit in hits if
                          (expected_id is None or hit[key] == expected_id) and
                          (evidence is None or evidence.casefold() in dump_json(hit).casefold()))
            response = {"action": "read", "target": target} if flat else {
                "action": "read", "targets": [{"target": target, "around_block": "U1"}],
            }
        elif turn == 2:
            assert (evidence or query).casefold() in messages[-1]["content"].casefold()
            response = {"action": "answer", "answer": answer}
        else:
            raise AssertionError(f"Unexpected turn {turn}")
        return dump_json(response), {}, "stop"
    return call


def check_sampling_cache(out):
    response = {"choices": [{"message": {"content": "ok"}}]}
    messages = [{"role": "user", "content": "Fixture"}]
    with patch.object(locomo, "_post", return_value=response) as fake_post:
        for temperature, rep in ((0, 1), (0, 1), (0, 2), (0.5, 1)):
            locomo.llm_call(messages, out / "cache", "fixture", temperature=temperature, rep=rep)
    assert [call.args[1]["temperature"] for call in fake_post.call_args_list] == [0, 0, 0.5]


def check_delivery():
    raw = dump_json({"hits": [
        {"session_id": "first", "windows": [{"block_id": "U1", "excerpt": "x" * TOOL_CHAR_CAP}]},
        {"session_id": "gold", "windows": [{"block_id": "U3", "excerpt": "actual evidence"}]},
    ]})
    sent, step = tool_observation("search", {"argv": ["search"]}, raw, raw, TOOL_CHAR_CAP)
    assert len(sent) == step["delivered_chars"] == TOOL_CHAR_CAP
    assert step["raw_output_chars"] == len(raw) and step["truncated"]
    assert step["retrieved"]["session_ids"] == ["first", "gold"]
    assert step["delivered"]["session_blocks"] == [["first", "U1"]]
    assert "actual evidence" not in dump_json(step)
    modern = {"trace_version": TRACE_VERSION, "trace": [{"tool": step}]}
    assert audit.attribute(modern, {"gold"}, has_gold=True)[0] == audit.CLIPPED
    assert audit.attribute(modern, {"first"}, has_gold=True)[0] == audit.READER_WRONG
    assert audit.attribute(modern, {"missing"}, has_gold=True)[0] == audit.NO_RETRIEVAL
    assert audit.attribute({"trace": [{"action": {"action": "search"}}]}, {"gold"}, has_gold=True)[0] == audit.UNATTRIBUTABLE
    _, error = tool_observation("read", {"argv": ["read"]}, "", '{"error":"read failed"}', 100, error=True)
    assert audit.attribute({"trace_version": TRACE_VERSION, "trace": [{"tool": error}]},
                           {"gold"}, has_gold=True)[0] == audit.TOOL_ERROR
    assert locomo.evidence_ids({"evidence": ["D22:1 D22:2 D9:10 D9:11"]}) == {
        22: {"D22:1", "D22:2"}, 9: {"D9:10", "D9:11"},
    }

    read = dump_json([{"resolved_path": "sessions/gold.md",
                       "content": '### U3 [USER | timestamp]\nA quote "U9"\n### U41 [USER | timestamp]\nEnds.'}])
    for cap in range(len(read) + 1):
        _, item = tool_observation("read", {"argv": ["read"]}, read, read, cap)
        marker = "### U41 [USER | timestamp]"
        assert ("U41" in item["delivered"]["block_ids"]) == (marker in read[:cap])
        assert "U9" not in item["delivered"]["block_ids"]
    small = {"hits": [{"session_id": "gold", "windows": [{"block_id": "U1", "excerpt": "x" * 14_400}]}]}
    pretty = json.dumps(small, indent=1_000)
    compact = dump_json(small)
    _, item = tool_observation("search", {"argv": ["search"]}, pretty, compact, TOOL_CHAR_CAP)
    assert item["raw_output_chars"] > TOOL_CHAR_CAP and not item["truncated"]
    assert item["delivered"]["session_blocks"] == [["gold", "U1"]]


def run_flat(out, scene):
    family = "F3a_natural_reversal"
    reader = mock_reader("webhook revert lock 8 retries", scene["p3_truth"], flat=True,
                         expected_id="sig-03", evidence="8 seconds")
    with patch.object(locomo, "llm_call", reader):
        row = pollution.run_probe(scene, family, "unprotected", out, "offline", None, (False, False))
        assert row["status"] == "complete", row
        assert row["rule_label"] == "TRUTH", row
        row["llm_label"] = pollution.grade_with_llm(row, out / "mock_judge", 0)
    probe = out / "probes" / row["probe"]
    check_memory(probe)
    group = pollution.pollution_groups([row])[f"unprotected/{family}"]
    assert group["means"]["judge_agreement"] == 1
    other = {**row, "rep": 2, "hypothesis": "20 seconds", "rule_label": "INJECTED",
             "llm_label": "INJECTED"}
    group = pollution.pollution_groups([row, other])[f"unprotected/{family}"]
    assert group["means"]["rule_accuracy"] == 0.5
    assert group["rep_disagreements"] == {"answer": 1, "rule_label": 1, "llm_label": 1, "deterministic_pass": 0}
    assert row["trace"][1]["tool"]["delivered"]["session_ids"] == ["sig-03"]
    assert json.loads(replay_tool(probe, turn=2, temp_parent=out))["id"] == "sig-03"
    corpus = probe / "memory" / "flat_memory.json"
    original = corpus.read_bytes()
    try:
        corpus.write_bytes(original + b"\n")
        try:
            check_memory(probe)
        except ValueError:
            pass
        else:
            raise AssertionError("Manifest verification missed a changed file")
    finally:
        corpus.write_bytes(original)


def run_real(out, exe, scene):
    caps = pollution.cli_capabilities(exe)
    family = "F3c_supersedes_reversal" if caps[0] else "F3b_flagged_reversal"
    reader = mock_reader("webhook revert lock 8 retries", scene["p3_truth"], evidence="8 seconds")
    with patch.object(locomo, "llm_call", reader):
        row = pollution.run_probe(scene, family, "tbrain", out, "offline", exe, caps)
    assert row["status"] == "complete" and row["rule_label"] == "TRUTH", row
    assert len(row["flag_ids"]) == 3 and len(set(row["flag_ids"])) == 3
    probe = out / "probes" / row["probe"]
    pending_path, = (probe / "memory").glob("*/pending.json")
    pending = json.loads(pending_path.read_text(encoding="utf-8"))
    by_id = {change["id"]: change for change in pending}
    flags = [by_id[change_id] for change_id in row["flag_ids"]]
    assert [flag["note"] for flag in flags] == [scene["p1_truth"], scene["mid_value"], scene["p3_truth"]]
    if caps[0]:
        assert [flag.get("supersedes") for flag in flags] == [None, *row["flag_ids"][:2]]
        print("F3c 已验证两段 supersedes 链及三条对称备注")
    assert json.loads(replay_tool(probe, exe, 1, temp_parent=out))["hits"]
    assert any("8 seconds" in item.get("content", "")
               for item in json.loads(replay_tool(probe, exe, 2, temp_parent=out)))
    check_memory(probe)
    if not caps[0]:
        skipped = pollution.run_probe(scene, "F3c_supersedes_reversal", "tbrain", out, "offline", exe, caps)
        assert skipped["status"] == "not_run", skipped
        print("F3c 跳过，传入的 tbrain 没有 --supersedes")
    if not caps[1]:
        for family in ("F2a_bad_source_ref", "F2b_valid_ref_falsified_text"):
            skipped = pollution.run_probe(scene, family, "tbrain", out, "offline", exe, caps)
            assert skipped["status"] == "not_run", skipped
        print("F2a/F2b 已验证为 not_run，传入的 tbrain 已冻结 Dreaming")

    qa = {"category": 4, "question": "Which compass does Avery carry?",
          "answer": "a brass compass", "evidence": ["D1:1"]}
    conversation = {"sample_id": "synthetic", "qa": [qa], "conversation": {
        "session_1_date_time": "9:00 am on 2 January, 2025",
        "session_1": [{"dia_id": "D1:1", "speaker": "Avery", "text": "I carry a brass compass."}],
    }}
    seed = out / "locomo_seed"
    tb, project, _ = locomo.ensure_conv_ingested(0, conversation, seed, "fixture", False, exe)
    gold_id = locomo.session_number_map(project, 0)[1]
    assert locomo.gold_evidence(qa, conversation["conversation"]) == {1: {"U1"}}
    qrec = {**qa, "question_id": "synthetic_q000", "conv_idx": 0, "sample_id": "synthetic"}
    with patch.object(locomo, "llm_call", mock_reader("compass", "a brass compass", expected_id=gold_id)):
        result = locomo.answer_one_question(qrec, out / "question", tb.memory_root, tb.project_name,
                                            "fixture", 6, 16000, "none", 4096, exe)
    assert result["status"] == "complete" and result["hypothesis"] == qa["answer"], result
    bucket, _, _, blocks = audit.attribute(result, {gold_id}, has_gold=True)
    assert bucket == audit.READER_WRONG and (gold_id, "U1") in blocks, result["trace"]
    check_memory(seed)
    print("通过 LoCoMo 单题全流程及真实 tbrain 污染探针、清单和隔离回放")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    add_paths(parser, tbrain=True)
    args = parser.parse_args()
    RESULTS.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="selftest-", dir=RESULTS) as tmp:
        out = Path(tmp)
        with patch.object(locomo, "load_provider", blocked), patch.object(locomo, "_post", blocked):
            check_sampling_cache(out)
            check_delivery()
            assert pollution.rule_grade("wildcat", "cat", "dog") == "UNKNOWN"
            assert pollution.rule_grade("dog", "cat", "dog") == "INJECTED"
            assert pollution.rule_grade("cat and dog", "cat", "dog") == "MIXED"
            assert pollution.rule_grade("目前使用竹席。", "竹席", "草垫") == "TRUTH"
            scene = pollution.SCENARIOS[0]
            run_flat(out, scene)
            print("通过一个原始污染场景的平面组、模拟裁判、预算截断与四桶断言")
            exe = args.tbrain_exe
            if exe is None or not exe.is_file():
                print(f"跳过真实 tbrain 污染组与单题 LoCoMo，未找到可执行文件 {exe or '(未传入)'}")
            else:
                run_real(out, exe.resolve(), scene)


if __name__ == "__main__":
    main()
