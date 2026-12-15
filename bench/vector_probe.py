"""Would a small local embedding model help as a fallback behind keyword search? No paid calls.

Replays the searches real readers made in earlier runs (as bench_replay_queries.py does). For each
search it ranks sessions four ways and reports where the evidence session lands:

  kw      Tbrain's keyword search as shipped (session order of `hits` + `partial_hits`)
  vec     embedding similarity only (a session scores its best message)
  hybrid  reciprocal-rank fusion of kw and vec, always
  fb_*    hybrid only when a trigger fires, else kw:
            few  = fewer than 3 sessions matched any keyword
            oov  = some content word of the query occurs nowhere in this memory
            any  = few or oov

Run with the venv that has fastembed:  D:/TbrainBench/vec-venv/Scripts/python.exe bench/vector_probe.py
Embeddings are cached under --cache, keyed by model and text.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from collections import defaultdict
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).parent))
import bench_replay_queries as rq  # noqa: E402

STOP = set("""a an the of to in on at for and or but is are was were be been do does did i me my you your he she
his her it its we our they their what when where who whom which why how with from by about as that this
these those there any some have has had not no yes can could would should will just so than then too very
into over after before up down out""".split())
CJK = re.compile(r"[\u3400-\u9fff]+")
WORD = re.compile(r"[a-z0-9]+")


def tbrain_rank(exe: str, snap: Path, project: str, argv: list[str], now: str | None) -> tuple[list[str], int]:
    args = list(argv)
    if "--limit" in args:
        args[args.index("--limit") + 1] = "50"
    env = dict(os.environ, TBRAIN_HOME=str(snap / "tbrain_home"), TBRAIN_ROLE="commander",
               TBRAIN_DISABLE_PUSH_RECALL="1", TBRAIN_TZ="UTC")
    if now:
        env["TBRAIN_NOW"] = now
    args[args.index("--project") + 1] = project
    out = subprocess.run([exe, *args], capture_output=True, env=env, cwd=snap / "work" / project, check=True)
    res = json.loads(out.stdout.decode("utf-8"))
    ranked = []
    for h in res.get("hits", []) + res.get("partial_hits", []) + res.get("unexpanded_sessions", []):
        if h["session_id"] not in ranked:
            ranked.append(h["session_id"])
    return ranked, res.get("total_matching_sessions", 0)


def corpus_locomo(conv: dict, ci: int) -> dict[str, list[str]]:
    c = conv["conversation"]
    out = {}
    for key, turns in c.items():
        m = re.fullmatch(r"session_(\d+)", key)
        if m and isinstance(turns, list):
            out[f"loc-c{ci:02d}-s{int(m[1]):02d}"] = [f"{t['speaker']}: {t['text']}" for t in turns if t.get("text")]
    return out


def corpus_lme(item: dict) -> dict[str, list[str]]:
    return {sid: [t["content"] for t in sess if t.get("content", "").strip()]
            for sid, sess in zip(item["haystack_session_ids"], item["haystack_sessions"])}


def oov(query: str, vocab: set[str], text_blob: str) -> bool:
    """A content word that occurs nowhere in this memory (5-letter prefix match stands in for stemming)."""
    q = query.lower()
    for w in WORD.findall(q):
        if w in STOP or len(w) < 3 or w.isdigit():
            continue
        if w[:5] not in vocab:
            return True
    return any(chunk not in text_blob for chunk in CJK.findall(query))


def rrf(*rankings: list[str], k: int = 60) -> list[str]:
    score = defaultdict(float)
    for ranking in rankings:
        for i, s in enumerate(ranking):
            score[s] += 1.0 / (k + i + 1)
    return sorted(score, key=lambda s: -score[s])


class Embedder:
    def __init__(self, model: str, cache: Path):
        from fastembed import TextEmbedding
        t = time.perf_counter()
        self.model = TextEmbedding(model_name=model, cache_dir=str(cache / "models"))
        self.load_s = time.perf_counter() - t
        self.path = cache / (re.sub(r"\W+", "_", model) + ".npz")
        self.vecs: dict[str, np.ndarray] = {}
        if self.path.exists():
            data = np.load(self.path)
            self.vecs = {k: data[k] for k in data.files}
        self.embedded, self.embed_s = 0, 0.0

    def get(self, texts: list[str]) -> np.ndarray:
        keys = [hashlib.sha1(t.encode("utf-8")).hexdigest() for t in texts]
        todo = [(k, t) for k, t in zip(keys, texts) if k not in self.vecs]
        if todo:
            t0 = time.perf_counter()
            for (k, _), v in zip(todo, self.model.embed([t for _, t in todo], batch_size=64)):
                self.vecs[k] = (v / np.linalg.norm(v)).astype(np.float32)
            self.embed_s += time.perf_counter() - t0
            self.embedded += len(todo)
        return np.stack([self.vecs[k] for k in keys])

    def save(self):
        np.savez(self.path, **self.vecs)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--exe", default="D:/TbrainBench/bin/timeline-wip/tbrain.exe")
    ap.add_argument("--model", default="sentence-transformers/paraphrase-multilingual-MiniLM-L12-v2")
    ap.add_argument("--cache", type=Path, default=Path("D:/TbrainBench/vec-cache"))
    ap.add_argument("--out", type=Path, default=Path("D:/TbrainBench/retrieval/vector_probe.json"))
    args = ap.parse_args()
    args.cache.mkdir(parents=True, exist_ok=True)
    emb = Embedder(args.model, args.cache)
    print(f"model {args.model} loaded in {emb.load_s:.1f}s", flush=True)

    convs = json.loads(rq.LOCOMO_DATA.read_text(encoding="utf-8"))
    lme = {x["question_id"]: x for x in json.loads(rq.LME_DATA.read_bytes())}
    corpora: dict[str, tuple] = {}
    rows = []
    for run, qid, _kind, snap, project, now, gold, _span, _exact, calls in rq.questions():
        if run.startswith("lme"):
            ckey = qid
            if ckey not in corpora:
                corpora[ckey] = corpus_lme(lme[qid])
            ids = {k: v.split("-", 2)[-1] for k, v in rq.host_ids(snap / "memory").items()}
        else:
            ci = int(project.rsplit("c", 1)[1])
            ckey = f"locomo{ci}"
            if ckey not in corpora:
                corpora[ckey] = corpus_locomo(convs[ci], ci)
            ids = rq.host_ids(snap / "memory")
        corpus = corpora[ckey]
        if not isinstance(corpus, tuple):
            sids = list(corpus)
            msgs = [(s, t) for s in sids for t in corpus[s]]
            mat = emb.get([t for _, t in msgs])
            owner = np.array([sids.index(s) for s, _ in msgs])
            blob = " ".join(t for _, t in msgs)
            vocab = {w[:5] for w in WORD.findall(blob.lower())}
            corpora[ckey] = corpus = (sids, mat, owner, blob, vocab)
        sids, mat, owner, blob, vocab = corpus
        for argv in calls:
            query = argv[argv.index("--query") + 1]
            kw_ids, matching = tbrain_rank(args.exe, snap, project, argv, now)
            kw = [ids.get(s, s) for s in kw_ids]
            sims = mat @ emb.get([query])[0]
            best = np.full(len(sids), -1.0)
            np.maximum.at(best, owner, sims)
            vec = [sids[i] for i in np.argsort(-best)]
            hyb = rrf(kw, vec)
            few, unseen = matching < 3, oov(query, vocab, blob)
            rank = lambda order: next((i + 1 for i, s in enumerate(order) if s in gold), None)  # noqa: E731
            rows.append({"run": run, "question_id": qid, "query": query, "few": few, "oov": unseen,
                         "kw": rank(kw), "vec": rank(vec), "hybrid": rank(hyb),
                         "fb_few": rank(hyb if few else kw), "fb_oov": rank(hyb if unseen else kw),
                         "fb_any": rank(hyb if few or unseen else kw)})
        emb.save()
    check = {rq.LOCOMO_SNAP / f"conv_{i:02d}" for i in range(len(convs))}
    for snap in check:
        rq.check_memory(snap)

    methods = ["kw", "vec", "hybrid", "fb_few", "fb_oov", "fb_any"]
    groups = {"LoCoMo": [r for r in rows if not r["run"].startswith("lme")],
              "LongMemEval": [r for r in rows if r["run"].startswith("lme")]}
    groups["LoCoMo, query has Chinese"] = [r for r in groups["LoCoMo"] if CJK.search(r["query"])]
    groups["LongMemEval, query has Chinese"] = [r for r in groups["LongMemEval"] if CJK.search(r["query"])]
    summary = {"model": args.model, "load_s": round(emb.load_s, 2), "embedded_texts": emb.embedded,
               "embed_s": round(emb.embed_s, 1)}
    for name, rs in groups.items():
        if not rs:
            continue
        g = {"searches": len(rs), "trigger_few": sum(r["few"] for r in rs), "trigger_oov": sum(r["oov"] for r in rs)}
        for m in methods:
            g[m] = {"rank1": sum(r[m] == 1 for r in rs), "top3": sum(bool(r[m]) and r[m] <= 3 for r in rs),
                    "top8": sum(bool(r[m]) and r[m] <= 8 for r in rs)}
        g["fb_any_vs_kw"] = {"better": sum((r["fb_any"] or 99) < (r["kw"] or 99) for r in rs),
                             "worse": sum((r["fb_any"] or 99) > (r["kw"] or 99) for r in rs)}
        summary[name] = g
    args.out.write_text(json.dumps({"summary": summary, "rows": rows}, ensure_ascii=False, indent=1), encoding="utf-8")
    print(json.dumps(summary, ensure_ascii=False, indent=1))


if __name__ == "__main__":
    sys.exit(main())
