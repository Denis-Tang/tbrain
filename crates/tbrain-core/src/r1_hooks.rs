//! Round-1 experiment hook seam (`r1_hooks.rs`).
//!
//! Provides zero-overhead env-gated switches and shared extension structs so
//! Tracks 1–4 each live in an exclusive module without merge conflicts.
//! When `TBRAIN_R1_MODE` is unset, `SearchTrackConfig` defaults to `Baseline`
//! (bit-compatible with frozen 2.8.1 ranking semantics on top of S1 + BUG-1..7).

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Active Round-1 experiment track selector (`TBRAIN_R1_MODE`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum R1TrackMode {
    #[default]
    Baseline,
    Track1,
    Track2,
    Track3,
    Track4,
    Combined,
}

/// 2x2 factorial ablation selector for Track 1 (`TBRAIN_R1_FACTORIAL`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum R1Factorial {
    #[default]
    None,
    /// Frozen 2.8.1 ranking on S1 foundation.
    T00,
    /// U2 fielded retrieval only (no Defended_8L).
    T10,
    /// Defended_8L anti-stale only (no U2).
    T01,
    /// Full Track 1 (U2 + Defended_8L).
    T11,
}

/// Disposable segmented index runtime switch (`TBRAIN_SEGIDX`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegIdxMode {
    /// Use `state/segidx/` when present and fresh; cleanly fall back to canonical scan if missing/corrupt.
    #[default]
    Auto,
    /// Disable `segidx` on search (force canonical scan).
    Off,
    /// Force deterministic streaming rebuild of `state/segidx/` before searching.
    ForceRebuild,
}

/// Crate-wide Round-1 configuration parsed once per request from environment variables.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SearchTrackConfig {
    pub mode: R1TrackMode,
    pub factorial: R1Factorial,
    pub segidx: SegIdxMode,
    pub t4_cascade: bool,
    pub t5_vector_gate: bool,
    pub use_bm25f_fielded: bool,
}

/// Blueprint alias for `SearchTrackConfig`.
pub type R1Config = SearchTrackConfig;

impl SearchTrackConfig {
    pub fn from_env() -> Self {
        let mode = match std::env::var("TBRAIN_R1_MODE")
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("t1" | "track1" | "incumbent") => R1TrackMode::Track1,
            Some("t2" | "track2" | "temporal") => R1TrackMode::Track2,
            Some("t3" | "track3" | "accounting") => R1TrackMode::Track3,
            Some("t4" | "track4" | "semantic") => R1TrackMode::Track4,
            Some("all" | "combined") => R1TrackMode::Combined,
            _ => R1TrackMode::Baseline,
        };

        let factorial = match std::env::var("TBRAIN_R1_FACTORIAL")
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_uppercase)
            .as_deref()
        {
            Some("T00") => R1Factorial::T00,
            Some("T10") => R1Factorial::T10,
            Some("T01") => R1Factorial::T01,
            Some("T11") => R1Factorial::T11,
            _ => R1Factorial::None,
        };

        let segidx = match std::env::var("TBRAIN_SEGIDX")
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("off" | "0" | "false" | "disabled") => SegIdxMode::Off,
            Some("rebuild" | "force_rebuild") => SegIdxMode::ForceRebuild,
            _ => SegIdxMode::Auto,
        };

        let parse_flag = |key: &str| {
            std::env::var(key).ok().is_some_and(|v| {
                matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
            })
        };

        let t4_cascade = parse_flag("TBRAIN_R1_T4_CASCADE");
        let t5_vector_gate = parse_flag("TBRAIN_R1_T5_GATE");
        let use_bm25f_fielded = matches!(factorial, R1Factorial::T10 | R1Factorial::T11)
            || (factorial == R1Factorial::None
                && matches!(
                    mode,
                    R1TrackMode::Track1
                        | R1TrackMode::Track2
                        | R1TrackMode::Track3
                        | R1TrackMode::Track4
                        | R1TrackMode::Combined
                ));

        Self {
            mode,
            factorial,
            segidx,
            t4_cascade,
            t5_vector_gate,
            use_bm25f_fielded,
        }
    }

    /// True when running pure foundation baseline (no Track 1–4 ranking overrides).
    #[inline]
    pub fn is_baseline(&self) -> bool {
        self.mode == R1TrackMode::Baseline && matches!(self.factorial, R1Factorial::None | R1Factorial::T00)
    }
}

/// Per-passage fielded token statistics exposed to Tracks 1–4.
#[derive(Debug, Clone, Copy, Default)]
pub struct PassageFieldStats {
    pub dl_prose: u32,
    pub dl_code: u32,
    pub dl_quoted: u32,
    pub has_prose_hit: bool,
    pub has_code_hit: bool,
    pub has_quoted_hit: bool,
}

/// Extension metadata carried alongside a search candidate for downstream tracks
/// (anti-stale provenance, temporal modality flags, idempotent source lineage).
#[derive(Debug, Clone, Default)]
pub struct CandidateExt {
    pub field_stats: PassageFieldStats,
    pub staleness_tags: Vec<String>,
    pub demotion_factor: f64,
    pub root_sources: BTreeSet<String>,
    pub temporal_flags: Vec<String>,
    pub extra_annotations: Vec<String>,
}

impl CandidateExt {
    pub fn new() -> Self {
        Self {
            demotion_factor: 1.0,
            ..Default::default()
        }
    }
}

/// Trait seam implemented by Track 1–4 modules so shared search orchestration
/// stays conflict-free across parallel worktrees.
pub trait SearchTrackHook {
    /// Adjust raw candidate score or annotate `CandidateExt` prior to page packing.
    fn adjust_candidate(
        &self,
        _config: &SearchTrackConfig,
        _session_id: &str,
        _block_id: &str,
        _role: &str,
        _score: &mut f64,
        _ext: &mut CandidateExt,
    ) {
    }

    /// Optional final annotation string (strictly budgeted inside `SEARCH_JSON_BUDGET`)
    /// after top-K windows are chosen.
    fn post_pack_notice(
        &self,
        _config: &SearchTrackConfig,
        _query: &str,
        _delivered_texts: &[&str],
    ) -> Option<String> {
        None
    }
}

/// Zero-overhead no-op hook used by `Baseline` (`research/r1-s1-foundation`).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopTrackHook;

impl SearchTrackHook for NoopTrackHook {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_baseline_and_segidx_auto() {
        let cfg = SearchTrackConfig::default();
        assert!(cfg.is_baseline());
        assert_eq!(cfg.segidx, SegIdxMode::Auto);
        assert!(!cfg.use_bm25f_fielded);
    }
}
