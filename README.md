<div align="center">

  <img src="crates/tbrain-desktop/icons/icon.png" alt="Tbrain Logo" width="88" height="88">

  <h1>Tbrain</h1>

  <p><strong>Local, verbatim, provenance-checked memory for coding agents.</strong></p>
  <p>Pure Rust · Zero LLM calls by default · Immutable Markdown · Native hooks for Claude Code, Codex, Antigravity, Pi &amp; DSH</p>

  <p>
    <a href="Cargo.toml"><img src="https://img.shields.io/badge/Version-2.9.0-1D4ED8?style=flat-square" alt="Version 2.9.0"></a>
    <img src="https://img.shields.io/badge/Core-Pure%20Rust-0F172A?style=flat-square&logo=rust&logoColor=white" alt="Pure Rust">
    <img src="https://img.shields.io/badge/Default%20LLM%20Cost-%240-047857?style=flat-square" alt="Default LLM Cost $0">
    <img src="https://img.shields.io/badge/Platform-Windows%20x64-334155?style=flat-square" alt="Windows x64">
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache--2.0-047857?style=flat-square" alt="Apache-2.0"></a>
  </p>

  <p>
    <strong>English</strong> · <a href="README_zh.md">简体中文</a>
  </p>

  <p>
    <a href="#what-you-actually-experience">What You Experience</a> ·
    <a href="#see-it-in-action">See It in Action</a> ·
    <a href="#why-tbrain">Why Tbrain</a> ·
    <a href="#under-the-hood">Under the Hood</a> ·
    <a href="#benchmarks">Benchmarks</a> ·
    <a href="#architecture">Architecture</a> ·
    <a href="#quick-start">Quick Start</a> ·
    <a href="#cli-reference">CLI</a>
  </p>

</div>

---

## What You Actually Experience

Install Tbrain once, toggle your coding agents on, register your repository, and forget about memory management. Here is what tangibly changes in your day-to-day coding workflow:

![What It Feels Like to Use Tbrain — Across Sessions, Compaction & Agents](docs/figures/experience_en.png)

1. **Say a rule once — stop repeating yourself across sessions and context compactions.**
   You never hand-edit `CLAUDE.md` or babysit an approval queue. Just tell your agent what matters in plain conversation (*"never upload raw user data"*, *"keep core search pure Rust"*). Next time you start a fresh session — or even right after a long session auto-compacts — your agent already starts with your active constraints **in your exact words**. If you ever have to correct the same mistake twice, Tbrain counts it (`Repeated 2×`), pins that rule to the top of future sessions, and nudges the agent to double-check before editing.
2. **Change your mind naturally — and old rules actually stay retired.**
   Tell your agent *"okay, open up the Maps API now, just keep raw user data local."* The rule updates immediately with the full nuance of your sentence preserved, while the old rule is explicitly retired. Weeks later, if any agent searches past discussions about external APIs, it sees `[NOT ACTIVE]` on the superseded quote instead of accidentally reviving outdated constraints.
3. **Ask about past work in plain language — including vague time expressions.**
   Ask *"why did we drop Dreaming two weeks ago?"* or *"what port constraint did I set last Wednesday?"* Your agent searches your history on demand, reads **what you said** ahead of pages of assistant output, gets exact resolved calendar dates alongside your quote, and sees an honest coverage count (*"matched 12, shown 8 — run `--page 2` for more"*) instead of guessing from a blurry summary.
4. **Switch freely across 5 coding agents and linked Git worktrees without losing context.**
   Design in **Claude Code**, implement in **Codex**, debug in **Antigravity**, **Pi**, or **DSH**, or spin up a second Git worktree for a feature branch — they all automatically share the same local project memory. You can also scope temporary rules to a single worktree so branch-specific decisions never leak into `main`.
5. **Run parallel subagents without trashing your memory — and send mid-run follow-ups safely.**
   Worker subagents still receive your project's active hard constraints so they don't violate your rules, yet they are blocked from writing a single byte of noisy chatter into your memory vault. Follow-up messages you send while the agent is still working are captured in order, while host system notifications and auto-resume prompts are automatically filtered out.
6. **Zero-maintenance desktop workbench + plain Markdown you own completely.**
   Open the lightweight Desktop Workbench to toggle all 5 agents on/off in one click, browse active rules, repeat counts, and recent sessions per project, or click straight into `INDEX.md` or any raw Markdown transcript. Normal turns with no rule changes stay completely silent (zero prompt spam, zero MCP context bloat, `$0` ongoing LLM bills). In Antigravity, a subtle UI status line confirms *"Tbrain memory loaded · N rules"* at startup without touching the model's prompt — and disconnecting removes only Tbrain's block with zero residue.

---

## See It in Action

### 1. What Your Agent Sees Automatically (Session Start & After Compaction)

Whenever you open a new session or trigger automatic context compaction in a registered repository (or any of its linked Git worktrees), Tbrain injects only active rules — ranked by repeat count — alongside your exact words:

```text
[Tbrain Memory · myapp] D:\TbrainMemory\myapp\INDEX.md
Active Hard Constraints (must follow; user's exact words prevail):
- R1 v2 · Only allow Maps API; raw user data must never leave the device (project) [Repeated 2x]
  Quote: "You can open up the Maps API now, but raw user data still cannot be uploaded." (sessions/2026-12/2026-12-24_091200_a1b2c3.md#U14)
- R2 v1 · All core indexing stays pure Rust with zero runtime LLM calls (project)
  Quote: "Keep core indexing pure Rust and zero LLM calls at runtime." (sessions/2026-12/2026-12-20_140511_d4e5f6.md#U3)

Notice: R1 has been corrected by the user 2 times. Double-check before editing, and consider adding an automated check to the repo.
```

> On ordinary turns with no rule changes, Tbrain stays completely silent. If a rule is added, revised, or retired in another session or agent, the next turn receives only the diff.

### 2. Changing Your Mind & Searching History Later

When you revise a requirement mid-project, the agent records a version-locked update citing your exact words:

```powershell
# Revise R1 from v1 -> v2 (rejected if version is stale, or if --quote isn't verbatim in a user turn)
tbrain flag --project myapp --host-key "codex:session-9f8e" `
  --op supersede --target R1 --base-version 1 `
  --title "Allow Maps API; keep raw user data local" `
  --quote "You can open up the Maps API now"
```

Days later, if any agent searches for `"external API"`, Tbrain puts your exact words first **and explicitly tags the superseded version as inactive**:

```powershell
tbrain search --project myapp --query "external API"
```

```text
Your words matched 4 messages, shown 4; assistant replies matched 9 messages, shown 2.

## 2026-12-24 Allow Maps API while keeping raw data local
sessions/2026-12/2026-12-24_091200_a1b2c3.md

[USER] U14 2026-12-24 09:12 (2 days ago) [Active rule R1 v2]
You can open up the Maps API now, but raw user data still cannot be uploaded.

## 2026-12-18 Initial offline architecture
sessions/2026-12/2026-12-18_113000_77aa11.md

[USER] U6 2026-12-18 11:30 (8 days ago) [Rule R1 v1 superseded — NOT an active requirement]
Disable all external APIs for now until security review completes.
```

---

## Why Tbrain

Most coding-agent memory setups eventually break down in one of three ways:

- **Static rule files (`CLAUDE.md` / `AGENTS.md`)** go stale fast — you have to remember to edit them by hand every time decisions evolve, and they archive zero session history.
- **LLM-summarized memory plugins** rewrite your words in the background, burn API cost and hours of ingestion time, quietly drop critical qualifiers, and let outdated summaries resurface as active truth.
- **Naive full-text or vector RAG** mixes old and new decisions by similarity, drowns user requirements under verbose assistant outputs, and lets worker subagents pollute the shared index.

### Tbrain's Design Principle: *Code Manages Facts. Models Manage Understanding.*

Tbrain leaves intent judgment to the active coding agent and hands **everything deterministic** — verbatim storage, provenance verification, version locking, date arithmetic, user-first ranking, and index recovery — to a fast local pure-Rust engine with **zero external LLM calls by default**.

![Why Tbrain — Architectural Comparison Across Memory Approaches](docs/figures/comparison_en.png)

---

## Under the Hood

For engineers auditing Tbrain's exact invariants and specifications:

- **Append-Only Verbatim Storage & Pure-Rust `segidx` LSM:** Main-session turns (`#U1`, `#A1`, ...) are written atomically to `sessions/*.md` and never modified. Derived indexing runs on a zero-C-dependency pure-Rust size-tiered LSM (`state/segidx/`) with 64 KiB buffered posting reads, dual-slot CRC32C manifests (`500/500` crash recovery), and automatic reconciliation when session files are externally edited, relocated, or deleted.
- **Code-Enforced Rule Guardrails & Revocation Tombstones ([docs/MEMORY_RULES.md](docs/MEMORY_RULES.md) *(ZH)*):** Rules are organized into `constraint`, `principle`, and `decision` tiers under a 4-valued authority state (`Active`, `Superseded`, `Retired`, `Conflict/OtherScope`) with explicit `--worktree` scoping. Every `tbrain flag` mutation checks that `--quote` appears verbatim in a real user turn, guards concurrent updates with `--base-version`, blocks relaxing a `constraint` without *new* user words, and surfaces compact 1-line revocation tombstones at startup so retired rules never vanish silently (`−54.8%` empty startup boilerplate while keeping full `3,000 / 4,000`-char active rule caps).
- **Fielded Retrieval, Pinned Bilingual Lexicon & R1-Strict Gated Fallback ([docs/SEARCH.md](docs/SEARCH.md) · [docs/TIMELINE.md](docs/TIMELINE.md) · [docs/VECTOR.md](docs/VECTOR.md) *(ZH)*):** Separates blockquotes, code/logs, and user prose syntactically (`10/10` on buried 6 KB log-tail instructions), runs bounded RM3 + 1-hop bridging, packs output with a `75/25` user/assistant split sorted chronologically inside each session (`U1 < A1 < U2`), supports an optional SHA-256-pinned public `CC-CEDICT` bilingual lexicon (zero hand-authored synonyms), resolves English/Chinese dates in ~60 µs/message, and keeps the optional local ONNX model (`tbrain-embed`, `--vector auto`, off by default) strictly gated against authority/rule conflicts (`0/180` false triggers).
- **Self-Healing Indexes & Corruption Transparency:** `INDEX.md`, `state/index_meta.json`, and `state/segidx/` are pure deterministic projections of `sessions/*.md`. Delete or corrupt them and Tbrain rebuilds automatically (`20/20` exact post-edit parity); if a decision record inside a session file is damaged, Tbrain explicitly warns which rule ID and file may be stale instead of silently masking the error.

---

## Benchmarks

Tbrain publishes **all evaluation scripts, anonymized summary JSONs, confidence intervals, and negative/falsified findings** in [`docs/research/`](docs/research/README.md) *(ZH)* and [`bench/`](bench/README.md) *(ZH)*. We report gains alongside statistical parity slices, ceiling effects, and explicit failure boundaries rather than cherry-picking favorable slices.

### 1. 10,000-Session Local Storage & Indexing Benchmark (`121.6 MiB` Markdown)

Under a matched serial harness over **10,000 high-entropy bilingual engineering sessions (100,000 messages, `121.63 MiB` raw Markdown)** with aligned durability (`sync_data`/`sync_all`), Tbrain 2.9's pure-Rust `tbrain-segidx` compares against open-source local engines as follows:

![10,000-Session Local Engine Benchmark](docs/figures/scale_10k_engines_en.png)

- **Matched bare-engine harness:** `tbrain-segidx` achieves `20.0 ms` p50 / `47.5 ms` p95 cold-process latency, `11.5×` sustained 160-append OS write amplification (`104×` lower than Tantivy `1,201×`, `856×` lower than redb `9,843×`, `7,247×` lower than legacy `2.8.1`), `+0.90 MiB` binary delta, `0` C dependencies, and `500/500` crash recovery (`20/20` exact post-edit parity). *(Note: Tantivy `0.22` links C `zstd-sys`, while `0.27` with `--no-default-features` removes the C dependency.)*
- **Full production CLI end-to-end (`tbrain.exe`, incl. `28.4 ms` process spawn & rule governance):** `101.8 ms` p50 / `141.6 ms` p95 across 70 mixed queries (**`48×` p50 / `187×` p95 speedup** over `2.8.1`'s `5,012 / 27,841 ms`), `24.9 MiB` max query RAM, `10.9 s` / `120.3 MiB` peak streaming rebuild, and **`−91.6%` p95 OS `ReadOps`** (`−47.3%` buried 6 KB log-tail p95) via buffered `SegmentReader`. On sequential `tbrain hook` appends, `segidx` delta WA is `8.8×` (same-session) and `338×` (new-session, rewriting a ~2 MiB metadata journal every 32 appends; `504×/750×` whole-process, still >110× lower than `2.8.1`).

### 2. Untouched Blind Holdout Scorecard (`1,647` Items + `64` Real Coding Runs)

After freezing binary `332cf308` (`v2.9.0` core), we unlocked an untouched blind holdout (`2,692` opaque `sess_<8hex>` IDs, `0` cached calls, `100%` budget & immutability compliance) covering real Python (`jinja`) and Rust (`globset`/`semver`) counterfactual coding worlds plus blind QA pillars:

![Untouched Blind Holdout Scorecard — Gains, Parity & Honest Boundaries](docs/figures/blind_eval_scorecard_en.png)

- **Real counterfactual coding (`16` worlds × `4` arms = `64` real `pytest`/`cargo test --offline` runs, zero LLM judge):** Tbrain 2.9 reaches **`100%` resolution (`16/16`, `0%` wrong-world errors, `100%` World-D `flag retire` recovery)** vs `25%` No-Memory (`p = 4.88e-4`) and `50%` stale `AGENTS.md` (`50%` wrong-world errors, `0%` on `flag retire`, `p = 7.81e-3`), with `−34.2%` startup chars vs `2.8.1` (`763k` vs `637k` total tokens across all 16 tasks, and `−35.3%` tokens on all 3 Rust distractor tasks).
- **Verified blind gains:** `6 KB` buried log-tail instruction visibility `10% → 100%`; anti-stale Clean Evidence Delivery `CED@B` `10.0% → 69.2%` (`+59.2 pp`, `p = 8.47e-22`, **`0.0%` false demotion** on active controls, **`100%` historical audit recall**); non-vector cross-lingual/fuzzy QA `66.5% → 80.0%` (`+13.5 pp`, `p = 1.40e-6`, `MKQA ZH→EN 40.0% → 93.3%`) at **`−39.1%` fewer input tokens**; optional gated vector fallback (`--vector auto`) reaches **`96.5%`** (`PrefEval 27.5% → 100%`) with **`0/180`** false triggers on rule-conflict/stale cases.
- **Honest parity slices & open boundaries:** On blind Temporal (`217Q`: `69.6%` vs `70.5%`, `p = 0.75`) and Abstention (`240Q`: `94.2%` vs `94.2%`, `p = 1.00`), 2.9 holds statistical parity while cutting input tokens `−8.6%` to `−17.9%` (`MuSiQue` selective AURC `−16.3%`). Pure implicit zero-overlap preferences (`PrefEval`) remain a non-vector ceiling (`27.5%` without vector fallback), uncodified prose supersession (`A3/A4/A6`) is intentionally deferred to the LLM to preserve `0%` false demotions, and strict 5-event global ordering over 100K-token narratives (`BEAM_event_ordering`) scores `0/20` under a single 16 KB window. *(Disclosure: blind coding is 100% programmatic; blind QA used Gemini reader + independent anonymized Gemini judge with `96.8%–100%` bidirectional swap consistency; OpenAI second-vendor re-check pending OAuth refresh. Full log: [2026-12-30 R1–R2 Research Log](docs/research/2026-12-30-r1-r2-autonomous-research-and-blind-eval.md) *(ZH)*.)*

### 3. External Framework Tradeoffs (`Tbrain` vs `Mem0` vs `Graphiti` + Full 500Q Reference)

Under matched serial runs on `gpt-5.6-luna`:

![External Memory Framework Comparison — Cost, Fidelity & Full 500Q Reference](docs/figures/external_cost_and_fidelity_en.png)

- **Ingestion cost vs exactness:** Across `102` matched items (`569` sessions), Mem0 burned `5.61M` input tokens (`749` LLM calls; `7.4 min/Q` on long chat) and Graphiti burned `17.18M` input tokens (`5,168` calls; `21.7 min/Q`), whereas Tbrain used **`0` ingest LLM tokens** (`33 ms` local rebuild). On the `90Q` mini-repo exact-parameter check (a simple ceiling suite where plain BM25 also scores `100%`), LLM-on-write rewriting caused Mem0 to drop to `88.9%` and Graphiti to `93.3%`.
- **Full 500Q LongMemEval_S reality check:** Rather than extrapolating from the tiny `12Q` cost slice (`Tbrain 12/12`, `Mem0 12/12`, `Graphiti 8/12` with tighter truncation), we evaluated the entire **500-question LongMemEval_S**: `Tbrain 2.8.1` scored **`76.2%`** vs plain flat BM25 **`74.6%`** (`+1.6 pp`, `p = 0.46`, not statistically significant; `93.6%` blind-judge agreement) and No-Memory `6.2%`. Full write-up: [Wave 1 Diagnostics](docs/research/2026-12-29-wave1-diagnostics.md) *(ZH)*.

### 4. BEAM 500K Head-to-Head — All 10 Categories (`Tbrain 2.8.1` vs `Mem0 2.2.1` vs `EverOS`)

Under a pre-frozen protocol across **35 long public conversations (700 questions, 1,959 rubric items)** using the exact same answering & blind judge model (`openai/gpt-5.6-luna`) and 32,000-character memory budget (archived `2026-12-25` run, showing all 10 categories without omitting weak slices):

![BEAM 500K All-10-Category Head-to-Head Comparison](docs/figures/beam_eval_v2_en.png)

| System | Mean Score (/100) | Score ≥ 0.5 | Abstention (/100) | Avg Context (est. tokens) | Cumulative Ingest | Standalone Store |
|---|---:|---:|---:|---:|---:|---:|
| **Tbrain 2.8.1** *(pure local, $0 LLM ingest)* | **65.13** | **504 / 700** | **64.29** | **6,314** *(-21%)* | **1.40 h** *(0 LLM calls)* | **79.5 MB** |
| Mem0 2.2.1 | 63.69 | 493 / 700 | 47.14 | 7,980 | 60.87 h | 2,985.0 MB |
| EverOS (`b1f865e`) | 62.87 | 491 / 700 | 40.71 | 7,998 | 36.91 h | *(shared DB)* |

**How to read these results honestly:**
- **Overall score parity without LLM ingestion:** Tbrain recorded `65.13` (partial-credit rubric mean, not exact match) with **0 LLM extractions** and **0 vector fallback triggers**. In 10,000 conversation-cluster bootstrap draws, `Tbrain − Mem0 = +1.44 [−1.14, +3.96]` and `Tbrain − EverOS = +2.26 [−0.13, +4.65]` — both CIs cross zero and fall below our pre-registered 5-point threshold, so we report parity rather than statistical superiority.
- **Moat vs weakness:** **Abstention** (`64.29` vs `47.14` / `40.71`) is the sole large lead, while excluding abstention all three average `65.2–65.5` across the remaining 9 categories (`630Q`). **Global Event Ordering** (`45.7` partial credit; `0/20` strict exact-order) and **Temporal Reasoning** (`47.3`) remain honest limitations. Retrieval median latency in this archived 2.8.1 run was `531 ms` (incl. CLI spawn) vs Mem0 `250 ms` (in-process) and EverOS `344 ms` (HTTP); `v2.9.0`'s `segidx` directly targets this scaling bottleneck. Full write-up: [2026-12-25 BEAM & Preferences Study](docs/research/2026-12-25-beam-and-preferences.md) *(ZH)* · Data: [`docs/eval/2026-12-25-beam-and-preferences.json`](docs/eval/2026-12-25-beam-and-preferences.json).

### 5. Rule Adherence, Compaction Survival & Historical v2.8 Search Upgrade

![Rule Survival, Post-Compaction Recovery & Message-Level Search Upgrade](docs/figures/rules_recovery_en.png)

- **Cross-session rule adherence (PrefEval, n=100):** `13/100` (No Memory) → `70/100` (Tbrain 2.8.0) → **`79/100`** (Tbrain 2.8.1; `+9 pp`, 95% CI `[+1, +18]`). *(In this tiny 5-item profile, Mem0 fits all 5 preferences in a single recall window at 99/100, which does not extrapolate to long-running repositories.)*
- **Survival across automatic context compaction (n=40):** `22/40` (55%) → **`31/40` (77.5%)** (`+22.5 pp`, 95% CI `[+12.5, +32.5]`).
- **Safe retirement (n=20 each):** **`20/20`** correctly retired when explicitly requested; **`0/20`** falsely retired during normal tasks.
- **Message-level search upgrade (2.7.1 → 2.8, zero LLM calls):** Real project memory page-1 hit rate `46%` → **`97%`** (`86%` without rule-title signposts); BEAM 100K (`355Q`) page-1 annotated evidence `41%` → **`65%`** across all 9 categories.

> **Reproduce all README charts:** `python docs/figures/make_readme_figures.py && python docs/figures/make_readme_r2_figures.py`
> **Historical v2.4 Benchmarks (LoCoMo 1,986Q, Anti-Pollution, Dreaming Ablation):** See [docs/BENCHMARKS.md](docs/BENCHMARKS.md) *(ZH)*.
> **Open Research, Falsification Graveyard & Retraction Log:** See [docs/research/README.md](docs/research/README.md) *(ZH)*.

---

## Architecture

![Tbrain Architecture — Local, Verbatim, Provenance-Checked Memory](docs/figures/architecture_en.png)

### Tech Stack

| Layer | Implementation |
|---|---|
| Core Engine & CLI | Pure Rust workspace (`tbrain-core`, `tbrain-cli`) — zero external runtime dependencies |
| Retrieval & Index Engine | Pure-Rust `tbrain-segidx` LSM (64 KiB buffered reader) · fielded BM25F · `75/25` chronological packing · pure-function bilingual timeline · optional SHA-256-pinned public `CC-CEDICT` lexicon |
| Optional Vector Fallback | Standalone `tbrain-embed` ONNX helper (`paraphrase-multilingual-MiniLM-L12-v2` quantized, 384-dim, SHA-256 verified) — off by default, R1-strict gated against authority conflicts |
| Desktop Workbench | Tauri 2 + native HTML / CSS / JS (`tbrain-desktop`) — zero heavy frontend framework · signed in-app auto-updater (`latest-v2.json`) |
| Local Storage | Append-only Markdown (`sessions/`) + rebuildable derived state (`INDEX.md`, `state/index_meta.json`, `state/segidx/`) |

### On-Disk Vault Layout

```text
<memory_root>/<project_id>/
├── INDEX.md                        # Human-readable rule & session directory (derived, rebuildable)
├── sessions/
│   └── 2026-12/
│       └── 2026-12-25_100412_ab12cd.md   # Immutable verbatim turns (#U1, #A1...) + [DECISION] log
└── state/
    ├── index_meta.json             # Deterministic replay projection (auto-heals if deleted/corrupted)
    └── segidx/                     # Pure-Rust size-tiered LSM segments + CRC32C dual manifests (rebuildable)
```

---

## Quick Start

> **Platform & Installer:** Tbrain targets **Windows x64** (`tbrain-desktop` and process-tree subagent detection use Windows APIs). Download the signed **`v2.9.0`** installer directly from [GitHub Releases](https://github.com/Denis-Tang/tbrain/releases/latest) (supports in-app signed auto-updates via `latest-v2.json`), or build from source below.

### 1. Build from Source

Requires the [Rust toolchain](https://rustup.rs/) and [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/) on Windows:

```powershell
# Clone the repository
git clone https://github.com/Denis-Tang/tbrain.git
cd tbrain

# Run the test suite and build release binaries (CLI + Desktop + optional embed helper)
$env:CARGO_TARGET_DIR = "$env:LOCALAPPDATA\tbrain-cargo-target"
cargo test --workspace -j 4
cargo build --workspace --release -j 4
```

This produces:
- `tbrain.exe` — CLI & native agent hook engine
- `tbrain-desktop.exe` — lightweight desktop workbench for 1-click setup
- `tbrain-embed.exe` — optional local ONNX fallback worker (dormant until installed)

### 2. Connect Your Coding Agents

Use either the **Desktop Workbench** (`& "$env:CARGO_TARGET_DIR\release\tbrain-desktop.exe"` → **Agent** tab) or the **CLI**:

```powershell
$tbrain = "$env:LOCALAPPDATA\tbrain-cargo-target\release\tbrain.exe"

# Connect one agent or all five at once (only adds Tbrain's block; preserves existing hooks)
& $tbrain connect claude      # or: codex | antigravity | pi | dsh | all
& $tbrain status
```

| Agent | How Changes Take Effect |
|---|---|
| **Claude Code** | Open a new session |
| **Codex** | Restart Codex (first-time setup: run `/hooks` inside Codex to trust) |
| **Antigravity** | Takes effect on the next new conversation |
| **Pi** | Open a new session or run `/reload` |
| **DSH** | Fully quit and relaunch DSH |

> Disconnecting (`tbrain disconnect <host|all>`) cleanly removes only Tbrain's hook block and leaves every other hook/plugin untouched.

### 3. Register a Repository

Register your repository root in the Desktop Workbench (**Projects → Add Project**) or via CLI:

```powershell
& $tbrain project add myapp "D:\repos\myapp"
```

All agent sessions opened inside `D:\repos\myapp` — including any linked Git worktrees of that repo — automatically share this project's memory under your configured memory root (inspect or change via `tbrain config --memory-root <path>`).

### 4. Optional: Enable Local Vector Fallback

Only needed if you frequently search across languages (e.g., querying in Chinese against English sessions) or want a semantic fallback when keyword search finds zero matches:

```powershell
& $tbrain vector install           # Downloads pinned ONNX model (~252 MB) with SHA-256 verification
& $tbrain vector warm --project myapp
```

---

## CLI Reference

In normal day-to-day coding, hooks handle recording and constraint injection automatically. Agents (or you) can invoke these commands directly whenever needed:

```powershell
# Search verbatim user turns and rules (user quotes ranked first)
tbrain search --project myapp --query "auth timeout"
tbrain search --project myapp --query "last Wednesday deployment" --page 1

# Expand full surrounding context for a specific message block
tbrain read --project myapp --target "sessions/2026-12/2026-12-24_091200_a1b2c3.md" --around-block U14

# List active long-term rules with original user quotes
tbrain rules --project myapp

# Record, revise, retire, or count a repeated user rule (requires verbatim --quote)
tbrain flag --project myapp --host-key "codex:<session-id>" `
  --op add --level constraint --scope project `
  --title "No external APIs" --quote "Do not call any external APIs"

tbrain flag --project myapp --host-key "codex:<session-id>" `
  --op supersede --target R1 --base-version 1 `
  --title "Allow Maps API only" --quote "You can open up the Maps API now"

tbrain flag --project myapp --host-key "codex:<session-id>" `
  --op repeat --target R1 --quote "Again, raw user data must stay local"

# List sessions by date window, inspect index health, or rebuild derived indexes
tbrain list --project myapp --since 2026-12-01 --with-preview
tbrain reindex --project myapp --check     # read-only diff; add --write to rebuild after manual edits
tbrain doctor                              # verify binary path and PATH consistency
```

---

## Project Structure

```text
Tbrain/
├── AGENTS.md                 # Agent development entry point -> agent.md & rules.md
├── agent.md                  # Technical roadmap & engineering trade-off principles
├── rules.md                  # Non-negotiable invariants & evaluation gating rules
├── crates/
│   ├── tbrain-core/          # Verbatim storage, BM25 search, timeline, rule replay, host hooks
│   ├── tbrain-cli/           # tbrain.exe: hook runner & developer/agent CLI
│   ├── tbrain-desktop/       # tbrain-desktop.exe: Tauri 2 desktop workbench
│   └── tbrain-embed/         # tbrain-embed.exe: isolated optional local ONNX vector helper
├── docs/
│   ├── MEMORY_RULES.md       # Rule lifecycle, provenance verification & self-healing spec (ZH)
│   ├── SEARCH.md             # Message-level BM25, budget & coverage spec (ZH)
│   ├── TIMELINE.md           # Pure-function bilingual date resolution spec (ZH)
│   ├── VECTOR.md             # Optional local ONNX fallback spec (ZH)
│   ├── BENCHMARKS.md         # Historical V2.4 benchmarks, ablations & audit trail (ZH)
│   ├── research/             # Chronological research log: hypotheses, failures & retractions (ZH)
│   ├── eval/                 # Anonymized evaluation summary JSONs
│   └── figures/              # Bilingual README charts & reproducible plotting scripts
├── bench/                    # Evaluation scripts, fixtures & reproducibility docs
└── scripts/
    └── release.ps1           # Test, build, sign & GitHub Release automation
```

<details>
<summary><strong>Maintainers: Building & Publishing a Signed Installer</strong></summary>

Update `version` in the root `Cargo.toml`, then run:

```powershell
# Build and sign locally
powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Notes "Release notes"

# Build, sign, and publish to GitHub Releases
powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Notes "Release notes" -Publish
```

Installers are signed with `%USERPROFILE%\.tauri\tbrain-updater.key` (public key in `crates/tbrain-desktop/tauri.conf.json`).

</details>

---

## FAQ

**Why did Tbrain remove background "Dreaming" / LLM memory consolidation?**
In our V2.4 controlled ablation ([docs/BENCHMARKS.md](docs/BENCHMARKS.md#5-dreaming-夜间整理消融实验)), a single full Dreaming pass burned ~2.54M tokens while yielding no net QA gain on 100 paired LoCoMo questions (`82%` off vs `79%` on, McNemar `p = 0.45`) — and second-hand rewriting introduced subtle semantic drift. Since v2.7, Tbrain relies exclusively on immutable verbatim records plus code-verified `tbrain flag` mutations from the active agent: immediate effect, zero background LLM cost, zero approval queues.

**Does Tbrain send my conversation history to any cloud service?**
No. Tbrain stores, indexes, searches, and validates everything locally on disk with zero telemetry and zero external API calls. Naturally, any rules or search excerpts injected into your host coding agent become part of that agent's prompt context and follow your host agent's own model provider policy.

**What happens if I move/delete a session file or corrupt `state/index_meta.json`?**
`INDEX.md` and `state/index_meta.json` are derived caches rebuilt deterministically from `sessions/*.md`. Deleting or corrupting them triggers automatic recovery. If you relocate a session file, Tbrain finds it by filename; if you delete it, active rules keep working using their recorded verbatim `quote`. If a decision record itself is corrupted, Tbrain explicitly warns you which rule may be stale instead of silently masking the error.

**Does legacy `0.7.x` auto-upgrade to V2?**
No. V2 is a ground-up pure-Rust rewrite with an independent install path and storage format. Legacy `0.7.x` can be uninstalled cleanly.

**Windows installer error `Error writing temporary file` (legacy NSIS package)?**
This is a known NSIS limitation when Windows has *"Beta: Use Unicode UTF-8 for worldwide language support"* enabled and the `.exe` sits inside a non-ASCII directory path. Move the installer to an ASCII-only folder (such as `Downloads`) before running it.

---

## Contributing & License

Before contributing code or retrieval changes, please read [agent.md](agent.md) and [rules.md](rules.md) — Tbrain enforces strict regression invariants (verbatim user words first, code-verified rule state, vector fallback strictly secondary, paired evaluation before adopting new mechanisms).

Licensed under the [Apache-2.0](LICENSE) License.

If Tbrain saves you from repeating yourself across coding sessions, consider giving it a Star.
