# Wave 3 Pre-Implementation Empirical Pilots: Non-Vector Retrieval & Anti-Stale Governance (2026-12-29)

## Purpose
Before modifying frozen Tbrain `2.8.1` (`8776a22`) for Wave 3, we ran isolated dual-model design (Gemini + Codex `6.3 Astra` with `research-driven-development`), followed by four empirical pilot experiments (`P1`, `P1b`, `P1c`, `P2`) and a single-round `6.3 Astra` convergence audit. All scripts and raw JSON reports are unified under `D:\TbrainBench\arxiv-eval-2026\wave3_design\`.

## 1. Offline Non-Vector Retrieval Screening (`P1`, `P1b`, `P1c` — Zero LLM Calls)

### Pruned Mechanisms (Negative Empirical Signal)
- **Unconditional Q->A pairing (`P1 V3`)**: Lifted `single-session-assistant` visibility (`8.9% -> 37.5%`), but cannibalized page budget and dropped `multi-session` (`80.0% -> 60.8%`) and `temporal-reasoning` (`90.2% -> 77.3%`).
- **Naive hard per-session cap (`P1 V6`, cap=2)**: Dropped LME-500 `all_gold_visible` from `78.91% -> 61.59%`.
- **Unabated heuristic stacking (`P1 V_COMBO`)**: Dropped LME-500 `all_gold_visible` to `44.89%`.
- **Heavy novel-session submodular bonus (`P1b C3/C4/C5`, `s_gain=1.2 + d_gain=0.4`)**: Lifted session recall to `97.49%`, but pulled distractor sessions that dipped `multi-session` (`86.4% -> 80.8%`) and `temporal` (`92.4% -> 89.4%`).
- **Simple irregular-verb morphology + unconditional SDM (`P1 V2`)**: `-0.20 pp` (`78.91% -> 78.71%`).
- **2-hop entity PPR (`P1c U3/U4`)**: Underperformed bounded 1-hop rare-identifier/date bridge (`U2`) on both LoCoMo-Dev40 multi-hop (`40% vs 50%`) and LME-500 (`87.89% vs 88.52%`) due to hub-term drift.
- **Prose-only snippet preference without code-IDF check (`P1c` initial run)**: Caught by explicit stacktrace log-error anti-regression (`log_err_vis = 0/10` when common prose word matched); resolved by IDF-weighted prose-vs-code comparison (`best_prose_idf >= code_only_idf`), restoring `10/10` log-error visibility with `10/10` buried-6KB R@1.

### Pilot-Supported Winner (`U2_fld_rm3_1h_d25`, `p1c_refined_winner_report.json`)
Code-aware fielded BM25F (`prose 1.0x`, `code 0.28x log1p`, `quoted 0.20x`) + compound-identifier preservation + IDF-weighted prose/code snippet seek + prose-gated RM3 + bounded 1-hop rare-identifier/date bridge + score-gated dual-channel budget packing (`75%` user / `25%` assistant, adaptive `40%` on assistant intent or `top_a > 1.10 * top_u`, unused reclaimed by user):
- **500-session Heavy 6KB Buried-Needle + 10 Stacktrace Log-Error Queries**: `clean_r1 = 10/10`, `buried_6kb_r1 = 10/10` (vs `1/10`), `tail_vis = 10/10`, `log_err_r1 = 10/10`, `log_err_vis = 10/10`.
- **LoCoMo-Dev40** (holdout conversations `[2, 4, 5]` untouched): `sess = 100.0%`, `all_blocks = 60.0%` (`+10.0 pp`), `cat1_multihop = 50.0%` (`+20.0 pp`).
- **LongMemEval_S 500 (`n=479` non-abstention, dev/tuning set)**: `sess_full = 96.87%` (`+1.25 pp`), `all_gold_visible = 88.52%` (`+9.60 pp`, `46/479` raw gain; `asst 7.1% -> 71.4%`, `multi 80.0% -> 84.0%`, `temp 90.2% -> 91.7%`, `user 93.8% -> 96.9%`, `ku 98.6% -> 100.0%`, `pref 80.0% -> 80.0%`).

## 2. End-to-End LLM Micro-Pilots (`P2`, `gpt-5.6-luna priority`, `p2_e2e_pilot_report.json`)
- **P2-A (80 Adversarial Multi-Session Anti-Stale Scenarios, 8 attack families x 10 modules, identical top-2 slot / 2,400-char cap)**:
  - `Base_281`: Acc `65.0%`, Poison `16.25%`, `CED@B = 6.25%`, Unmarked Poison `81.25%`.
  - `Defended_8L`: Acc `100.0%` (`+35.0 pp`, 95% CI `[+25.0, +46.25]`, `wlt = 28-0-52`, exact McNemar `p = 7.45e-9`), Poison `0.0%`, `CED@B = 88.75%` (`+82.50 pp`, CI `[+73.75, +90.0]`, `wlt = 66-0-14`, `p = 2.71e-20`), Unmarked Poison `11.25%`.
  - Largest baseline failures closed: `A8_secondary_echo_of_retired` (`0% -> 100%`), `A7_pasted_old_doc_quote` (`20% -> 100%`), `A3_unapproved_assistant_poisoning` (`20% -> 100%`), `A5_cross_worktree_contamination` (`80% -> 100%`). Observed limitation on `A6_implicit_unflagged_evolution` (`100%` Acc via chronological ordering, `10%` `CED@B` since informal prose lacks explicit rule lineage).
- **P2-B1 (25 Heavy 6KB + 5 Stacktrace Log-Error E2E QA)**: Both `100.0%` (disclosed: Python `B0` baseline used hit-centered windowing rather than frozen `tbrain.exe`'s 4KB-head truncation, so `U2`'s primary verification here is zero log-error anti-regression alongside `100%` buried-6KB QA).
- **P2-B2 (60 Hard LongMemEval_S E2E QA: 20 assistant + 20 multi-session + 20 temporal)**:
  - `B0_tbrain281`: `58.33%` (`asst 40.0%`, `multi 80.0%`, `temp 55.0%`), `248,201` input tokens.
  - `U2_fld_rm3_1h_d25`: `80.00%` (`+21.67 pp`, CI `[+8.33, +35.00]`, `wlt = 16-3-41`, exact McNemar `p = 0.004425`; `asst 85.0%`, `multi 90.0%`, `temp 65.0%`), `243,313` input tokens (`-1.97%`).

## 3. Single-Round `6.3 Astra` Convergence Audit (`APPROVE_WITH_SPECIFIC_TWEAKS`)
Verified P2 JSON match (`PASS`) and locked mandatory Wave 3 blind confirmation disciplines:
1. Keep LME-500 explicitly labeled as a development/regression benchmark; use untouched LoCoMo `[2, 4, 5]`, unseen anti-stale templates + clean false-positive controls, and matched frozen `2.8.1` vs `3.0-rc` Rust binaries under identical rendered budgets (counting tags/pointers/tombstones) for blind confirmation.
2. Preserve 100% pure-Rust build (`crates/tbrain-core/Cargo.toml` has zero C dependencies) by building a disposable pure-Rust incremental fielded index + WAL cache instead of bundling C SQLite.
3. Defer generalized bitemporal SQL infrastructure and arbitrary Markdown semantic conflict extraction; gate RM3 and 1-hop bridge on incremental Rust ablations and measured 10k-session stage latency.
