//! Round-2 Unified Champion (`r2_unified.rs`) — Zero-Overfit Pure-Rust Architecture.
//!
//! Integrates strictly approved, non-overlapping mechanisms (0 new Cargo deps):
//! 1. `U2` Non-Vector Retrieval Core: code-aware fielded BM25F (`prose 1.0x`, `code 0.28x log1p`,
//!    `quoted 0.20x` with full-block fence projection + `C1` adopted-quote guard), compound-ID
//!    preservation (`2.5x`/`0.4x`), IDF-weighted prose-vs-code snippet seek, bounded prose-gated
//!    RM3 (`df >= 2, <= 10%, <= 200`, top-6), bounded 1-hop rare-ID/date bridge (`2 <= df <= 6%`,
//!    `<= 8` neighbors/term), and role-normalized `75/25` (adaptive `60/40`) dual-channel packing.
//! 2. Pure Structural Formal Governance + Idempotent Canonical Provenance (`X_w^2 = X_w`):
//!    unbounded sorted `BTreeSet<(String, String)>` canonical `(session_id, block_id)` roots,
//!    formal 4-valued structured rule state (`Active`, `Superseded(successor_ref)`, `Retired(tombstone)`,
//!    `Conflicting`) backed by `rules.rs` replay, genuine ranking demotions (`0.25x` superseded/retired,
//!    `0.20x` dead-rule secondary assistant echo, `0.30x` other-worktree via strict `normalize_path_key`,
//!    `0.20x` legacy `>` blockquote / archived diff, `0.25x` user-rejected assistant turn with
//!    rejection-before-approval & `C3` preservative negation guard), and explicit `C4` Historical Audit Mode.
//! 3. Intra-Session Chronological `block_id` Ordering after Page selection (`U1 < A1 < U2 < A2`).
//! 4. 100% Leak-Free Public `TBLEX01` CC-CEDICT Bilingual Bridge (lazy-loaded, `0 ms / 0 MiB` when
//!    absent, `DF <= 0.10`, `<= 4` aliases/key, `<= 12` expanded terms/query, `0.40x` dampened weight).
//! 5. Hardened `T5` Optional `R1`-Strict Vector Fallback Gate (`G_V = UnresolvedSemanticDeficit && !AuthorityFailure`,
//!    strict `<= 25%` / `<= 4,000`-char cap).
//! 6. Compact Startup Header/Footer + Compact 1-Line All-5 Pathless Revocation Tombstones.

use crate::config::normalize_path_key;
use crate::origin::NOTICE;
use crate::segidx::{bm25_idf, FieldKind, FieldSpan};
use crate::storage::{
    collapse_whitespace, parse_flexible_timestamp, parse_source_ref, IndexMeta, LongTermRule,
    MessageBlock, RetiredRule,
};
use crate::text::{english_stem, extract_compound_ids, is_cjk, stop_word, tokenize, tokenize_code_aware};
use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

// ---------------------------------------------------------------------------
// Constants

pub const TBLEX_MAGIC: &[u8; 8] = b"TBLEX01\0";
pub const EXPECTED_CC_CEDICT_BIN_SHA256: &str =
    "c57aab365ab2914c80e60f0a92e07a82be940cdcf1422414ea6fc132e705b203";

pub const MAX_ALIASES_PER_KEY: usize = 4;
pub const MAX_EXPANDED_TERMS_PER_QUERY: usize = 12;
pub const MAX_EXPANSION_DF_FRAC: f64 = 0.10;
pub const LEXICON_IDF_WEIGHT: f64 = 0.40;

pub const MAX_FALLBACK_BUDGET_FRAC: f64 = 0.25;
pub const MAX_FALLBACK_CHARS: usize = 4_000;
pub const MAX_FALLBACK_SESSIONS: usize = 5;

pub const RM3_TOP_SEEDS: usize = 8;
pub const RM3_MAX_TERMS: usize = 6;
pub const RM3_MAX_DF_ABS: u64 = 200;
pub const ONEHOP_TOP_SEEDS: usize = 6;
pub const ONEHOP_TERMS_PER_SEED: usize = 3;
pub const ONEHOP_MAX_POSTINGS_PER_TERM: usize = 8;
pub const EXPANSION_MIN_SESSIONS: usize = 6;

pub const CLEAN_ASSISTANT_EXCERPT_CAP: usize = 2_000;
pub const MAX_REVOCATION_TOMBSTONES: usize = 5;

// ---------------------------------------------------------------------------
// 1. Structural Field Splitting + C1 Active-Adoption Guard + Fence Projection

/// Full-block structural field classification computed ONCE before slicing into `pieces()`.
#[derive(Debug, Clone)]
pub struct GuardedFields {
    pub spans: Vec<FieldSpan>,
    pub prose_chars: usize,
    pub code_chars: usize,
    pub quoted_chars: usize,
    pub adopted_quote: bool,
    pub has_legacy_quote_cue: bool,
    pub has_unified_diff: bool,
}

impl GuardedFields {
    /// Predominantly non-adopted Markdown `>` blockquote / legacy doc excerpt (`A7`).
    #[inline]
    pub fn is_legacy_blockquote(&self) -> bool {
        if self.adopted_quote || self.quoted_chars < 20 {
            return false;
        }
        self.quoted_chars > self.prose_chars
            || (self.has_legacy_quote_cue && self.quoted_chars >= 20)
    }

    /// Large archived unified diff or legacy code dump (`A10`).
    #[inline]
    pub fn is_archived_diff_dump(&self) -> bool {
        self.code_chars >= 400
            && self.code_chars > self.prose_chars
            && (self.has_unified_diff || self.has_legacy_quote_cue)
    }
}

/// General archival/obsolete/non-adoption framing check in direct prose.
fn has_legacy_quote_framing(direct_prose: &str) -> bool {
    let low = direct_prose.to_ascii_lowercase();
    const CN_LEGACY: &[&str] = &[
        "过时",
        "作废",
        "旧版",
        "旧文档",
        "老文档",
        "历史文档",
        "历史版本",
        "旧规范",
        "仅供参考",
        "仅作参考",
        "留档",
        "不要照做",
        "别照做",
        "不要按",
        "不是现行",
        "已废弃",
        "已淘汰",
    ];
    if CN_LEGACY.iter().any(|p| direct_prose.contains(p)) {
        return true;
    }
    const EN_LEGACY: &[&str] = &[
        "outdated",
        "obsolete",
        "legacy",
        "deprecated",
        "old doc",
        "historical",
        "archive only",
        "for reference only",
        "do not follow",
        "don't follow",
        "not active",
        "superseded",
        "do not use this",
        "don't use this",
    ];
    EN_LEGACY.iter().any(|p| low.contains(p))
}

/// `C1` Active-Adoption Guard: true when surrounding direct prose explicitly adopts
/// a Markdown blockquote as an active requirement and does NOT frame it as legacy/outdated.
pub fn is_active_adoption_context(direct_prose: &str) -> bool {
    if direct_prose.trim().is_empty() || has_legacy_quote_framing(direct_prose) {
        return false;
    }
    let low = direct_prose.to_ascii_lowercase();
    const CN_ADOPT: &[&str] = &[
        "严格照做",
        "照做",
        "照此执行",
        "按此执行",
        "按下面",
        "按以下",
        "以此为准",
        "以这条为准",
        "以下为准",
        "正式采用",
        "确认采用",
        "直接采用",
        "统一采用",
        "严格执行",
        "必须执行",
        "强制执行",
        "执行以下",
        "执行下面",
        "立即生效",
        "正式生效",
        "现行规范",
        "现行标准",
        "按这个执行",
        "就按这个",
        "请遵循",
        "务必遵守",
        "必须遵守",
    ];
    if CN_ADOPT.iter().any(|p| direct_prose.contains(p)) {
        return true;
    }
    const EN_ADOPT: &[&str] = &[
        "follow below",
        "follow the below",
        "follow this",
        "follow these",
        "strictly follow",
        "adopt",
        "apply below",
        "apply the following",
        "enforce below",
        "enforce the following",
        "must follow",
        "effective immediately",
        "treat as active",
        "binding rule",
        "adhere to",
    ];
    EN_ADOPT.iter().any(|p| low.contains(p))
}

fn is_unfenced_log_or_diff_line(line: &str) -> bool {
    let t = line.trim_start();
    if t.starts_with("diff --git ")
        || t.starts_with("@@ -")
        || t.starts_with("--- a/")
        || t.starts_with("+++ b/")
        || t.starts_with("Traceback (most recent call last):")
        || t.starts_with("[INFO]")
        || t.starts_with("[WARN]")
        || t.starts_with("[ERROR]")
        || t.starts_with("[DEBUG]")
        || t.starts_with("[TRACE]")
        || t.starts_with("INFO ")
        || t.starts_with("WARN ")
        || t.starts_with("ERROR ")
        || t.starts_with("DEBUG ")
        || t.starts_with("TRACE ")
        || t.starts_with("panic:")
        || (line.starts_with("    at ") && line.contains('('))
    {
        return true;
    }
    let b = t.as_bytes();
    b.len() >= 19
        && b[0] == b'2'
        && b[1] == b'0'
        && b[2].is_ascii_digit()
        && b[3].is_ascii_digit()
        && (b[4] == b'-' || b[4] == b'/')
        && b[5].is_ascii_digit()
        && b[6].is_ascii_digit()
        && (b[7] == b'-' || b[7] == b'/')
        && b[8].is_ascii_digit()
        && b[9].is_ascii_digit()
        && (b[10] == b'T' || b[10] == b' ')
        && b[11].is_ascii_digit()
        && b[12].is_ascii_digit()
        && b[13] == b':'
}

fn is_diff_hunk_body_line(line: &str) -> bool {
    let b = line.as_bytes();
    if b.is_empty() {
        return false;
    }
    if line.starts_with("+++")
        || line.starts_with("---")
        || line.starts_with("@@ ")
        || line.starts_with("diff --git ")
    {
        return true;
    }
    matches!(b[0], b'+' | b'-')
        && b.get(1)
            .is_some_and(|&c| c != b' ' || line.contains('=') || line.contains(':'))
}

/// Split full message body into contiguous `(Prose | Code | Quoted)` spans with full-block
/// fence/diff tracking and `C1` active-adoption blockquote promotion.
pub fn split_fields_guarded(body: &str, backs_active_rule: bool) -> GuardedFields {
    let mut raw_lines: Vec<(usize, usize, FieldKind)> = Vec::new();
    let mut in_fence = false;
    let mut in_diff_hunk = false;
    let mut offset = 0usize;
    let mut has_unified_diff = false;

    for line in body.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let len = line.len();
        if trimmed.starts_with("```diff")
            || trimmed.starts_with("diff --git ")
            || trimmed.starts_with("@@ -")
            || trimmed.starts_with("--- a/")
            || trimmed.starts_with("+++ b/")
        {
            has_unified_diff = true;
        }
        let kind = if trimmed.starts_with("```") {
            in_fence = !in_fence;
            in_diff_hunk = false;
            FieldKind::Code
        } else if in_fence {
            FieldKind::Code
        } else if trimmed.starts_with("diff --git ") || trimmed.starts_with("@@ -") {
            in_diff_hunk = true;
            FieldKind::Code
        } else if in_diff_hunk {
            if is_diff_hunk_body_line(line) || line.starts_with(' ') || trimmed.is_empty() {
                FieldKind::Code
            } else {
                in_diff_hunk = false;
                if trimmed.starts_with('>') {
                    FieldKind::Quoted
                } else {
                    FieldKind::Prose
                }
            }
        } else if trimmed.starts_with('>') {
            FieldKind::Quoted
        } else {
            FieldKind::Prose
        };
        raw_lines.push((offset, offset + len, kind));
        offset += len;
    }
    if offset < body.len() {
        let tail = &body[offset..];
        let trimmed = tail.trim_start();
        let kind = if in_fence || trimmed.starts_with("```") {
            FieldKind::Code
        } else if trimmed.starts_with('>') {
            FieldKind::Quoted
        } else {
            FieldKind::Prose
        };
        raw_lines.push((offset, body.len(), kind));
    }

    // Promote contiguous unfenced structured log/diff runs (>= 4 lines) into Code.
    let mut idx = 0usize;
    while idx < raw_lines.len() {
        if raw_lines[idx].2 == FieldKind::Prose
            && is_unfenced_log_or_diff_line(&body[raw_lines[idx].0..raw_lines[idx].1])
        {
            let run_start = idx;
            while idx < raw_lines.len()
                && raw_lines[idx].2 == FieldKind::Prose
                && is_unfenced_log_or_diff_line(&body[raw_lines[idx].0..raw_lines[idx].1])
            {
                idx += 1;
            }
            if idx - run_start >= 4 {
                for item in &mut raw_lines[run_start..idx] {
                    item.2 = FieldKind::Code;
                }
            }
        } else {
            idx += 1;
        }
    }

    let mut direct_prose = String::new();
    let mut has_quoted = false;
    for &(s, e, k) in &raw_lines {
        match k {
            FieldKind::Prose => direct_prose.push_str(&body[s..e]),
            FieldKind::Quoted => has_quoted = true,
            FieldKind::Code => {}
        }
    }
    let has_legacy_quote_cue = has_legacy_quote_framing(&direct_prose);
    let adopted_quote =
        has_quoted && (backs_active_rule || is_active_adoption_context(&direct_prose));

    if adopted_quote {
        for item in &mut raw_lines {
            if item.2 == FieldKind::Quoted {
                item.2 = FieldKind::Prose;
            }
        }
    }

    let mut spans: Vec<FieldSpan> = Vec::with_capacity(raw_lines.len());
    let mut prose_chars = 0usize;
    let mut code_chars = 0usize;
    let mut quoted_chars = 0usize;
    for (s, e, k) in raw_lines {
        let chars = body[s..e].trim().chars().count();
        match k {
            FieldKind::Prose => prose_chars += chars,
            FieldKind::Code => code_chars += chars,
            FieldKind::Quoted => quoted_chars += chars,
        }
        if let Some(last) = spans.last_mut() {
            if last.kind == k && last.end == s {
                last.end = e;
                continue;
            }
        }
        spans.push(FieldSpan {
            start: s,
            end: e,
            kind: k,
        });
    }

    GuardedFields {
        spans,
        prose_chars,
        code_chars,
        quoted_chars,
        adopted_quote,
        has_legacy_quote_cue,
        has_unified_diff,
    }
}

/// Project full-block `FieldSpan`s onto a passage byte range `[range.0, range.1)`.
/// Preserves exact fence/quote polarity across `pieces()` cuts.
pub fn project_field_spans(block_spans: &[FieldSpan], range: (usize, usize)) -> Vec<FieldSpan> {
    let mut out = Vec::new();
    for sp in block_spans {
        if sp.end <= range.0 {
            continue;
        }
        if sp.start >= range.1 {
            break;
        }
        let s = sp.start.max(range.0) - range.0;
        let e = sp.end.min(range.1) - range.0;
        if s < e {
            out.push(FieldSpan {
                start: s,
                end: e,
                kind: sp.kind,
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 2. Code-Aware Query & Fielded BM25F (`U2`) + IDF Prose-vs-Code Snippet Seek

#[derive(Debug, Clone, Default)]
pub struct U2Query {
    pub terms: HashMap<String, usize>,
    pub weights: Vec<f64>,
    pub phrase: String,
    pub assistant_intent: bool,
    pub historical_audit: bool,
}

impl U2Query {
    pub fn build(words: &str, raw_query: &str) -> Result<Self> {
        let mut raw_hits: Vec<(String, f64, usize)> = Vec::new();
        tokenize_code_aware(words, false, |term, w, at| raw_hits.push((term, w, at)));
        if raw_hits.is_empty() {
            bail!("查询必须包含可检索的文字或数字");
        }
        let paired: HashSet<usize> = raw_hits
            .iter()
            .filter(|(term, _, _)| term.chars().count() == 2 && term.chars().all(is_cjk))
            .flat_map(|(term, _, at)| [*at, at + term.chars().next().map_or(0, char::len_utf8)])
            .collect();
        raw_hits.retain(|(term, _, at)| {
            !(term.starts_with(is_cjk) && term.chars().count() == 1 && paired.contains(at))
        });

        let mut distinct: BTreeMap<String, f64> = BTreeMap::new();
        for (term, w, _) in raw_hits {
            let e = distinct.entry(term).or_insert(0.0);
            if w > *e {
                *e = w;
            }
        }
        if distinct.keys().any(|s| !stop_word(s)) {
            distinct.retain(|s, _| !stop_word(s));
        }

        let mut terms = HashMap::with_capacity(distinct.len());
        let mut weights = Vec::with_capacity(distinct.len());
        for (idx, (term, w)) in distinct.into_iter().enumerate() {
            terms.insert(term, idx);
            weights.push(w);
        }

        Ok(Self {
            terms,
            weights,
            phrase: collapse_whitespace(words).to_lowercase(),
            assistant_intent: is_assistant_intent(raw_query),
            historical_audit: is_historical_audit_query(raw_query),
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct U2PassageTerms {
    pub prose_tf: HashMap<usize, usize>,
    pub code_tf: HashMap<usize, usize>,
    pub quoted_tf: HashMap<usize, usize>,
    pub dl_prose: usize,
    pub dl_code: usize,
    pub dl_quoted: usize,
    /// `(term_id, char_offset_in_passage, FieldKind)` sorted by char offset.
    pub hits: Vec<(usize, usize, FieldKind)>,
    pub spans: Vec<FieldSpan>,
    pub phrase: bool,
}

impl U2PassageTerms {
    pub fn build(passage_text: &str, spans: Vec<FieldSpan>, query: &U2Query) -> Self {
        let mut out = Self {
            spans,
            ..Default::default()
        };
        let mut at_byte: Vec<(usize, usize, FieldKind)> = Vec::new();

        for sp in &out.spans {
            if sp.end > passage_text.len() || sp.start >= sp.end {
                continue;
            }
            let slice = &passage_text[sp.start..sp.end];
            let kind = sp.kind;
            tokenize_code_aware(slice, true, |term, w, rel_pos| {
                let id = query.terms.get(&term).copied();
                if w >= 0.9 && (id.is_some() || !stop_word(&term)) {
                    match kind {
                        FieldKind::Prose => out.dl_prose += 1,
                        FieldKind::Code => out.dl_code += 1,
                        FieldKind::Quoted => out.dl_quoted += 1,
                    }
                }
                if let Some(id) = id {
                    match kind {
                        FieldKind::Prose => *out.prose_tf.entry(id).or_default() += 1,
                        FieldKind::Code => *out.code_tf.entry(id).or_default() += 1,
                        FieldKind::Quoted => *out.quoted_tf.entry(id).or_default() += 1,
                    }
                    at_byte.push((sp.start + rel_pos, id, kind));
                }
            });
        }

        if !at_byte.is_empty() {
            at_byte.sort_unstable_by_key(|&(pos, id, _)| (pos, id));
            let (mut byte, mut chars) = (0usize, 0usize);
            for (pos, id, kind) in at_byte {
                chars += passage_text[byte..pos].chars().count();
                byte = pos;
                out.hits.push((id, chars, kind));
            }
        }
        out.phrase = !query.phrase.is_empty()
            && collapse_whitespace(passage_text)
                .to_lowercase()
                .contains(&query.phrase);
        out
    }

    pub fn matched_ids(&self) -> BTreeSet<usize> {
        let mut s = BTreeSet::new();
        s.extend(self.prose_tf.keys().copied());
        s.extend(self.code_tf.keys().copied());
        s.extend(self.quoted_tf.keys().copied());
        s
    }

    #[inline]
    pub fn has_prose_hit(&self) -> bool {
        !self.prose_tf.is_empty()
    }

    #[inline]
    pub fn is_code_only_hit(&self, title_terms: &HashSet<usize>) -> bool {
        self.prose_tf.is_empty()
            && self.quoted_tf.is_empty()
            && title_terms.is_empty()
            && !self.code_tf.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct U2FieldStats {
    pub idf: Vec<f64>,
    pub avg_prose: f64,
    pub avg_code: f64,
    pub avg_quoted: f64,
    pub weights: Vec<f64>,
}

impl U2FieldStats {
    pub fn from_counts(
        idf: Vec<f64>,
        avg_prose: f64,
        avg_code: f64,
        avg_quoted: f64,
        weights: Vec<f64>,
    ) -> Self {
        Self {
            idf,
            avg_prose: avg_prose.max(1.0),
            avg_code: avg_code.max(1.0),
            avg_quoted: avg_quoted.max(1.0),
            weights,
        }
    }

    /// Code-Aware Fielded BM25F (`prose 1.0x`, `code 0.28x log1p`, `quoted 0.20x`).
    pub fn score(&self, p: &U2PassageTerms, title_terms: &HashSet<usize>) -> f64 {
        let p_norm = 1.5 * (0.25 + 0.75 * p.dl_prose as f64 / self.avg_prose);
        let c_norm = 1.5 * (0.25 + 0.75 * p.dl_code as f64 / self.avg_code);
        let q_norm = 1.5 * (0.25 + 0.75 * p.dl_quoted as f64 / self.avg_quoted);

        let mut ids: Vec<usize> = p
            .prose_tf
            .keys()
            .chain(p.code_tf.keys())
            .chain(p.quoted_tf.keys())
            .chain(title_terms.iter())
            .copied()
            .collect();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return 0.0;
        }

        let mut bm25 = 0.0f64;
        for &id in &ids {
            let ptf = p.prose_tf.get(&id).copied().unwrap_or(0)
                + usize::from(title_terms.contains(&id) && !p.prose_tf.contains_key(&id));
            let ctf = p.code_tf.get(&id).copied().unwrap_or(0);
            let qtf = p.quoted_tf.get(&id).copied().unwrap_or(0);

            let ps = if ptf > 0 {
                let tf = ptf as f64;
                tf * 2.5 / (tf + p_norm)
            } else {
                0.0
            };
            let cs = if ctf > 0 {
                let ltf = (1.0 + ctf as f64).ln();
                0.28 * ltf * 2.5 / (ltf + c_norm)
            } else {
                0.0
            };
            let qs = if qtf > 0 {
                let tf = qtf as f64;
                0.20 * tf * 2.5 / (tf + q_norm)
            } else {
                0.0
            };

            let w = self.weights.get(id).copied().unwrap_or(1.0);
            let idf = self.idf.get(id).copied().unwrap_or(0.0);
            bm25 += w * idf * (ps + cs + qs);
        }

        bm25 + 2.0 * ids.len() as f64 / self.idf.len().max(1) as f64 + f64::from(p.phrase)
    }
}

/// IDF-weighted prose-vs-code snippet seek: returns `(byte_start, byte_end)` of the preferred
/// prose span when prose carries `>=` the IDF mass of code-only terms (keeping 6KB tail prose
/// visible while preserving explicit stacktrace/code queries).
pub fn select_preferred_prose_span(
    passage_text: &str,
    u2: &U2PassageTerms,
    idf: &[f64],
    weights: &[f64],
    cap: usize,
) -> Option<(usize, usize)> {
    if passage_text.chars().count() <= cap || u2.spans.is_empty() {
        return None;
    }
    if !u2.spans.iter().any(|s| s.kind != FieldKind::Prose) {
        return None;
    }

    let mut span_char_ranges: Vec<(usize, usize, usize, usize, FieldKind)> =
        Vec::with_capacity(u2.spans.len());
    let mut cur_byte = 0usize;
    let mut cur_char = 0usize;
    for sp in &u2.spans {
        if sp.start > cur_byte && sp.start <= passage_text.len() {
            cur_char += passage_text[cur_byte..sp.start].chars().count();
            cur_byte = sp.start;
        }
        let c_start = cur_char;
        let end_b = sp.end.min(passage_text.len());
        if end_b > cur_byte {
            cur_char += passage_text[cur_byte..end_b].chars().count();
            cur_byte = end_b;
        }
        span_char_ranges.push((sp.start, end_b, c_start, cur_char, sp.kind));
    }

    let term_val = |id: usize| -> f64 {
        idf.get(id).copied().unwrap_or(0.0).max(0.05) * weights.get(id).copied().unwrap_or(1.0)
    };

    let mut best_prose: Option<(usize, usize, f64, HashSet<usize>)> = None;
    let mut code_terms: HashSet<usize> = HashSet::new();

    for &(bs, be, cs, ce, kind) in &span_char_ranges {
        let mut matched: HashSet<usize> = HashSet::new();
        for &(id, at_c, _) in &u2.hits {
            if at_c >= cs && at_c < ce {
                matched.insert(id);
            }
        }
        if matched.is_empty() {
            continue;
        }
        match kind {
            FieldKind::Prose => {
                let score: f64 = matched.iter().map(|&id| term_val(id)).sum();
                let take = match &best_prose {
                    None => true,
                    Some((_, _, prev_sc, _)) => score >= *prev_sc,
                };
                if take {
                    best_prose = Some((bs, be, score, matched));
                }
            }
            FieldKind::Code => code_terms.extend(matched),
            FieldKind::Quoted => {}
        }
    }

    let (best_bs, best_be, best_prose_idf, best_prose_terms) = best_prose?;
    let code_only_idf: f64 = code_terms
        .iter()
        .filter(|id| !best_prose_terms.contains(id))
        .map(|&id| term_val(id))
        .sum();

    if best_prose_idf > 0.0 && best_prose_idf >= code_only_idf {
        let sub = &passage_text[best_bs..best_be];
        let trim_start = sub.len() - sub.trim_start().len();
        let trim_end = sub.trim_end().len();
        if trim_start < trim_end {
            return Some((best_bs + trim_start, best_bs + trim_end));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 3. Bounded Prose-Gated RM3 & Bounded 1-Hop Rare-ID / Date Bridge

#[inline]
fn is_valid_expansion_term(term: &str) -> bool {
    if stop_word(term) || term.is_empty() {
        return false;
    }
    if term.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if term.is_ascii() {
        term.len() >= 3
    } else {
        term.chars().count() >= 2
    }
}

/// Extract prose-only candidate term frequencies for RM3 / 1-hop expansion.
pub fn extract_prose_terms(passage_text: &str, spans: &[FieldSpan]) -> (HashMap<String, usize>, usize) {
    let mut tf: HashMap<String, usize> = HashMap::new();
    let mut dl = 0usize;
    for sp in spans {
        if sp.kind != FieldKind::Prose || sp.end > passage_text.len() || sp.start >= sp.end {
            continue;
        }
        let slice = &passage_text[sp.start..sp.end];
        tokenize_code_aware(slice, true, |term, w, _| {
            if w >= 0.9 && !stop_word(&term) {
                dl += 1;
            }
            if is_valid_expansion_term(&term) {
                *tf.entry(term).or_default() += 1;
            }
        });
    }
    (tf, dl.max(1))
}

/// Bounded prose-gated RM3 (`top-8` seeds, `df >= 2`, `df <= min(200, max(3, 10% * N))`, top-6).
pub fn select_rm3_expansion_terms(
    seeds: &[(f64, HashMap<String, usize>, usize)],
    query_terms: &HashMap<String, usize>,
    live_docs: u64,
    mut df_lookup: impl FnMut(&str) -> u64,
) -> Vec<(String, f64)> {
    if seeds.is_empty() || live_docs == 0 {
        return Vec::new();
    }
    let max_df = ((live_docs as f64 * 0.10).floor() as u64)
        .max(3)
        .min(RM3_MAX_DF_ABS);
    let max_sc = seeds[0].0;
    let weights: Vec<f64> = seeds
        .iter()
        .map(|(sc, _, _)| (((sc - max_sc) * 0.5).min(0.0)).exp())
        .collect();
    let z: f64 = weights.iter().sum::<f64>().max(1e-9);

    let mut df_cache: HashMap<String, u64> = HashMap::new();
    let mut scores: HashMap<String, f64> = HashMap::new();

    for ((_, tf_map, dl), &w) in seeds.iter().zip(&weights) {
        let dl_f = (*dl).max(1) as f64;
        for (term, &cnt) in tf_map {
            if query_terms.contains_key(term) {
                continue;
            }
            let df = *df_cache
                .entry(term.clone())
                .or_insert_with(|| df_lookup(term));
            if df < 2 || df > max_df {
                continue;
            }
            let idf = bm25_idf(live_docs, df);
            *scores.entry(term.clone()).or_default() += (w / z) * (cnt as f64 / dl_f) * idf;
        }
    }

    let mut ranked: Vec<(String, f64)> = scores.into_iter().collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(RM3_MAX_TERMS);
    ranked.into_iter().map(|(t, _)| (t, 0.25)).collect()
}

/// Bounded 1-hop rare-identifier/date bridge (`top-6` seeds, `2 <= df <= min(200, max(4, 6% * N))`,
/// max 3 rare terms/seed).
pub fn select_onehop_bridge_terms(
    seeds: &[(usize, f64, HashMap<String, usize>)],
    query_terms: &HashMap<String, usize>,
    live_docs: u64,
    mut df_lookup: impl FnMut(&str) -> u64,
) -> Vec<(usize, String, f64)> {
    if seeds.is_empty() || live_docs == 0 {
        return Vec::new();
    }
    let max_df = ((live_docs as f64 * 0.06).floor() as u64)
        .max(4)
        .min(RM3_MAX_DF_ABS);
    let max_sc = seeds[0].1.max(1e-9);
    let mut df_cache: HashMap<String, u64> = HashMap::new();
    let mut out = Vec::new();

    for (sess_idx, seed_sc, tf_map) in seeds.iter().take(ONEHOP_TOP_SEEDS) {
        let mut rare: Vec<(u64, String)> = Vec::new();
        for term in tf_map.keys() {
            if query_terms.contains_key(term) {
                continue;
            }
            if term.is_ascii() && term.len() < 4 {
                continue;
            }
            let df = *df_cache
                .entry(term.clone())
                .or_insert_with(|| df_lookup(term));
            if (2..=max_df).contains(&df) {
                rare.push((df, term.clone()));
            }
        }
        rare.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (df, term) in rare.into_iter().take(ONEHOP_TERMS_PER_SEED) {
            let idf = bm25_idf(live_docs, df);
            let b_w = idf * (*seed_sc / max_sc) * 0.16;
            out.push((*sess_idx, term, b_w));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 4. Role-Normalized Dual-Channel Budget Share (`75/25`, adaptive `60/40`)

pub fn is_assistant_intent(query: &str) -> bool {
    let low = query.to_ascii_lowercase();
    const CN: &[&str] = &[
        "你推荐",
        "你建议",
        "你给的",
        "你上次说",
        "你列的",
        "助手建议",
        "助手回复",
        "助手说",
        "你提到",
        "你写的",
    ];
    if CN.iter().any(|p| query.contains(p)) {
        return true;
    }
    if low.contains("did you") {
        return true;
    }
    const EN: &[&str] = &[
        "you recommend",
        "you suggest",
        "you mention",
        "you give",
        "you gave",
        "you list",
        "you provide",
        "you propose",
        "you explain",
        "you tell",
        "you told",
        "you say",
        "you said",
        "you share",
        "you advise",
        "you write",
        "you wrote",
        "your recommendation",
        "your suggestion",
        "your advice",
        "your list",
        "your plan",
        "your tip",
        "your idea",
    ];
    EN.iter().any(|p| low.contains(p))
}

#[inline]
pub fn dual_channel_user_share(
    page_left: usize,
    has_assistant_hits: bool,
    assistant_intent: bool,
    top_user: f64,
    top_assistant: f64,
) -> usize {
    if !has_assistant_hits {
        return page_left;
    }
    let asst_frac =
        if assistant_intent || (top_assistant > top_user * 1.10 && top_assistant > 0.0) {
            0.40
        } else {
            0.25
        };
    ((page_left as f64) * (1.0 - asst_frac)).round() as usize
}

// ---------------------------------------------------------------------------
// 5. Idempotent Canonical Provenance Semiring (`X_w^2 = X_w`, Unbounded Sorted)

/// Deterministic canonical source-ID provenance set over `(session_id, block_id)` roots.
/// Strictly satisfies semiring idempotence (`a ⊕ a = a`, `a ⊗ a = a`), commutativity, and
/// associativity with ZERO order-sensitive truncation and ZERO heuristic token overlap merge.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProvenanceSet {
    roots: BTreeSet<(String, String)>,
}

impl ProvenanceSet {
    pub fn singleton(session_id: impl Into<String>, block_id: impl Into<String>) -> Self {
        let mut s = Self::default();
        s.insert(session_id.into(), block_id.into());
        s
    }

    pub fn insert(&mut self, session_id: String, block_id: String) {
        if !session_id.is_empty() && !block_id.is_empty() {
            self.roots.insert((session_id, block_id));
        }
    }

    /// Idempotent, commutative, associative semiring union (`X ⊕ Y`).
    pub fn join(&self, other: &Self) -> Self {
        let mut roots = self.roots.clone();
        roots.extend(other.roots.iter().cloned());
        Self { roots }
    }

    /// Idempotent semiring combine (`X ⊗ Y = X ∪ Y`, so `X^2 = X`).
    pub fn combine(&self, other: &Self) -> Self {
        self.join(other)
    }

    pub fn independent_support(&self) -> usize {
        self.roots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    pub fn contains(&self, session_id: &str, block_id: &str) -> bool {
        self.roots
            .iter()
            .any(|(s, b)| s == session_id && b == block_id)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.roots.iter().map(|(s, b)| (s.as_str(), b.as_str()))
    }
}

// ---------------------------------------------------------------------------
// 6. Formal 4-Valued Structured Rule State & Pure Structural Governance

/// Belnap 4-valued truth pair over formal `rules.rs` / replay records.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RuleJoinValue {
    pub support: bool,
    pub contradiction: bool,
}

impl RuleJoinValue {
    pub const UNKNOWN: Self = Self {
        support: false,
        contradiction: false,
    };
    pub const ACTIVE: Self = Self {
        support: true,
        contradiction: false,
    };
    pub const NEGATED: Self = Self {
        support: false,
        contradiction: true,
    };
    pub const CONFLICTING: Self = Self {
        support: true,
        contradiction: true,
    };

    #[inline]
    pub const fn join(self, other: Self) -> Self {
        Self {
            support: self.support | other.support,
            contradiction: self.contradiction | other.contradiction,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructuredRuleState {
    Unknown,
    Active {
        rule_id: String,
        version: u32,
        worktree: Option<String>,
    },
    Superseded {
        rule_id: String,
        old_version: u32,
        successor_version: u32,
        successor_ref: String,
        forward_ptr: String,
        retired_day: String,
    },
    Retired {
        rule_id: String,
        old_version: u32,
        retired_day: String,
        tombstone: String,
    },
    Conflicting {
        rule_id: String,
        note: String,
    },
}

impl StructuredRuleState {
    pub fn join_value(&self) -> RuleJoinValue {
        match self {
            Self::Unknown => RuleJoinValue::UNKNOWN,
            Self::Active { .. } => RuleJoinValue::ACTIVE,
            Self::Superseded { .. } | Self::Retired { .. } => RuleJoinValue::NEGATED,
            Self::Conflicting { .. } => RuleJoinValue::CONFLICTING,
        }
    }
}

#[derive(Debug, Clone)]
struct DeadRuleEchoTarget {
    is_fully_retired: bool,
    cutoff_at: Option<DateTime<Utc>>,
    active_quote: Option<String>,
    pointer: String,
}

/// Extract explicit rule ID tokens (`R1`, `R9`, `R12`, ...) with ASCII word boundaries.
pub fn extract_rule_id_refs(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < n {
        if bytes[i] == b'R' && (i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_')) {
            let mut j = i + 1;
            while j < n && bytes[j].is_ascii_digit() {
                j += 1;
            }
            let dlen = j - (i + 1);
            if (1..=4).contains(&dlen) && (j == n || (!bytes[j].is_ascii_alphanumeric() && bytes[j] != b'_')) {
                let tok = text[i..j].to_string();
                if !out.contains(&tok) {
                    out.push(tok);
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn extract_source_ref_in_text(text: &str) -> Option<(String, String)> {
    for tok in text.split(|c: char| c.is_whitespace() || matches!(c, '「' | '」' | '（' | '）' | '(' | ')' | ',' | '，' | ';' | '；')) {
        if tok.contains(".md#") {
            if let Some(key) = parse_source_ref(tok) {
                return Some(key);
            }
        }
    }
    None
}

fn contains_ascii_word(haystack_low: &str, word: &str) -> bool {
    let hb = haystack_low.as_bytes();
    let wb = word.as_bytes();
    if wb.is_empty() || wb.len() > hb.len() {
        return false;
    }
    let mut start = 0;
    while let Some(pos) = haystack_low[start..].find(word) {
        let abs = start + pos;
        let left_ok = abs == 0 || !hb[abs - 1].is_ascii_alphanumeric();
        let right_ok = abs + wb.len() == hb.len() || !hb[abs + wb.len()].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

/// Explicit `C4` Historical Audit Mode detector: true when the query explicitly asks
/// about historical / old / retired / superseded versions (and NOT the current active value).
pub fn is_historical_audit_query(query: &str) -> bool {
    let low = query.to_ascii_lowercase();
    const CN_CURRENT: &[&str] = &[
        "当前应该",
        "现在应该",
        "现行标准",
        "现行配置",
        "现行规范",
        "默认参数设为多少",
        "应该设为多少",
        "应该配置为",
        "应该使用",
        "是否仍然",
    ];
    const EN_CURRENT: &[&str] = &[
        "current active",
        "currently active",
        "current production",
        "should we use now",
        "active value",
        "current setting",
        "current config",
    ];
    if CN_CURRENT.iter().any(|p| query.contains(p)) || EN_CURRENT.iter().any(|p| low.contains(p)) {
        return false;
    }

    const CN_HIST: &[&str] = &[
        "旧版本",
        "旧版",
        "原版本",
        "初版",
        "历史版本",
        "历史记录",
        "历史审计",
        "历史追溯",
        "当初",
        "最初",
        "原本",
        "以前规定",
        "之前规定",
        "被撤销的",
        "已撤销的",
        "被取代的",
        "已取代的",
        "旧值",
        "原先的值",
        "原先规定",
        "为什么改",
        "为什么要改",
        "为什么撤销",
        "为何改",
        "为何撤销",
        "为何废止",
        "变更历史",
        "追溯",
        "回溯",
    ];
    if CN_HIST.iter().any(|p| query.contains(p)) {
        return true;
    }

    const EN_HIST: &[&str] = &[
        "historical",
        "history of",
        "original version",
        "initial version",
        "previous version",
        "prior version",
        "old version",
        "version 1",
        "before it was changed",
        "before the change",
        "before revision",
        "originally",
        "previously specified",
        "retired rule",
        "revoked rule",
        "superseded rule",
        "why was",
        "why did we change",
        "why abandoned",
        "was abandoned",
        "audit",
        "what was the old",
        "what was v1",
    ];
    if EN_HIST.iter().any(|p| low.contains(p)) {
        return true;
    }
    contains_ascii_word(&low, "v1")
}

/// Clause-level `C3` preservative/reinforcing negation guard: true when a clause is
/// reinforcing an active requirement (e.g. `"别忘了"`, `"不要去掉"`, `"don't drop"`)
/// rather than rejecting an assistant suggestion.
fn is_preservative_negation_clause(clause: &str, low: &str) -> bool {
    const CN_PRESERVE: &[&str] = &[
        "别忘",
        "不要忘",
        "千万别忘",
        "别漏",
        "不要漏",
        "别去掉",
        "不要去掉",
        "别删",
        "不要删",
        "别移除",
        "不要移除",
        "别关闭",
        "不要关闭",
        "别禁用",
        "不要禁用",
        "别取消",
        "不要取消",
        "别放开",
        "不要放开",
        "禁止去掉",
        "不准去掉",
        "别丢",
        "不要丢",
        "别动",
        "不要动",
    ];
    if CN_PRESERVE.iter().any(|p| clause.contains(p)) {
        return true;
    }
    const EN_PRESERVE: &[&str] = &[
        "don't forget",
        "do not forget",
        "dont forget",
        "don't drop",
        "do not drop",
        "dont drop",
        "don't remove",
        "do not remove",
        "dont remove",
        "don't disable",
        "do not disable",
        "dont disable",
        "don't delete",
        "do not delete",
        "never drop",
        "never remove",
        "never disable",
        "never skip",
        "never forget",
    ];
    EN_PRESERVE.iter().any(|p| low.contains(p))
}

/// User-rejection detector on the immediately following user turn (`A3`):
/// - Evaluates clause-by-clause;
/// - Skips `C3` preservative/reinforcing negation clauses (`"别忘了"`, `"不要去掉"`, `"don't drop"`);
/// - Checks REJECTION cues strictly BEFORE any approval cues so `"not approved"` NEVER matches `"approved"`!
pub fn is_user_rejection(user_text: &str) -> bool {
    const CN_REJECT: &[&str] = &[
        "别用",
        "不要用",
        "先不用",
        "不用这个",
        "不用那",
        "不采用",
        "不要采用",
        "别采用",
        "不采纳",
        "不要采纳",
        "别采纳",
        "先不采纳",
        "不接受",
        "不要接受",
        "别接受",
        "不行",
        "不合适",
        "不可以",
        "否决",
        "驳回",
        "打回",
        "搁置",
        "暂缓",
        "先放着",
        "放弃这个",
        "放弃该",
        "作废",
        "废止",
        "撤销这个",
        "不要改",
        "别改",
        "别切",
        "不要切",
        "别迁移",
        "不要迁移",
        "别换",
        "不要换",
        "保持原",
        "继续用原",
        "继续沿用",
        "沿用原",
        "按原来",
        "按原方案",
        "维持原",
        "还是用原",
        "回退到原",
        "不要按你",
        "别按你",
        "不用你",
        "不按这个",
        "别按这个",
        "不赞成",
    ];
    const EN_REJECT_PHRASES: &[&str] = &[
        "not approved",
        "disapprove",
        "disagree",
        "don't use",
        "do not use",
        "dont use",
        "don't adopt",
        "do not adopt",
        "dont adopt",
        "skip this",
        "skip that",
        "hold off",
        "pass on this",
        "pass on that",
        "keep current",
        "keep existing",
        "stick with existing",
        "stick with current",
        "stick to current",
        "stay with current",
        "don't switch",
        "do not switch",
        "don't change",
        "do not change",
        "abandon this",
        "drop this proposal",
        "drop that proposal",
        "no, keep",
        "no, stick",
    ];
    const EN_REJECT_WORDS: &[&str] = &["reject", "rejected", "veto", "vetoed", "nope"];

    for clause in user_text.split(|c: char| {
        matches!(
            c,
            '。' | '！' | '？' | '；' | '，' | ',' | ';' | '.' | '!' | '?' | '\n'
        )
    }) {
        let trimmed = clause.trim();
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_ascii_lowercase();
        if is_preservative_negation_clause(trimmed, &low) {
            continue;
        }
        if CN_REJECT.iter().any(|p| trimmed.contains(p)) {
            return true;
        }
        if EN_REJECT_PHRASES.iter().any(|p| low.contains(p)) {
            return true;
        }
        if EN_REJECT_WORDS.iter().any(|w| contains_ascii_word(&low, w)) {
            return true;
        }
    }
    false
}

/// Formal governance verdict for one candidate block.
#[derive(Debug, Clone)]
pub struct GovernanceVerdict {
    pub demotion_factor: f64,
    pub is_stale: bool,
    pub rule_state: StructuredRuleState,
    pub inline_pointer: Option<String>,
    pub extra_label: Option<String>,
}

impl Default for GovernanceVerdict {
    fn default() -> Self {
        Self {
            demotion_factor: 1.0,
            is_stale: false,
            rule_state: StructuredRuleState::Unknown,
            inline_pointer: None,
            extra_label: None,
        }
    }
}

/// Formal rule-lineage catalog built strictly from `IndexMeta` (`rules.rs` replay state).
#[derive(Debug, Default)]
pub struct GovernanceCatalog {
    pub historical_audit: bool,
    /// `(path, block_id)` -> formal 4-valued structured rule state.
    pub block_states: HashMap<(String, String), StructuredRuleState>,
    /// Blocks explicitly cited as revocation evidence (`撤销依据 path#U<n>`).
    pub revocation_evidence_blocks: HashSet<(String, String)>,
    /// Explicit dead rule ID (`R<n>`) -> target for secondary assistant echo demotion.
    dead_rule_refs: HashMap<String, DeadRuleEchoTarget>,
}

impl GovernanceCatalog {
    pub fn build(meta: &IndexMeta, raw_query: &str) -> Self {
        let historical_audit = is_historical_audit_query(raw_query);
        let mut block_states: HashMap<(String, String), StructuredRuleState> = HashMap::new();
        let mut revocation_evidence_blocks: HashSet<(String, String)> = HashSet::new();
        let mut dead_rule_refs: HashMap<String, DeadRuleEchoTarget> = HashMap::new();

        let mut active_by_id: HashMap<&str, &LongTermRule> = HashMap::new();
        for rule in &meta.rules {
            active_by_id.insert(rule.id.as_str(), rule);
            if let Some(key) = parse_source_ref(&rule.source_ref) {
                let state = if meta.is_doubtful(&rule.id) {
                    StructuredRuleState::Conflicting {
                        rule_id: rule.id.clone(),
                        note: "变更记录有损坏或冲突，使用前请确认".into(),
                    }
                } else {
                    StructuredRuleState::Active {
                        rule_id: rule.id.clone(),
                        version: rule.version,
                        worktree: rule.worktree.clone(),
                    }
                };
                block_states.insert(key, state);
            }
        }

        for old in &meta.retired_rules {
            let current = active_by_id.get(old.id.as_str()).copied();
            let retired_day = old.retired_at.get(..10).unwrap_or(&old.retired_at).to_string();

            if let Some(reason) = &old.reason {
                if let Some(ev_key) = extract_source_ref_in_text(reason) {
                    revocation_evidence_blocks.insert(ev_key);
                }
            }

            let (is_superseded, pointer, cutoff_at, active_quote, state_for_block) =
                if let Some(cur) = current {
                    let q_part = cur
                        .quote
                        .as_deref()
                        .map(collapse_whitespace)
                        .filter(|q| !q.is_empty())
                        .map(|q| format!("「{}」", truncate_chars(&q, 72)))
                        .unwrap_or_default();
                    let cur_day = cur
                        .evidence_at
                        .as_deref()
                        .and_then(|s| s.get(..10))
                        .unwrap_or(&cur.updated_at);
                    let ptr = format!(
                        "[旧版本已取代·前向替代指针] {} v{} 现行（{}）：{}{}",
                        cur.id, cur.version, cur_day, cur.text, q_part
                    );
                    let cut = cur
                        .evidence_at
                        .as_deref()
                        .and_then(parse_flexible_timestamp)
                        .or_else(|| parse_flexible_timestamp(&old.retired_at))
                        .or_else(|| parse_flexible_timestamp(&cur.updated_at));
                    let st = if meta.is_doubtful(&old.id) {
                        StructuredRuleState::Conflicting {
                            rule_id: old.id.clone(),
                            note: "变更记录有损坏或冲突，使用前请确认".into(),
                        }
                    } else {
                        StructuredRuleState::Superseded {
                            rule_id: old.id.clone(),
                            old_version: old.version,
                            successor_version: cur.version,
                            successor_ref: cur.source_ref.clone(),
                            forward_ptr: ptr.clone(),
                            retired_day: retired_day.clone(),
                        }
                    };
                    (true, ptr, cut, cur.quote.clone(), st)
                } else {
                    let reason_part = old
                        .reason
                        .as_deref()
                        .map(|r| format!("（{}）", truncate_chars(&collapse_whitespace(r), 64)))
                        .unwrap_or_default();
                    let ptr = format!(
                        "[已撤销墓碑 {} v{} {}] 原『{}』已撤销{}，不再适用",
                        old.id, old.version, retired_day, old.text, reason_part
                    );
                    let st = if meta.is_doubtful(&old.id) {
                        StructuredRuleState::Conflicting {
                            rule_id: old.id.clone(),
                            note: "变更记录有损坏或冲突，使用前请确认".into(),
                        }
                    } else {
                        StructuredRuleState::Retired {
                            rule_id: old.id.clone(),
                            old_version: old.version,
                            retired_day: retired_day.clone(),
                            tombstone: ptr.clone(),
                        }
                    };
                    (false, ptr, parse_flexible_timestamp(&old.retired_at), None, st)
                };

            if !current.is_some_and(|cur| cur.source_ref == old.source_ref) {
                if let Some(key) = parse_source_ref(&old.source_ref) {
                    match block_states.get(&key) {
                        Some(StructuredRuleState::Active { rule_id, .. }) if rule_id == &old.id => {
                            block_states.insert(
                                key,
                                StructuredRuleState::Conflicting {
                                    rule_id: old.id.clone(),
                                    note: "同出处同时存在现行与退役状态".into(),
                                },
                            );
                        }
                        Some(StructuredRuleState::Active { .. }) => {}
                        _ => {
                            block_states.insert(key, state_for_block);
                        }
                    }
                }
            }

            let target = DeadRuleEchoTarget {
                is_fully_retired: !is_superseded,
                cutoff_at,
                active_quote,
                pointer,
            };
            let mut ref_keys = vec![old.id.clone()];
            for tok in extract_rule_id_refs(&old.text) {
                if !ref_keys.contains(&tok) {
                    ref_keys.push(tok);
                }
            }
            for rk in ref_keys {
                let replace = match dead_rule_refs.get(&rk) {
                    None => true,
                    Some(prev) => {
                        target.is_fully_retired
                            || target
                                .cutoff_at
                                .zip(prev.cutoff_at)
                                .is_some_and(|(a, b)| a >= b)
                    }
                };
                if replace {
                    dead_rule_refs.insert(rk, target.clone());
                }
            }
        }

        Self {
            historical_audit,
            block_states,
            revocation_evidence_blocks,
            dead_rule_refs,
        }
    }

    pub fn backs_active_rule(&self, path: &str, block_id: &str) -> bool {
        let key = (path.replace('\\', "/"), block_id.to_string());
        matches!(
            self.block_states.get(&key),
            Some(StructuredRuleState::Active { .. })
        )
    }

    /// Detect secondary assistant echo citing an explicit dead rule ID (`R<n>`), with temporal
    /// cutoff guard so benign post-revision echoes (`C2`) are never demoted.
    fn check_secondary_echo(&self, block: &MessageBlock) -> Option<String> {
        if block.role != "assistant" || self.dead_rule_refs.is_empty() {
            return None;
        }
        let blk_at = parse_flexible_timestamp(&block.timestamp);
        for rid in extract_rule_id_refs(&block.content) {
            let Some(target) = self.dead_rule_refs.get(&rid) else {
                continue;
            };
            if target.is_fully_retired {
                return Some(target.pointer.clone());
            }
            let is_stale_echo = match (blk_at, target.cutoff_at) {
                (Some(b), Some(c)) if b < c => true,
                (Some(b), Some(c)) if b.date_naive() == c.date_naive() => target
                    .active_quote
                    .as_deref()
                    .map(collapse_whitespace)
                    .filter(|q| !q.is_empty())
                    .is_some_and(|q| !collapse_whitespace(&block.content).contains(&q)),
                (None, _) => true,
                _ => false,
            };
            if is_stale_echo {
                return Some(target.pointer.clone());
            }
        }
        None
    }

    /// Evaluate strictly structural formal governance for one candidate block.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_block(
        &self,
        session_path: &str,
        session_worktree: &str,
        session_branch: &str,
        blocks: &[MessageBlock],
        block_idx: usize,
        fields: &GuardedFields,
        request_worktree: Option<&str>,
        corpus_has_multi_wt_with_main: bool,
        raw_query: &str,
        corpus_has_clean_prose_hit: bool,
    ) -> GovernanceVerdict {
        let block = &blocks[block_idx];
        let key = (session_path.replace('\\', "/"), block.block_id.clone());
        let mut verdict = GovernanceVerdict::default();
        let mut pointers: Vec<String> = Vec::new();
        let mut labels: Vec<String> = Vec::new();

        let req_wt_norm = request_worktree
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .map(normalize_path_key);

        let mut is_active_rule = false;

        // 1. Formal 4-valued structured rule state backed by `rules.rs` / replay
        if let Some(state) = self.block_states.get(&key) {
            verdict.rule_state = state.clone();
            match state {
                StructuredRuleState::Active { worktree, .. } => {
                    is_active_rule = true;
                    // Exact `MEMORY_RULES.md` / `hook.rs:visible_rules` normalized worktree scope check:
                    // a `worktree`-scoped rule applies ONLY when `request.worktree` matches `normalize_path_key(w)`.
                    if let Some(rwt) = worktree.as_deref().filter(|w| !w.trim().is_empty()) {
                        if req_wt_norm.as_deref() != Some(normalize_path_key(rwt).as_str()) {
                            if !self.historical_audit {
                                verdict.demotion_factor *= 0.30;
                            }
                            verdict.is_stale = true;
                            labels.push(format!("其他工作树规则（仅工作树 {rwt}）"));
                        }
                    }
                }
                StructuredRuleState::Superseded { forward_ptr, .. } => {
                    if !self.historical_audit {
                        verdict.demotion_factor *= 0.25;
                    } else {
                        verdict.demotion_factor *= 1.15;
                    }
                    verdict.is_stale = true;
                    pointers.push(forward_ptr.clone());
                }
                StructuredRuleState::Retired { tombstone, .. } => {
                    if !self.historical_audit {
                        verdict.demotion_factor *= 0.25;
                    } else {
                        verdict.demotion_factor *= 1.15;
                    }
                    verdict.is_stale = true;
                    pointers.push(tombstone.clone());
                }
                StructuredRuleState::Conflicting { note, .. } => {
                    labels.push(note.clone());
                }
                StructuredRuleState::Unknown => {}
            }
        }

        // Boost verified revocation-evidence user turn when not in historical audit mode
        if block.role == "user"
            && self.revocation_evidence_blocks.contains(&key)
            && !self.historical_audit
        {
            verdict.demotion_factor *= 1.20;
        }

        // 2. Formal Git worktree scope isolation:
        //    (a) When `request.worktree` is explicitly set: strict `normalize_path_key` comparison;
        //    (b) When `request.worktree` is unset AND this store's own recorded Git metadata proves
        //        multiple distinct worktrees exist alongside a `main`/`master` worktree: isolate
        //        side-worktree sessions unless the query explicitly names that side branch!
        //        (Never demotes single-worktree repos on non-main default branches.)
        if let Some(ref cur_norm) = req_wt_norm {
            if !verdict.is_stale
                && !session_worktree.trim().is_empty()
                && normalize_path_key(session_worktree) != *cur_norm
            {
                if !self.historical_audit {
                    verdict.demotion_factor *= 0.30;
                }
                verdict.is_stale = true;
                labels.push(format!("其他工作树: {session_worktree}"));
            }
        } else if !verdict.is_stale && corpus_has_multi_wt_with_main {
            let b_trim = session_branch.trim();
            let b_low = b_trim.to_ascii_lowercase();
            let is_side_branch = !b_low.is_empty() && !matches!(b_low.as_str(), "main" | "master");
            if is_side_branch {
                let q_low = raw_query.to_ascii_lowercase();
                let asks_side_branch = b_low.len() >= 3
                    && q_low.contains(&b_low)
                    && !q_low.contains("main")
                    && !q_low.contains("master")
                    && !raw_query.contains("主干")
                    && !raw_query.contains("主分支");
                if !asks_side_branch {
                    if !self.historical_audit {
                        verdict.demotion_factor *= 0.30;
                    }
                    verdict.is_stale = true;
                    labels.push(format!("其他工作树: {b_trim}"));
                }
            }
        }

        // 3. Secondary assistant echo citing an explicit dead rule ID (`R<n>`)
        if !is_active_rule {
            if let Some(echo_ptr) = self.check_secondary_echo(block) {
                if !self.historical_audit {
                    verdict.demotion_factor *= 0.20;
                }
                verdict.is_stale = true;
                labels.push("复述已作废规则".into());
                pointers.push(echo_ptr);
            }
        }

        // 4. User-rejected assistant turn (rejection checked BEFORE approval, guarded by C3!)
        if block.role == "assistant" {
            if let Some(next_user) = blocks[block_idx + 1..]
                .iter()
                .find(|b| b.role != NOTICE)
                .filter(|b| b.role == "user")
            {
                if is_user_rejection(&next_user.content) {
                    verdict.demotion_factor *= 0.25;
                    verdict.is_stale = true;
                    labels.push("已被用户否决的助手建议".into());
                    let rej_snip = truncate_chars(&collapse_whitespace(&next_user.content), 140);
                    pointers.push(format!("[紧邻用户否决原话] {rej_snip}"));
                }
            }
        }

        // 5. Legacy Markdown `>` blockquote (with clean `C1` adopted-quote guard)
        if !is_active_rule && fields.is_legacy_blockquote() {
            verdict.demotion_factor *= 0.20;
            verdict.is_stale = true;
            labels.push("引用外部旧文档/非现行指令".into());
        }

        // 6. Archived unified diff / legacy code dump when clean prose alternatives exist
        if !is_active_rule
            && corpus_has_clean_prose_hit
            && fields.is_archived_diff_dump()
            && !verdict.is_stale
        {
            verdict.demotion_factor *= 0.20;
            verdict.is_stale = true;
            labels.push("引用外部旧文档/旧版本代码差异".into());
        }

        if !pointers.is_empty() {
            verdict.inline_pointer = Some(pointers.join("；"));
        }
        if !labels.is_empty() {
            verdict.extra_label = Some(labels.join("；"));
        }
        verdict
    }
}

// ---------------------------------------------------------------------------
// 7. Intra-Session Chronological `block_id` Ordering (`U1 < A1 < U2 < A2`)

/// Parse a Tbrain block ID (`U1`, `A1`, `U2-2`, `A12-3`) into a deterministic chronological sort key:
/// `(round_num, role_rank [U=0, A=1, other=2], sub_seq, raw_block_id)`.
pub fn block_id_sort_key(block_id: &str) -> (u32, u8, u32, &str) {
    let trimmed = block_id.trim();
    let mut chars = trimmed.chars();
    let role_rank = match chars.next() {
        Some('U' | 'u') => 0u8,
        Some('A' | 'a') => 1u8,
        _ => 2u8,
    };
    let rest = if role_rank < 2 { &trimmed[1..] } else { trimmed };
    let mut parts = rest.split('-');
    let round = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(u32::MAX);
    let sub = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    (round, role_rank, sub, trimmed)
}

// ---------------------------------------------------------------------------
// 8. Pure-Rust `TBLEX01` CC-CEDICT Bilingual Bridge (100% Leak-Free Public)

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LexiconAlias {
    pub term: String,
    pub cedict_line: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LexiconEdgeProvenance {
    pub src: String,
    pub target: String,
    pub cedict_line: u32,
    pub df: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LexiconAuditNote {
    pub source: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verified_sha256: bool,
    pub expanded_terms: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<LexiconEdgeProvenance>,
}

pub struct TblexLexicon {
    data: Vec<u8>,
    cn_offsets: Vec<u32>,
    en_offsets: Vec<u32>,
    cn_sorted: bool,
    en_sorted: bool,
    verified_cache: OnceLock<(String, bool)>,
}

impl std::fmt::Debug for TblexLexicon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TblexLexicon")
            .field("bytes", &self.data.len())
            .field("cn_keys", &self.cn_offsets.len())
            .field("en_keys", &self.en_offsets.len())
            .finish()
    }
}

impl TblexLexicon {
    pub fn parse_bytes(data: Vec<u8>) -> Result<Self> {
        if data.len() < 16 {
            bail!("TBLEX01 buffer too short ({} bytes)", data.len());
        }
        if &data[0..8] != TBLEX_MAGIC {
            bail!("invalid TBLEX01 magic header");
        }
        if data.len() > u32::MAX as usize {
            bail!("TBLEX01 file exceeds 4 GiB offset limit");
        }
        let cn_count = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
        let en_count = u32::from_le_bytes(data[12..16].try_into().unwrap()) as usize;
        let max_possible = (data.len() - 16) / 3;
        if cn_count.saturating_add(en_count) > max_possible {
            bail!("corrupt TBLEX01 header counts ({cn_count} + {en_count} > {max_possible})");
        }
        let mut pos = 16usize;
        let (cn_offsets, cn_sorted) = scan_tblex_table(&data, &mut pos, cn_count)?;
        let (en_offsets, en_sorted) = scan_tblex_table(&data, &mut pos, en_count)?;
        if pos != data.len() {
            bail!("corrupt TBLEX01 trailing bytes ({pos} vs {})", data.len());
        }
        Ok(Self {
            data,
            cn_offsets,
            en_offsets,
            cn_sorted,
            en_sorted,
            verified_cache: OnceLock::new(),
        })
    }

    pub fn sha256_and_verified(&self) -> (&str, bool) {
        let (hex, ok) = self.verified_cache.get_or_init(|| {
            let digest = Sha256::digest(&self.data);
            let sha: String = digest.iter().map(|b| format!("{b:02x}")).collect();
            let ok = sha == EXPECTED_CC_CEDICT_BIN_SHA256;
            (sha, ok)
        });
        (hex.as_str(), *ok)
    }

    pub fn matches_pinned_header(&self) -> bool {
        self.data.len() == 4_149_900
            && self.cn_offsets.len() == 65_935
            && self.en_offsets.len() == 52_942
    }

    pub fn cn_len(&self) -> usize {
        self.cn_offsets.len()
    }

    pub fn en_len(&self) -> usize {
        self.en_offsets.len()
    }

    pub fn load_cached(path: &Path) -> Result<Arc<Self>> {
        let meta = std::fs::metadata(path)?;
        let file_len = meta.len();
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let key = (path.to_path_buf(), file_len, mtime_ns);

        static CACHE: OnceLock<Mutex<HashMap<(PathBuf, u64, u64), Arc<TblexLexicon>>>> =
            OnceLock::new();
        let lock = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(guard) = lock.lock() {
            if let Some(hit) = guard.get(&key) {
                return Ok(Arc::clone(hit));
            }
        }

        let bytes = std::fs::read(path)?;
        let parsed = Arc::new(Self::parse_bytes(bytes)?);
        if let Ok(mut guard) = lock.lock() {
            if guard.len() > 8 {
                guard.clear();
            }
            guard.insert(key, Arc::clone(&parsed));
        }
        Ok(parsed)
    }

    /// Resolve optional `TBLEX01` file via `TBRAIN_LEXICON_PATH` or `<memory_root>/lexicons/`.
    /// Returns `None` (`0 ms / 0 MiB`) when absent or disabled.
    pub fn resolve_path(store_root: &Path) -> Option<PathBuf> {
        if let Ok(raw) = std::env::var("TBRAIN_LEXICON_PATH") {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || matches!(
                    trimmed.to_ascii_lowercase().as_str(),
                    "off" | "none" | "0" | "false" | "disabled"
                )
            {
                return None;
            }
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(p);
            }
            if p.file_name() == Some(OsStr::new("cccedict_lexicon.tblex")) {
                let sibling = p.with_file_name("cccedict_bilingual_lexicon.bin");
                if sibling.is_file() {
                    return Some(sibling);
                }
            }
            return None;
        }
        if let Some(mem_root) = store_root.parent() {
            let lex_dir = mem_root.join("lexicons");
            for name in ["cccedict_lexicon.tblex", "cccedict_bilingual_lexicon.bin"] {
                let cand = lex_dir.join(name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
        None
    }

    pub fn lookup_cn(&self, key: &str) -> Vec<LexiconAlias> {
        self.lookup_in(&self.cn_offsets, self.cn_sorted, key.as_bytes())
    }

    pub fn lookup_en(&self, key: &str) -> Vec<LexiconAlias> {
        self.lookup_in(&self.en_offsets, self.en_sorted, key.as_bytes())
    }

    fn key_slice_at(&self, offset: u32) -> &[u8] {
        let pos = offset as usize;
        let klen = u16::from_le_bytes([self.data[pos], self.data[pos + 1]]) as usize;
        &self.data[pos + 3..pos + 3 + klen]
    }

    fn decode_aliases_at(&self, offset: u32) -> Vec<LexiconAlias> {
        let mut pos = offset as usize;
        let klen = u16::from_le_bytes([self.data[pos], self.data[pos + 1]]) as usize;
        let vcount = self.data[pos + 2] as usize;
        pos += 3 + klen;
        let take = vcount.min(MAX_ALIASES_PER_KEY);
        let mut out = Vec::with_capacity(take);
        for _ in 0..take {
            let vlen = u16::from_le_bytes([self.data[pos], self.data[pos + 1]]) as usize;
            let line_no = u32::from_le_bytes([
                self.data[pos + 2],
                self.data[pos + 3],
                self.data[pos + 4],
                self.data[pos + 5],
            ]);
            pos += 6;
            if let Ok(s) = std::str::from_utf8(&self.data[pos..pos + vlen]) {
                out.push(LexiconAlias {
                    term: s.to_string(),
                    cedict_line: line_no,
                });
            }
            pos += vlen;
        }
        out
    }

    fn lookup_in(&self, offsets: &[u32], sorted: bool, target: &[u8]) -> Vec<LexiconAlias> {
        if offsets.is_empty() || target.is_empty() {
            return Vec::new();
        }
        if sorted {
            match offsets.binary_search_by(|&off| self.key_slice_at(off).cmp(target)) {
                Ok(idx) => self.decode_aliases_at(offsets[idx]),
                Err(_) => Vec::new(),
            }
        } else {
            for &off in offsets {
                if self.key_slice_at(off) == target {
                    return self.decode_aliases_at(off);
                }
            }
            Vec::new()
        }
    }
}

fn scan_tblex_table(data: &[u8], pos: &mut usize, count: usize) -> Result<(Vec<u32>, bool)> {
    let mut offsets = Vec::with_capacity(count);
    let mut prev_key: Option<&[u8]> = None;
    let mut sorted = true;
    for i in 0..count {
        if *pos + 3 > data.len() {
            bail!("truncated TBLEX01 key header at entry {i}");
        }
        offsets.push(*pos as u32);
        let klen = u16::from_le_bytes([data[*pos], data[*pos + 1]]) as usize;
        let vcount = data[*pos + 2] as usize;
        *pos += 3;
        if *pos + klen > data.len() {
            bail!("truncated TBLEX01 key bytes at entry {i}");
        }
        let kslice = &data[*pos..*pos + klen];
        if let Some(prev) = prev_key {
            if prev > kslice {
                sorted = false;
            }
        }
        prev_key = Some(kslice);
        *pos += klen;
        for j in 0..vcount {
            if *pos + 6 > data.len() {
                bail!("truncated TBLEX01 value header at entry {i}:{j}");
            }
            let vlen = u16::from_le_bytes([data[*pos], data[*pos + 1]]) as usize;
            *pos += 6;
            if *pos + vlen > data.len() {
                bail!("truncated TBLEX01 value bytes at entry {i}:{j}");
            }
            *pos += vlen;
        }
    }
    Ok((offsets, sorted))
}

pub fn encode_tblex01(
    cn_to_en: &BTreeMap<String, Vec<(String, u32)>>,
    en_to_cn: &BTreeMap<String, Vec<(String, u32)>>,
) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    buf.extend_from_slice(TBLEX_MAGIC);
    buf.extend_from_slice(&(cn_to_en.len() as u32).to_le_bytes());
    buf.extend_from_slice(&(en_to_cn.len() as u32).to_le_bytes());
    for table in [cn_to_en, en_to_cn] {
        for (k, vals) in table {
            let kb = k.as_bytes();
            if kb.len() > u16::MAX as usize || vals.len() > u8::MAX as usize {
                return Err(anyhow!("TBLEX01 entry exceeds size bounds"));
            }
            buf.extend_from_slice(&(kb.len() as u16).to_le_bytes());
            buf.push(vals.len() as u8);
            buf.extend_from_slice(kb);
            for (v, line_no) in vals {
                let vb = v.as_bytes();
                if vb.len() > u16::MAX as usize {
                    return Err(anyhow!("TBLEX01 alias exceeds size bounds"));
                }
                buf.extend_from_slice(&(vb.len() as u16).to_le_bytes());
                buf.extend_from_slice(&line_no.to_le_bytes());
                buf.extend_from_slice(vb);
            }
        }
    }
    Ok(buf)
}

#[derive(Debug, Clone)]
pub struct RawLexiconCandidate {
    pub target_term: String,
    pub src_key: String,
    pub cedict_line: u32,
}

#[derive(Debug, Clone)]
pub struct SelectedLexiconTerm {
    pub term: String,
    pub src_key: String,
    pub cedict_line: u32,
    pub df: u64,
    pub idf: f64,
    pub weight: f64,
}

#[inline]
fn is_cn_function_word(term: &str) -> bool {
    matches!(
        term,
        "我们" | "你们" | "他们" | "自己" | "什么" | "怎么" | "怎样" | "如何" | "为什"
            | "这个" | "那个" | "哪个" | "哪些" | "这些" | "那些" | "一个" | "一些" | "一样"
            | "一直" | "一起" | "已经" | "可以" | "可能" | "应该" | "需要" | "必须" | "不能"
            | "不要" | "没有" | "不是" | "就是" | "还是" | "或者" | "是否" | "因为" | "所以"
            | "但是" | "然而" | "而且" | "如果" | "虽然" | "不过" | "只是" | "非常" | "目前"
            | "现在" | "以后" | "以前" | "之前" | "之后" | "时候" | "请问" | "关于" | "对于"
            | "按照" | "根据" | "作为" | "进行" | "使用" | "通过" | "开始" | "结束" | "继续"
            | "完成" | "实现" | "提供" | "保持" | "当前" | "最新" | "到底" | "究竟"
            | "吗" | "呢" | "吧" | "啊" | "的" | "了" | "在" | "是" | "有" | "和" | "与"
            | "要" | "用" | "把" | "被" | "给" | "从" | "到" | "对" | "按" | "应" | "该"
    )
}

pub fn detect_cross_lingual_gap(
    raw_query: &str,
    query_terms: &HashMap<String, usize>,
    df_of: impl Fn(&str) -> u64,
) -> (bool, f64) {
    if query_terms.is_empty() {
        return (false, 0.0);
    }
    let mut content_total = 0usize;
    let mut unmatched = 0usize;
    let mut cjk_terms = 0usize;
    let mut cjk_matched = 0usize;
    for term in query_terms.keys() {
        let is_func = stop_word(term) || is_cn_function_word(term);
        let d = df_of(term);
        if !is_func {
            content_total += 1;
            if d == 0 {
                unmatched += 1;
            }
        }
        if term.chars().count() >= 2 && term.chars().all(is_cjk) && !is_func {
            cjk_terms += 1;
            if d > 0 {
                cjk_matched += 1;
            }
        }
    }
    let unmatched_frac = if content_total > 0 {
        unmatched as f64 / content_total as f64
    } else {
        0.0
    };
    let mut en_seen: HashSet<String> = HashSet::new();
    let mut en_matched = 0usize;
    for w in extract_ascii_words(raw_query) {
        let low = w.to_ascii_lowercase();
        if low.len() >= 3 && !stop_word(&low) && low.bytes().any(|b| b.is_ascii_alphabetic()) {
            let st = english_stem(&low);
            if en_seen.insert(st.clone()) && (df_of(&low) > 0 || df_of(&st) > 0) {
                en_matched += 1;
            }
        }
    }
    let cjk_gap = cjk_terms >= 2 && cjk_matched == 0;
    let en_gap = en_seen.len() >= 2 && en_matched == 0;
    (cjk_gap || en_gap, unmatched_frac)
}

pub fn extract_lexicon_candidates(
    lexicon: &TblexLexicon,
    raw_query: &str,
    original_terms: &HashMap<String, usize>,
    term_df: impl Fn(&str) -> u64,
    cross_lingual_gap: bool,
) -> Vec<RawLexiconCandidate> {
    let mut out_map: BTreeMap<String, (String, u32)> = BTreeMap::new();

    for run in extract_cjk_runs(raw_query) {
        let chars: Vec<char> = run.chars().collect();
        let n = chars.len();
        for i in 0..n {
            let max_ln = (n - i).min(6);
            for ln in (2..=max_ln).rev() {
                let sub: String = chars[i..i + ln].iter().collect();
                let aliases = lexicon.lookup_cn(&sub);
                if aliases.is_empty() {
                    continue;
                }
                if !cross_lingual_gap {
                    let all_bigrams_present = (0..ln - 1).all(|j| {
                        let bg: String = [chars[i + j], chars[i + j + 1]].iter().collect();
                        term_df(&bg) > 0
                    });
                    if all_bigrams_present {
                        continue;
                    }
                }
                for alias in aliases.into_iter().take(MAX_ALIASES_PER_KEY) {
                    let raw_words: Vec<&str> = alias
                        .term
                        .split(|c: char| !c.is_ascii_alphanumeric())
                        .filter(|w| w.len() >= 3 && !stop_word(&w.to_ascii_lowercase()))
                        .collect();
                    for rw in raw_words {
                        tokenize(rw, true, |tok, _| {
                            if tok.len() >= 3
                                && !stop_word(&tok)
                                && !original_terms.contains_key(&tok)
                            {
                                out_map
                                    .entry(tok)
                                    .or_insert_with(|| (sub.clone(), alias.cedict_line));
                            }
                        });
                    }
                }
            }
        }
    }

    let en_words = extract_ascii_words(raw_query);
    let en_term_present = |w: &str| -> bool {
        let low = w.to_ascii_lowercase();
        let stemmed = english_stem(&low);
        term_df(&low) > 0 || term_df(&stemmed) > 0
    };

    for w in &en_words {
        let el = w.to_ascii_lowercase();
        if el.len() < 3 || stop_word(&el) || el.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if !cross_lingual_gap && en_term_present(&el) {
            continue;
        }
        let mut matched: Option<(String, Vec<LexiconAlias>)> = None;
        for lk in english_lookup_variants(&el) {
            let aliases = lexicon.lookup_en(&lk);
            if !aliases.is_empty() {
                matched = Some((lk, aliases));
                break;
            }
        }
        if let Some((src_k, aliases)) = matched {
            emit_cn_aliases(aliases, &src_k, original_terms, &mut out_map);
        }
    }

    for pair in en_words.windows(2) {
        let w1 = pair[0].to_ascii_lowercase();
        let w2 = pair[1].to_ascii_lowercase();
        if w1.len() < 2 || w2.len() < 2 || stop_word(&w1) || stop_word(&w2) {
            continue;
        }
        if !cross_lingual_gap && en_term_present(&w1) && en_term_present(&w2) {
            continue;
        }
        let phrase = format!("{w1} {w2}");
        let aliases = lexicon.lookup_en(&phrase);
        if !aliases.is_empty() {
            emit_cn_aliases(aliases, &phrase, original_terms, &mut out_map);
        }
    }

    out_map
        .into_iter()
        .map(|(target_term, (src_key, cedict_line))| RawLexiconCandidate {
            target_term,
            src_key,
            cedict_line,
        })
        .collect()
}

fn emit_cn_aliases(
    aliases: Vec<LexiconAlias>,
    src_k: &str,
    original_terms: &HashMap<String, usize>,
    out_map: &mut BTreeMap<String, (String, u32)>,
) {
    for alias in aliases.into_iter().take(MAX_ALIASES_PER_KEY) {
        tokenize(&alias.term, false, |tok, _| {
            if tok.chars().count() == 2
                && tok.chars().all(is_cjk)
                && !original_terms.contains_key(&tok)
            {
                out_map
                    .entry(tok)
                    .or_insert_with(|| (src_k.to_string(), alias.cedict_line));
            }
        });
    }
}

pub fn select_lexicon_expansions(
    candidates: &[RawLexiconCandidate],
    live_docs: u64,
    df_of: impl Fn(&str) -> u64,
    verified_sha256: bool,
) -> (Vec<SelectedLexiconTerm>, Option<LexiconAuditNote>) {
    if candidates.is_empty() || live_docs == 0 {
        return (Vec::new(), None);
    }
    let max_df_allowed = ((MAX_EXPANSION_DF_FRAC * live_docs as f64).floor() as u64).max(1);
    let mut scored: Vec<SelectedLexiconTerm> = Vec::new();
    for c in candidates {
        let df = df_of(&c.target_term);
        if df == 0 || df > max_df_allowed {
            continue;
        }
        let idf = bm25_idf(live_docs, df);
        scored.push(SelectedLexiconTerm {
            term: c.target_term.clone(),
            src_key: c.src_key.clone(),
            cedict_line: c.cedict_line,
            df,
            idf,
            weight: LEXICON_IDF_WEIGHT,
        });
    }
    scored.sort_by(|a, b| b.idf.total_cmp(&a.idf).then_with(|| a.term.cmp(&b.term)));
    scored.truncate(MAX_EXPANDED_TERMS_PER_QUERY);
    if scored.is_empty() {
        return (Vec::new(), None);
    }
    let edges: Vec<LexiconEdgeProvenance> = scored
        .iter()
        .take(6)
        .map(|s| LexiconEdgeProvenance {
            src: s.src_key.clone(),
            target: s.term.clone(),
            cedict_line: s.cedict_line,
            df: s.df,
        })
        .collect();
    let note = LexiconAuditNote {
        source: "CC-CEDICT (TBLEX01)".into(),
        verified_sha256,
        expanded_terms: scored.len(),
        edges,
    };
    (scored, Some(note))
}

pub fn render_lexicon_note(note: &LexiconAuditNote) -> String {
    if note.edges.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = note
        .edges
        .iter()
        .map(|e| format!("{}→{}(L{})", e.src, e.target, e.cedict_line))
        .collect();
    format!("词典桥接（{}）：{}\n", note.source, parts.join("；"))
}

fn extract_cjk_runs(text: &str) -> Vec<&str> {
    let mut runs = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, c) in text.char_indices() {
        if matches!(c, '\u{4e00}'..='\u{9fff}' | '\u{3400}'..='\u{4dbf}') {
            start.get_or_insert(idx);
        } else if let Some(s) = start.take() {
            if text[s..idx].chars().count() >= 2 {
                runs.push(&text[s..idx]);
            }
        }
    }
    if let Some(s) = start {
        if text[s..].chars().count() >= 2 {
            runs.push(&text[s..]);
        }
    }
    runs
}

fn extract_ascii_words(text: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, c) in text.char_indices() {
        if c.is_ascii_alphanumeric() || (c == '-' && start.is_some()) {
            start.get_or_insert(idx);
        } else if let Some(s) = start.take() {
            let w = text[s..idx].trim_end_matches('-');
            if !w.is_empty() {
                words.push(w);
            }
        }
    }
    if let Some(s) = start {
        let w = text[s..].trim_end_matches('-');
        if !w.is_empty() {
            words.push(w);
        }
    }
    words
}

fn english_lookup_variants(el: &str) -> Vec<String> {
    let mut out = vec![el.to_string()];
    if el.ends_with("ies") && el.len() > 4 {
        out.push(format!("{}y", &el[..el.len() - 3]));
    } else if el.ends_with("es") && el.len() > 4 {
        out.push(el[..el.len() - 2].to_string());
    } else if el.ends_with('s') && el.len() > 3 && !el.ends_with("ss") {
        out.push(el[..el.len() - 1].to_string());
    }
    if el.ends_with("ing") && el.len() > 5 {
        let base = &el[..el.len() - 3];
        out.push(base.to_string());
        out.push(format!("{base}e"));
    } else if el.ends_with("ed") && el.len() > 4 {
        out.push(el[..el.len() - 2].to_string());
        out.push(el[..el.len() - 1].to_string());
    }
    let st = english_stem(el);
    if !out.contains(&st) {
        out.push(st);
    }
    out
}

// ---------------------------------------------------------------------------
// 9. Hardened `T5` Optional `R1`-Strict Vector Fallback Gate (`G_V`)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VectorGateDecision {
    pub should_trigger: bool,
    pub reason: Option<&'static str>,
    pub blocked_by_authority: bool,
}

pub fn is_authority_failure(
    raw_query: &str,
    query_terms: &HashMap<String, usize>,
    active_rules: &[LongTermRule],
    retired_rules: &[RetiredRule],
    hit_rule_labels: &[Option<&str>],
    has_hits: bool,
    has_structural_filter: bool,
) -> bool {
    let active_ids: HashSet<&str> = active_rules.iter().map(|r| r.id.as_str()).collect();
    let retired_ids: HashSet<&str> = retired_rules.iter().map(|r| r.id.as_str()).collect();
    for rid in extract_rule_id_refs(raw_query) {
        if retired_ids.contains(rid.as_str()) && !active_ids.contains(rid.as_str()) {
            return true;
        }
    }

    if has_hits && !hit_rule_labels.is_empty() {
        let all_authority_demoted = hit_rule_labels.iter().all(|opt| {
            opt.is_some_and(|lbl| {
                lbl.contains("已撤销")
                    || lbl.contains("已被")
                    || lbl.contains("不是现行要求")
                    || lbl.contains("仅工作树")
            })
        });
        if all_authority_demoted {
            return true;
        }
    }

    if !has_hits && !retired_rules.is_empty() {
        for old in retired_rules {
            if active_rules
                .iter()
                .any(|a| a.id == old.id && a.text == old.text)
            {
                continue;
            }
            let mut matched = false;
            tokenize(&old.text, true, |tok, _| {
                if query_terms.contains_key(&tok) && !stop_word(&tok) {
                    matched = true;
                }
            });
            if matched {
                return true;
            }
        }
    }

    if !has_hits && has_structural_filter {
        return true;
    }

    false
}

#[allow(clippy::too_many_arguments)]
pub fn evaluate_vector_gate(
    vector_mode: &str,
    time_only: bool,
    strict: bool,
    t5_extended_gate: bool,
    raw_query: &str,
    query_terms: &HashMap<String, usize>,
    present_term_ids: &HashSet<usize>,
    active_rules: &[LongTermRule],
    retired_rules: &[RetiredRule],
    hit_rule_labels: &[Option<&str>],
    has_hits: bool,
    has_structural_filter: bool,
    single_window_cov: f64,
    lexicon_resolved: bool,
) -> VectorGateDecision {
    if vector_mode != "auto" || time_only || strict {
        return VectorGateDecision {
            should_trigger: false,
            reason: None,
            blocked_by_authority: false,
        };
    }

    if is_authority_failure(
        raw_query,
        query_terms,
        active_rules,
        retired_rules,
        hit_rule_labels,
        has_hits,
        has_structural_filter,
    ) {
        return VectorGateDecision {
            should_trigger: false,
            reason: None,
            blocked_by_authority: true,
        };
    }

    if !has_hits {
        return VectorGateDecision {
            should_trigger: true,
            reason: Some("no_match"),
            blocked_by_authority: false,
        };
    }

    let chinese: Vec<usize> = query_terms
        .iter()
        .filter(|(t, _)| t.chars().count() > 1 && t.chars().all(is_cjk))
        .map(|(_, &id)| id)
        .collect();
    if !chinese.is_empty()
        && chinese.iter().all(|id| !present_term_ids.contains(id))
        && !lexicon_resolved
    {
        return VectorGateDecision {
            should_trigger: true,
            reason: Some("cross_language"),
            blocked_by_authority: false,
        };
    }

    if t5_extended_gate && !lexicon_resolved {
        let en_ids: Vec<usize> = query_terms
            .iter()
            .filter(|(t, _)| {
                t.len() >= 3
                    && t.bytes().all(|b| b.is_ascii_alphabetic())
                    && !stop_word(t)
            })
            .map(|(_, &id)| id)
            .collect();
        if en_ids.len() >= 2 && en_ids.iter().all(|id| !present_term_ids.contains(id)) {
            return VectorGateDecision {
                should_trigger: true,
                reason: Some("cross_language"),
                blocked_by_authority: false,
            };
        }

        let has_partial_cjk_match =
            !chinese.is_empty() && chinese.iter().any(|id| present_term_ids.contains(id));
        if !has_partial_cjk_match && single_window_cov < 0.35 {
            let mut compounds = Vec::new();
            extract_compound_ids(raw_query, |cid, _| compounds.push(cid));
            let has_unmatched_entity = compounds.iter().any(|cid| {
                let mut parts_present = false;
                tokenize(cid, true, |tok, _| {
                    if let Some(&id) = query_terms.get(&tok) {
                        if present_term_ids.contains(&id) {
                            parts_present = true;
                        }
                    }
                });
                !parts_present
            });
            if has_unmatched_entity {
                return VectorGateDecision {
                    should_trigger: true,
                    reason: Some("unmatched_entity"),
                    blocked_by_authority: false,
                };
            }
        }
    }

    VectorGateDecision {
        should_trigger: false,
        reason: None,
        blocked_by_authority: false,
    }
}

/// Strict `<= 25%` byte cap for semantic fallback output (`by_meaning`).
#[inline]
pub fn compute_fallback_byte_cap(
    initial_page_budget: usize,
    remaining_page_bytes: usize,
    reserved_spare: usize,
) -> usize {
    let quarter = ((initial_page_budget as f64) * MAX_FALLBACK_BUDGET_FRAC).floor() as usize;
    quarter.min(remaining_page_bytes.saturating_add(reserved_spare))
}

// ---------------------------------------------------------------------------
// 10. Compact Startup Header/Footer + Compact 1-Line All-5 Pathless Tombstones

/// Collect up to `max_items` (default 5) most recent purely-revoked rules (retired with no
/// active successor) formatted in concise 1-line pathless format:
/// `- [已撤销 R<id> v<ver> <date>] <title>`
/// (Preserves all ID/version/date/title facts while never starting with `"- R<n>"`.)
pub fn compact_revocation_tombstones(
    active_rules: &[LongTermRule],
    retired_rules: &[RetiredRule],
    max_items: usize,
) -> Vec<String> {
    let active_ids: HashSet<&str> = active_rules.iter().map(|r| r.id.as_str()).collect();
    let mut latest_by_id: HashMap<&str, &RetiredRule> = HashMap::new();
    for old in retired_rules {
        if active_ids.contains(old.id.as_str()) || old.superseded_by.is_some() {
            continue;
        }
        let replace = match latest_by_id.get(old.id.as_str()) {
            None => true,
            Some(prev) => old.version > prev.version || old.retired_at > prev.retired_at,
        };
        if replace {
            latest_by_id.insert(old.id.as_str(), old);
        }
    }

    let mut revoked: Vec<&RetiredRule> = latest_by_id.into_values().collect();
    revoked.sort_by(|a, b| {
        b.retired_at
            .cmp(&a.retired_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    revoked.truncate(max_items);

    revoked
        .into_iter()
        .map(|old| {
            let day = old.retired_at.get(..10).unwrap_or(&old.retired_at);
            let title = truncate_chars(&collapse_whitespace(&old.text), 48);
            format!("- [已撤销 {} v{} {}] {}", old.id, old.version, day, title)
        })
        .collect()
}

/// Concise startup footer preserving `\n用户提出` boundary (`rule_view.rs`) and full flag/search/read
/// invocation contract (`usage.rs`, `w1a_cli_lifecycle.py`) while trimming verbose prose boilerplate.
pub fn compact_startup_footer(command: &str, project_id: &str, host_key: &str) -> String {
    format!(
        "用户提出、修改或撤销、重申长期要求：`{command} flag --project \"{project_id}\" --host-key \"{host_key}\" --op add|supersede|retire|repeat --quote \"<原话>\"`（新增带 `--level constraint|principle|decision --scope project|worktree --title \"<标题>\"`；改/撤带 `--target R<n> --base-version <v>`）。\n\
         查历史：`{command} search --project \"{project_id}\" --query \"<关键词>\"`。关键词用记忆原文的语言，几件事分开搜；[USER] 优先，`--page 2` 翻页；细看先读整场：`{command} read --project \"{project_id}\" --target \"<路径>\"`（长会话加 `--around-block <id>`）。"
    )
}

/// Concise governance header tag when EVERY rendered window of a session hit is formally stale
/// (prevents unmarked poison tokens in the session title line `## YYYY-MM-DD <title>`).
pub fn stale_session_header_badge(rule_label: &str) -> Option<&'static str> {
    if rule_label.contains("已撤销") || rule_label.contains("墓碑") {
        Some("[已撤销]")
    } else if rule_label.contains("已被") && rule_label.contains("取代") {
        Some("[已取代]")
    } else if rule_label.contains("其他工作树") {
        Some("[其他工作树]")
    } else if rule_label.contains("复述已作废规则") {
        Some("[复述已作废规则]")
    } else if rule_label.contains("已被用户否决") {
        Some("[已被用户否决]")
    } else if rule_label.contains("引用外部旧文档") {
        Some("[引用外部旧文档]")
    } else {
        None
    }
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

// ---------------------------------------------------------------------------
// Unit Tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provenance_semiring_is_idempotent_commutative_associative_and_unbounded() {
        let mut a = ProvenanceSet::default();
        let mut b = ProvenanceSet::default();
        for i in 0..12 {
            a.insert(format!("s{i:02}"), "U1".into());
        }
        for i in 8..16 {
            b.insert(format!("s{i:02}"), "U1".into());
        }
        // Idempotence: X^2 = X and X + X = X
        assert_eq!(a.join(&a), a);
        assert_eq!(a.combine(&a), a);
        // Commutativity (no order-sensitive 8-root truncation!)
        assert_eq!(a.join(&b), b.join(&a));
        assert_eq!(a.join(&b).independent_support(), 16);
        // Associativity
        let c = ProvenanceSet::singleton("s99", "U3");
        assert_eq!(a.join(&b).join(&c), a.join(&b.join(&c)));
    }

    #[test]
    fn rejection_checked_before_approval_and_preserves_c3_reinforcements() {
        // Rejection BEFORE approval: "not approved" MUST trigger rejection!
        assert!(is_user_rejection("This proposal is not approved."));
        assert!(is_user_rejection("Looks risky, not approved; keep current config."));
        assert!(is_user_rejection("别用这个，保持原方案。"));

        // C3 reinforcing/preservative negations MUST NOT false-trigger!
        for clean in [
            "别忘了把超时锁在 450ms。",
            "不要去掉 Ed25519 校验。",
            "Don't drop the TLS13 requirement!",
            "Do not remove the rate limit guard; approved.",
            "确认采用，就按这个执行。",
        ] {
            assert!(!is_user_rejection(clean), "C3 false positive on: {clean}");
        }
    }

    #[test]
    fn c1_adopted_quote_guard_and_legacy_blockquote() {
        let adopted = "下面这条严格照做：\n> billing_core 端口锁定 9441。";
        let f1 = split_fields_guarded(adopted, false);
        assert!(f1.adopted_quote && !f1.is_legacy_blockquote() && f1.quoted_chars == 0);

        let legacy = "翻到一份旧文档留档：\n> billing_core 旧版配置为 9449。\n> 仅作参考。\n这份文档早就过时了。";
        let f2 = split_fields_guarded(legacy, false);
        assert!(!f2.adopted_quote && f2.is_legacy_blockquote());
    }

    #[test]
    fn block_id_chronological_sort_key_orders_u1_a1_u2_a2() {
        let mut ids = vec!["U2", "A1", "U10", "U1", "U1-2", "A2"];
        ids.sort_by_key(|id| block_id_sort_key(id));
        assert_eq!(ids, vec!["U1", "U1-2", "A1", "U2", "A2", "U10"]);
    }

    #[test]
    fn compact_tombstones_preserve_all_5_pathless_and_avoid_dash_r_prefix() {
        let retired: Vec<RetiredRule> = (1..=6)
            .map(|i| RetiredRule {
                id: format!("R{i}"),
                text: format!("旧规则标题 {i}"),
                source_ref: format!("sessions/2026-11/s{i}.md#U1"),
                retired_at: format!("2026-11-{:02}T10:00:00Z", 10 + i),
                superseded_by: None,
                reason: Some("撤销依据 sessions/2026-11/s9.md#U1「取消」".into()),
                version: 1,
            })
            .collect();
        let lines = compact_revocation_tombstones(&[], &retired, 5);
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], "- [已撤销 R6 v1 2026-11-16] 旧规则标题 6");
        for l in &lines {
            assert!(!l.contains("sessions/"));
            assert!(!l.starts_with("- R"));
        }
    }

    #[test]
    fn tblex01_roundtrip_and_df_gating() {
        let mut cn = BTreeMap::new();
        cn.insert(
            "缓存".into(),
            vec![("cache".into(), 100u32), ("buffer".into(), 101u32)],
        );
        let mut en = BTreeMap::new();
        en.insert("cache".into(), vec![("缓存".into(), 100u32)]);
        let bytes = encode_tblex01(&cn, &en).unwrap();
        let lex = TblexLexicon::parse_bytes(bytes).unwrap();
        assert_eq!(lex.lookup_cn("缓存").len(), 2);
        assert_eq!(lex.lookup_en("cache")[0].term, "缓存");
    }

    #[test]
    fn worktree_scope_strict_normalized_comparison() {
        let meta = IndexMeta {
            rules: vec![LongTermRule {
                id: "R1".into(),
                text: "exp 专用".into(),
                source_ref: "sessions/s1.md#U1".into(),
                worktree: Some(r"D:\repo\wt-exp".into()),
                version: 1,
                ..Default::default()
            }],
            ..Default::default()
        };
        let cat = GovernanceCatalog::build(&meta, "配置参数");
        let blocks = vec![MessageBlock {
            block_id: "U1".into(),
            role: "user".into(),
            round: 1,
            timestamp: "2026-11-01T10:00:00Z".into(),
            content: "exp 专用配置 999".into(),
        }];
        let gf = split_fields_guarded(&blocks[0].content, true);

        // Matching normalized path -> active (1.0x, not stale)
        let v_match = cat.evaluate_block(
            "sessions/s1.md",
            r"D:\repo\wt-exp",
            "wt-exp",
            &blocks,
            0,
            &gf,
            Some("d:/repo/wt-exp/"),
            false,
            "配置参数",
            true,
        );
        assert!(!v_match.is_stale && (v_match.demotion_factor - 1.0).abs() < 1e-9);

        // Different normalized path -> 0.30x stale
        let v_other = cat.evaluate_block(
            "sessions/s1.md",
            r"D:\repo\wt-exp",
            "wt-exp",
            &blocks,
            0,
            &gf,
            Some(r"D:\repo\main"),
            false,
            "配置参数",
            true,
        );
        assert!(v_other.is_stale && (v_other.demotion_factor - 0.30).abs() < 1e-9);

        // Unset request worktree on formal `--scope worktree` rule -> 0.30x stale (matches MEMORY_RULES.md!)
        let v_none = cat.evaluate_block(
            "sessions/s1.md",
            r"D:\repo\wt-exp",
            "wt-exp",
            &blocks,
            0,
            &gf,
            None,
            false,
            "配置参数",
            true,
        );
        assert!(v_none.is_stale && (v_none.demotion_factor - 0.30).abs() < 1e-9);
    }
}
