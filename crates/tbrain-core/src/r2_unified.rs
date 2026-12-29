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
//!    `Conflicting`) accumulated via Belnap lattice join backed by `rules.rs` replay, genuine ranking
//!    demotions (`0.25x` superseded/retired, `0.20x` dead-rule secondary assistant echo, `0.30x`
//!    explicit other-worktree via strict `normalize_path_key`, `0.20x` legacy `>` blockquote /
//!    archived diff, `0.25x` user-rejected assistant turn with rejection-before-approval & `C3`
//!    preservative negation guard), and explicit `C4` Historical Audit Mode.
//! 3. Intra-Session Chronological `block_id` Ordering after Page selection (`U1 < A1 < U2 < A2`).
//! 4. 100% Leak-Free Public `TBLEX01` CC-CEDICT Bilingual Bridge (explicit `TBRAIN_LEXICON_PATH`
//!    only, strict pinned SHA-256 verification, `0 ms / 0 MiB` when absent, `DF <= 0.10`, `<= 4`
//!    aliases/key, `<= 12` expanded terms/query, `0.40x` dampened weight, full edge provenance).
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

/// Normalize English contractions (`"do not "` / `"dont "` -> `"don't "`) and ASCII case
/// so negative-polarity guards treat contracted and uncontracted negations identically.
fn normalize_polarity(text: &str) -> String {
    text.to_ascii_lowercase()
        .replace("do not ", "don't ")
        .replace("dont ", "don't ")
}

/// Minimal polarity-checked archival / negative-adoption guard (`8` entries).
/// Checked strictly BEFORE positive adoption so `"do not adopt"` / `"don't follow"` / `"不要照做"`
/// NEVER trigger active adoption.
fn has_legacy_quote_framing(direct_prose: &str) -> bool {
    let norm = normalize_polarity(direct_prose);
    const NEG_ADOPT_OR_LEGACY: &[&str] = &[
        "不要照做",
        "别照做",
        "过时",
        "作废",
        "旧文档",
        "don't adopt",
        "don't follow",
        "outdated",
    ];
    NEG_ADOPT_OR_LEGACY
        .iter()
        .any(|p| direct_prose.contains(p) || norm.contains(p))
}

/// Explicit positive-adoption phrases (`C1`). Bare `"执行"` is intentionally excluded so generic
/// questions like `"执行时间是多少？"` NEVER promote accompanying blockquotes.
const POS_ADOPT: &[&str] = &[
    "照做",
    "按以下执行",
    "照此执行",
    "严格执行",
    "遵照执行",
    "生效",
    "adopt",
    "follow",
];

/// Characters that immediately precede `别` to form a non-prohibitive `X别` compound word
/// (e.g. `识别`, `分别`, `区别`, `级别`, `类别`, `特别`, `个别`, `性别`, `辨别`, `判别`, `鉴别`).
#[inline]
fn is_bie_compound_prefix(c: Option<char>) -> bool {
    matches!(
        c,
        Some(
            '识' | '分' | '区' | '级' | '类' | '特' | '个' | '性' | '辨' | '判'
                | '鉴' | '甄' | '差' | '有' | '无' | '国' | '组' | '版' | '告'
                | '道' | '离'
        )
    )
}

/// Characters that immediately follow `用` to form a noun `用X` (`用户`, `用途`, `用例`, `用法`, ...)
/// rather than a verb phrase (`别用这个`, `别用 relay_ctx`, `别用于生产`).
#[inline]
fn is_yong_noun_suffix(c: Option<char>) -> bool {
    matches!(
        c,
        Some('户' | '途' | '例' | '法' | '量' | '品' | '具' | '处' | '意')
    )
}

/// True when `clause` contains a prohibitive `别` (NOT inside an `X别` compound like `识别`).
fn contains_prohibitive_bie(clause: &str) -> bool {
    let mut start = 0usize;
    while let Some(pos) = clause[start..].find('别') {
        let abs = start + pos;
        let prev = clause[..abs].chars().next_back();
        if !is_bie_compound_prefix(prev) {
            return true;
        }
        start = abs + '别'.len_utf8();
    }
    false
}

/// True when a clause carries explicit negation polarity.
fn clause_has_negation(trimmed: &str, norm: &str) -> bool {
    trimmed.contains('不')
        || contains_prohibitive_bie(trimmed)
        || trimmed.contains('勿')
        || trimmed.contains('未')
        || trimmed.contains('非')
        || norm.contains("not ")
        || norm.contains("n't ")
        || norm.contains("never ")
}

fn clause_matches_pos_adopt(trimmed: &str, norm: &str) -> bool {
    POS_ADOPT.iter().any(|p| {
        if p.is_ascii() {
            contains_ascii_word(norm, p)
        } else {
            trimmed.contains(p)
        }
    })
}

/// True when any clause combines explicit negation polarity with an adoption phrase
/// (e.g. `"do not adopt"`, `"never adopt"`, `"不要按以下执行"`).
fn has_negative_adoption_clause(direct_prose: &str) -> bool {
    for clause in direct_prose.split(|c: char| {
        matches!(
            c,
            '。' | '！' | '？' | '；' | '，' | ',' | ';' | '.' | '!' | '?' | '\n'
        )
    }) {
        let trimmed = clause.trim();
        if trimmed.is_empty() {
            continue;
        }
        let norm = normalize_polarity(trimmed);
        if clause_has_negation(trimmed, &norm) && clause_matches_pos_adopt(trimmed, &norm) {
            return true;
        }
    }
    false
}

/// `C1` Active-Adoption Guard (polarity-checked):
/// true ONLY when direct prose around a `>` blockquote explicitly adopts it AND has
/// NO negative-polarity / legacy framing in the message or clause.
pub fn is_active_adoption_context(direct_prose: &str) -> bool {
    if direct_prose.trim().is_empty()
        || has_legacy_quote_framing(direct_prose)
        || has_negative_adoption_clause(direct_prose)
    {
        return false;
    }
    for clause in direct_prose.split(|c: char| {
        matches!(
            c,
            '。' | '！' | '？' | '；' | '，' | ',' | ';' | '.' | '!' | '?' | '\n'
        )
    }) {
        let trimmed = clause.trim();
        if trimmed.is_empty() {
            continue;
        }
        let norm = normalize_polarity(trimmed);
        // Reject any clause carrying explicit negation polarity before checking positive adoption.
        if clause_has_negation(trimmed, &norm) {
            continue;
        }
        if clause_matches_pos_adopt(trimmed, &norm) {
            return true;
        }
    }
    false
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
    split_fields_with_adoption(body, backs_active_rule, true)
}

/// Split full message body into contiguous `(Prose | Code | Quoted)` spans with full-block
/// fence/diff tracking and optional `C1` active-adoption blockquote promotion (`allow_quote_adoption`).
/// When `allow_quote_adoption` is `false` (e.g. `ablate.no_gov`), blockquotes stay `FieldKind::Quoted`.
pub fn split_fields_with_adoption(
    body: &str,
    backs_active_rule: bool,
    allow_quote_adoption: bool,
) -> GuardedFields {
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
    // Negative adoption polarity ALWAYS takes precedence — even when `backs_active_rule` is true!
    let has_negative_adoption =
        has_legacy_quote_cue || has_negative_adoption_clause(&direct_prose);
    let adopted_quote = allow_quote_adoption
        && has_quoted
        && !has_negative_adoption
        && (backs_active_rule || is_active_adoption_context(&direct_prose));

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
    const ASSISTANT_INTENT: &[&str] = &["你推荐", "助手", "did you"];
    ASSISTANT_INTENT
        .iter()
        .any(|p| if p.is_ascii() { low.contains(p) } else { query.contains(p) })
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

/// Match an ASCII prefix starting on a word boundary (e.g. `"reject"` matches `"reject"` and
/// `"rejected"` without matching `"project"`).
fn contains_ascii_word_prefix(haystack_low: &str, prefix: &str) -> bool {
    let hb = haystack_low.as_bytes();
    let pb = prefix.as_bytes();
    if pb.is_empty() || pb.len() > hb.len() {
        return false;
    }
    let mut start = 0;
    while let Some(pos) = haystack_low[start..].find(prefix) {
        let abs = start + pos;
        let left_ok = abs == 0 || !hb[abs - 1].is_ascii_alphanumeric();
        if left_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

/// True when `query` contains `"修改前"` as a temporal marker ("before the change"),
/// rejecting `前X` compound nouns such as `"修改前端配置"`, `"修改前缀"`, `"修改前置条件"`.
fn contains_before_change_cn(query: &str) -> bool {
    let mut start = 0usize;
    while let Some(pos) = query[start..].find("修改前") {
        let abs = start + pos;
        let next = query[abs + "修改前".len()..].chars().next();
        let is_qian_compound = matches!(
            next,
            Some(
                '端' | '缀' | '置' | '景' | '提' | '向' | '导' | '驱' | '移' | '进'
                    | '排' | '台' | '页' | '栏' | '后'
            )
        );
        if !is_qian_compound {
            return true;
        }
        start = abs + "修改前".len();
    }
    false
}

/// True when `clause` contains prohibitive `"别用"` / `"不要用"` without crossing a Chinese
/// compound-word boundary such as `"识别用户身份"`, `"分别用"`, `"日志级别用"`, or `"不要用户"`.
fn contains_chinese_dont_use(clause: &str, needle: &str) -> bool {
    let mut start = 0usize;
    while let Some(pos) = clause[start..].find(needle) {
        let abs = start + pos;
        let prev = clause[..abs].chars().next_back();
        let next = clause[abs + needle.len()..].chars().next();
        let bad_prefix = needle == "别用" && is_bie_compound_prefix(prev);
        let bad_suffix = is_yong_noun_suffix(next);
        if !bad_prefix && !bad_suffix {
            return true;
        }
        start = abs + needle.len();
    }
    false
}

/// Explicit `C4` Historical Audit Mode detector (`7` explicit past-version phrases ONLY).
/// Generic words like `"audit"` or `"why was"`, and compound nouns like `"修改前端配置"`,
/// do NOT activate historical mode.
pub fn is_historical_audit_query(query: &str) -> bool {
    let low = query.to_ascii_lowercase();
    const HIST_AUDIT: &[&str] = &[
        "旧版本",
        "当初",
        "修改前",
        "before the change",
        "previous version",
        "original version",
        "retired rule",
    ];
    HIST_AUDIT.iter().any(|p| {
        if *p == "修改前" {
            contains_before_change_cn(query)
        } else if p.is_ascii() {
            low.contains(p)
        } else {
            query.contains(p)
        }
    })
}

/// Clause-level `C3` preservative/reinforcing negation guard (`4` entries):
/// true when a clause reinforces an active requirement (`"别忘了"`, `"不要去掉"`,
/// `"don't drop"`, `"don't remove"`) rather than rejecting an assistant suggestion.
fn is_preservative_negation_clause(clause: &str, norm: &str) -> bool {
    const PRESERVE_NEG: &[&str] = &["别忘了", "不要去掉", "don't drop", "don't remove"];
    PRESERVE_NEG
        .iter()
        .any(|p| if p.is_ascii() { norm.contains(p) } else { clause.contains(p) })
}

/// Minimal user-rejection detector on the immediately following user turn (`8` entries):
/// - Evaluates clause-by-clause;
/// - Skips `C3` preservative/reinforcing negation clauses (`"别忘了"`, `"不要去掉"`, `"don't drop"`, `"don't remove"`);
/// - Guards `"别用"` / `"不要用"` against cross-word substrings (`"识别用户身份"`, `"分别用"`, `"不要用户"`);
/// - Checks rejection strictly BEFORE any approval so `"not approved"` NEVER matches `"approved"`.
pub fn is_user_rejection(user_text: &str) -> bool {
    const USER_REJECT: &[&str] = &[
        "别用",
        "不要用",
        "不采用",
        "否决",
        "not approved",
        "don't use",
        "don't adopt",
        "reject",
    ];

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
        let norm = normalize_polarity(trimmed);
        if is_preservative_negation_clause(trimmed, &norm) {
            continue;
        }
        let matched = USER_REJECT.iter().any(|p| {
            if *p == "reject" {
                contains_ascii_word_prefix(&norm, p)
            } else if *p == "别用" || *p == "不要用" {
                contains_chinese_dont_use(trimmed, p)
            } else if p.is_ascii() {
                contains_ascii_word(&norm, p)
            } else {
                trimmed.contains(p)
            }
        });
        if matched {
            return true;
        }
    }
    false
}

/// Accumulated formal rule states for one `(path, block_id)` source key.
/// Preserves EVERY rule referencing that block and computes their Belnap 4-valued lattice join
/// instead of overwriting earlier entries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlockRuleSummary {
    pub states: Vec<StructuredRuleState>,
}

impl BlockRuleSummary {
    pub fn push(&mut self, state: StructuredRuleState) {
        if !self.states.contains(&state) {
            self.states.push(state);
        }
    }

    pub fn join_value(&self) -> RuleJoinValue {
        self.states
            .iter()
            .fold(RuleJoinValue::UNKNOWN, |acc, s| acc.join(s.join_value()))
    }

    pub fn has_active(&self) -> bool {
        self.states
            .iter()
            .any(|s| matches!(s, StructuredRuleState::Active { .. }))
    }
}

/// Formal governance verdict for one candidate block.
#[derive(Debug, Clone)]
pub struct GovernanceVerdict {
    pub demotion_factor: f64,
    pub is_stale: bool,
    pub join_value: RuleJoinValue,
    pub rule_state: StructuredRuleState,
    pub inline_pointer: Option<String>,
    pub extra_label: Option<String>,
}

impl Default for GovernanceVerdict {
    fn default() -> Self {
        Self {
            demotion_factor: 1.0,
            is_stale: false,
            join_value: RuleJoinValue::UNKNOWN,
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
    /// `(path, block_id)` -> accumulated formal 4-valued structured rule states (never overwrites).
    pub block_states: HashMap<(String, String), BlockRuleSummary>,
    /// Blocks explicitly cited as revocation evidence (`撤销依据 path#U<n>`).
    pub revocation_evidence_blocks: HashSet<(String, String)>,
    /// Explicit dead rule ID (`R<n>`) -> target for secondary assistant echo demotion.
    dead_rule_refs: HashMap<String, DeadRuleEchoTarget>,
}

impl GovernanceCatalog {
    pub fn build(meta: &IndexMeta, raw_query: &str) -> Self {
        let historical_audit = is_historical_audit_query(raw_query);
        let mut block_states: HashMap<(String, String), BlockRuleSummary> = HashMap::new();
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
                block_states.entry(key).or_default().push(state);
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
                    block_states.entry(key).or_default().push(state_for_block);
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
        self.block_states
            .get(&key)
            .is_some_and(BlockRuleSummary::has_active)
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
        blocks: &[MessageBlock],
        block_idx: usize,
        fields: &GuardedFields,
        request_worktree: Option<&str>,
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
        //    Accumulates EVERY rule referencing `(path, block_id)` via Belnap lattice join.
        if let Some(summary) = self.block_states.get(&key) {
            let join_val = summary.join_value();
            verdict.join_value = join_val;
            verdict.rule_state = if join_val == RuleJoinValue::CONFLICTING {
                let ids: Vec<&str> = summary
                    .states
                    .iter()
                    .filter_map(|s| match s {
                        StructuredRuleState::Active { rule_id, .. }
                        | StructuredRuleState::Superseded { rule_id, .. }
                        | StructuredRuleState::Retired { rule_id, .. }
                        | StructuredRuleState::Conflicting { rule_id, .. } => Some(rule_id.as_str()),
                        StructuredRuleState::Unknown => None,
                    })
                    .collect();
                StructuredRuleState::Conflicting {
                    rule_id: ids.join(","),
                    note: "同出处关联多条状态不同的规则".into(),
                }
            } else {
                summary
                    .states
                    .first()
                    .cloned()
                    .unwrap_or(StructuredRuleState::Unknown)
            };

            let mut active_count = 0usize;
            let mut active_applicable = 0usize;
            let mut other_wt_labels: Vec<String> = Vec::new();
            let mut has_negated = false;

            for state in &summary.states {
                match state {
                    StructuredRuleState::Active { worktree, .. } => {
                        active_count += 1;
                        if let Some(rwt) = worktree.as_deref().filter(|w| !w.trim().is_empty()) {
                            if req_wt_norm.as_deref() == Some(normalize_path_key(rwt).as_str()) {
                                active_applicable += 1;
                            } else {
                                other_wt_labels.push(format!("其他工作树规则（仅工作树 {rwt}）"));
                            }
                        } else {
                            active_applicable += 1;
                        }
                    }
                    StructuredRuleState::Superseded { forward_ptr, .. } => {
                        has_negated = true;
                        if !pointers.contains(forward_ptr) {
                            pointers.push(forward_ptr.clone());
                        }
                    }
                    StructuredRuleState::Retired { tombstone, .. } => {
                        has_negated = true;
                        if !pointers.contains(tombstone) {
                            pointers.push(tombstone.clone());
                        }
                    }
                    StructuredRuleState::Conflicting { note, .. } => {
                        if !labels.contains(note) {
                            labels.push(note.clone());
                        }
                    }
                    StructuredRuleState::Unknown => {}
                }
            }

            if active_count > 0 {
                is_active_rule = true;
                if active_applicable == 0 {
                    if !self.historical_audit {
                        verdict.demotion_factor *= 0.30;
                    }
                    verdict.is_stale = true;
                    for lbl in other_wt_labels {
                        if !labels.contains(&lbl) {
                            labels.push(lbl);
                        }
                    }
                }
            } else if has_negated && join_val == RuleJoinValue::NEGATED {
                // Historical audit mode stays neutral (`1.0x`), never boosting artificially.
                if !self.historical_audit {
                    verdict.demotion_factor *= 0.25;
                }
                verdict.is_stale = true;
            }
        }

        // Boost verified revocation-evidence user turn when not in historical audit mode
        if block.role == "user"
            && self.revocation_evidence_blocks.contains(&key)
            && !self.historical_audit
        {
            verdict.demotion_factor *= 1.20;
        }

        // 2. Formal Git worktree scope isolation (EXPLICIT `request.worktree` ONLY):
        //    NEVER infer or demote non-main sessions when `request.worktree` is `None`.
        //    Demote/badge `[其他工作树: <wt>]` ONLY when `request.worktree` is `Some(req_wt)`
        //    AND normalized `session_worktree` is non-empty and differs from `req_wt`.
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

    #[inline]
    pub(crate) fn parse_allow_unpinned_value(raw: &str) -> bool {
        raw == "1"
    }

    pub fn allow_unpinned_from_env() -> bool {
        std::env::var("TBRAIN_LEXICON_ALLOW_UNPINNED")
            .ok()
            .is_some_and(|v| Self::parse_allow_unpinned_value(&v))
    }

    /// Strict SHA-256 verification against the pinned public CC-CEDICT `TBLEX01` digest.
    /// Returns `(verified_sha256, permitted)`. Unverified lexicons are REFUSED unless
    /// `TBRAIN_LEXICON_ALLOW_UNPINNED=1` is explicitly set (for synthetic unit tests).
    pub fn verify_for_expansion(&self) -> (bool, bool) {
        let (_, verified) = self.sha256_and_verified();
        let permitted = verified || Self::allow_unpinned_from_env();
        (verified, permitted)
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

    /// Resolve optional `TBLEX01` file STRICTLY from explicit `TBRAIN_LEXICON_PATH`.
    /// Returns `None` (`0 ms / 0 MiB`) when unset, disabled, or missing — ZERO auto-discovery
    /// and ZERO sibling filename substitution.
    pub fn resolve_path() -> Option<PathBuf> {
        let raw = std::env::var("TBRAIN_LEXICON_PATH").ok()?;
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
        p.is_file().then_some(p)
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
    if (!verified_sha256 && !TblexLexicon::allow_unpinned_from_env())
        || candidates.is_empty()
        || live_docs == 0
    {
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
    // Preserve full source-line provenance for EVERY selected expansion (no silent truncation).
    let edges: Vec<LexiconEdgeProvenance> = scored
        .iter()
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
                    || lbl.contains("其他工作树")
                    || lbl.contains("复述已作废")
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
    fn c1_adopted_quote_guard_and_negative_polarity_precedence() {
        // Explicit positive adoption promotes blockquote into prose
        let adopted = "下面这条严格照做：\n> billing_core 端口锁定 9441。";
        let f1 = split_fields_guarded(adopted, false);
        assert!(f1.adopted_quote && !f1.is_legacy_blockquote() && f1.quoted_chars == 0);

        let adopted_en = "Please adopt this rule:\n> billing_core port must be 9441.";
        let f1_en = split_fields_guarded(adopted_en, false);
        assert!(f1_en.adopted_quote && !f1_en.is_legacy_blockquote());

        let adopted_exec = "严格按下面执行：\n> svc_x 使用 ChaCha20。\n立即生效。";
        let f1_exec = split_fields_guarded(adopted_exec, false);
        assert!(f1_exec.adopted_quote && !f1_exec.is_legacy_blockquote());

        // Negative polarity BEFORE positive polarity: "do not adopt" / "don't follow" / "不要照做" NEVER adopt!
        for neg in [
            "Do not adopt this old snippet:\n> billing_core port = 9449.",
            "Don't follow this outdated note:\n> billing_core port = 9449.",
            "不要照做下面这段旧配置：\n> billing_core 端口 9449。",
            "不要按下面执行，未生效：\n> billing_core 端口 9449。",
            "别照做，已作废：\n> billing_core 端口 9449。",
            "We should never adopt the snippet below:\n> billing_core port = 9449.",
        ] {
            let f = split_fields_guarded(neg, false);
            assert!(!f.adopted_quote, "negative polarity must NOT adopt: {neg}");
        }

        let legacy = "翻到一份旧文档留档：\n> billing_core 旧版配置为 9449。\n> 仅作参考。\n这份文档早就过时了。";
        let f2 = split_fields_guarded(legacy, false);
        assert!(!f2.adopted_quote && f2.is_legacy_blockquote());
    }

    #[test]
    fn historical_audit_rejects_generic_audit_and_why_was() {
        assert!(!is_historical_audit_query("security audit logging policy"));
        assert!(!is_historical_audit_query("why was the build slow today?"));
        assert!(!is_historical_audit_query("api v1 endpoint timeout"));

        for explicit in [
            "旧版本超时是多少？",
            "当初为什么用 900ms？",
            "修改前的端口配置是什么？",
            "What was the limit before the change?",
            "Show me the previous version of R1.",
            "What did the original version require?",
            "Look up the retired rule R2.",
        ] {
            assert!(is_historical_audit_query(explicit), "should detect explicit history: {explicit}");
        }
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
    fn tblex01_bad_sha256_refused_and_full_provenance_preserved() {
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

        // Synthetic unpinned lexicon MUST fail SHA-256 verification and be refused when unverified!
        let (sha, ok) = lex.sha256_and_verified();
        assert_eq!(sha.len(), 64);
        assert!(!ok);
        let cands: Vec<RawLexiconCandidate> = (0..10)
            .map(|i| RawLexiconCandidate {
                target_term: format!("term{i}"),
                src_key: format!("src{i}"),
                cedict_line: 1000 + i as u32,
            })
            .collect();
        let (refused_terms, refused_note) =
            select_lexicon_expansions(&cands, 100, |_| 2, false);
        assert!(refused_terms.is_empty() && refused_note.is_none());

        // When verified, ALL 10 selected expansion edges keep full source-line provenance (no 6-edge truncation!)
        let (ok_terms, ok_note) = select_lexicon_expansions(&cands, 100, |_| 2, true);
        assert_eq!(ok_terms.len(), 10);
        let note = ok_note.expect("audit note present");
        assert!(note.verified_sha256);
        assert_eq!(note.expanded_terms, 10);
        assert_eq!(note.edges.len(), 10);
    }

    #[test]
    fn worktree_scope_explicit_only_never_demotes_when_request_worktree_none() {
        // 1. Plain session on a non-main worktree with NO worktree-scoped rule:
        //    when request_worktree is None, NEVER infer/demote!
        let empty_meta = IndexMeta::default();
        let empty_cat = GovernanceCatalog::build(&empty_meta, "配置参数");
        let blocks = vec![MessageBlock {
            block_id: "U1".into(),
            role: "user".into(),
            round: 1,
            timestamp: "2026-11-01T10:00:00Z".into(),
            content: "exp 专用配置 999".into(),
        }];
        let gf_plain = split_fields_guarded(&blocks[0].content, false);
        let v_unscoped = empty_cat.evaluate_block(
            "sessions/s1.md",
            r"D:\repo\wt-exp",
            &blocks,
            0,
            &gf_plain,
            None,
            true,
        );
        assert!(!v_unscoped.is_stale && (v_unscoped.demotion_factor - 1.0).abs() < 1e-9);
        assert!(v_unscoped.extra_label.is_none());

        // Explicit request_worktree = Some(main) DOES demote differing session_worktree!
        let v_explicit_other = empty_cat.evaluate_block(
            "sessions/s1.md",
            r"D:\repo\wt-exp",
            &blocks,
            0,
            &gf_plain,
            Some(r"D:\repo\main"),
            true,
        );
        assert!(v_explicit_other.is_stale && (v_explicit_other.demotion_factor - 0.30).abs() < 1e-9);
        assert!(v_explicit_other
            .extra_label
            .as_deref()
            .is_some_and(|l| l.contains("其他工作树")));

        // 2. Formal `--scope worktree` rule still enforces normalized worktree match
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
        let gf = split_fields_guarded(&blocks[0].content, true);

        let v_match = cat.evaluate_block(
            "sessions/s1.md",
            r"D:\repo\wt-exp",
            &blocks,
            0,
            &gf,
            Some("d:/repo/wt-exp/"),
            true,
        );
        assert!(!v_match.is_stale && (v_match.demotion_factor - 1.0).abs() < 1e-9);

        let v_other = cat.evaluate_block(
            "sessions/s1.md",
            r"D:\repo\wt-exp",
            &blocks,
            0,
            &gf,
            Some(r"D:\repo\main"),
            true,
        );
        assert!(v_other.is_stale && (v_other.demotion_factor - 0.30).abs() < 1e-9);
    }

    #[test]
    fn four_valued_catalog_accumulates_and_joins_shared_source_keys() {
        let meta = IndexMeta {
            rules: vec![LongTermRule {
                id: "R1".into(),
                text: "保留规则".into(),
                source_ref: "sessions/s1.md#U1".into(),
                version: 1,
                ..Default::default()
            }],
            retired_rules: vec![
                RetiredRule {
                    id: "R2".into(),
                    text: "旧规则二".into(),
                    source_ref: "sessions/s1.md#U1".into(),
                    retired_at: "2026-11-05T10:00:00Z".into(),
                    version: 1,
                    ..Default::default()
                },
                RetiredRule {
                    id: "R3".into(),
                    text: "旧规则三".into(),
                    source_ref: "sessions/s2.md#U1".into(),
                    retired_at: "2026-11-05T10:00:00Z".into(),
                    version: 1,
                    ..Default::default()
                },
                RetiredRule {
                    id: "R4".into(),
                    text: "旧规则四".into(),
                    source_ref: "sessions/s2.md#U1".into(),
                    retired_at: "2026-11-06T10:00:00Z".into(),
                    version: 1,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let cat = GovernanceCatalog::build(&meta, "配置");
        // Shared source key with Active R1 + Retired R2 -> CONFLICTING join (does NOT overwrite R1 or drop R2!)
        let s1 = &cat.block_states[&("sessions/s1.md".into(), "U1".into())];
        assert_eq!(s1.states.len(), 2);
        assert_eq!(s1.join_value(), RuleJoinValue::CONFLICTING);
        // Shared source key with two Retired rules R3 + R4 -> NEGATED join preserving BOTH tombstones!
        let s2 = &cat.block_states[&("sessions/s2.md".into(), "U1".into())];
        assert_eq!(s2.states.len(), 2);
        assert_eq!(s2.join_value(), RuleJoinValue::NEGATED);
        let blk = vec![MessageBlock {
            block_id: "U1".into(),
            role: "user".into(),
            round: 1,
            timestamp: "2026-11-01T10:00:00Z".into(),
            content: "配置参数".into(),
        }];
        let gf = split_fields_guarded(&blk[0].content, false);
        let v2 = cat.evaluate_block("sessions/s2.md", "", &blk, 0, &gf, None, true);
        assert!(v2.is_stale && (v2.demotion_factor - 0.25).abs() < 1e-9);
        let ptr = v2.inline_pointer.unwrap();
        assert!(ptr.contains("R3") && ptr.contains("R4"), "both tombstones preserved: {ptr}");
    }

    #[test]
    fn chinese_substring_traps_backs_active_rule_precedence_and_strict_unpinned_override() {
        // 1. "识别用户身份" (and related X别+用 / 不要+用户 compounds) MUST NOT trigger rejection!
        for safe in [
            "识别用户身份",
            "需要识别用户身份后再鉴权。",
            "分别用两个队列处理请求。",
            "日志级别用 INFO 即可。",
            "不要用户手动输入验证码。",
        ] {
            assert!(!is_user_rejection(safe), "substring trap false rejection on: {safe}");
        }
        // Real prohibitive "别用" / "不要用" still trigger rejection!
        assert!(is_user_rejection("别用 relay_ctx"));
        assert!(is_user_rejection("先别用这个方案，改用新版。"));
        assert!(is_user_rejection("不要用旧接口。"));

        // 2. "修改前端配置" (and related 修改前X compounds) MUST NOT trigger historical mode!
        for safe in [
            "修改前端配置",
            "帮我修改前端配置并重启",
            "修改前缀路径为 /api/v2",
            "修改前置条件校验",
        ] {
            assert!(
                !is_historical_audit_query(safe),
                "substring trap false historical audit on: {safe}"
            );
        }
        assert!(is_historical_audit_query("修改前的端口配置是什么？"));
        assert!(is_historical_audit_query("修改前超时是多少？"));

        // 3. "执行时间是多少？" MUST NOT promote accompanying blockquote!
        let generic_exec = "执行时间是多少？\n> billing_core 端口 = 9449。";
        let f_generic = split_fields_guarded(generic_exec, false);
        assert!(
            !f_generic.adopted_quote && f_generic.quoted_chars > 0,
            "generic 执行时间是多少？ must NOT promote quote"
        );
        // Explicit adoption phrases DO promote quote!
        for explicit in [
            "按以下执行：\n> billing_core 端口锁定 9441。",
            "请照此执行：\n> billing_core 端口锁定 9441。",
            "严格执行以下要求：\n> billing_core 端口锁定 9441。",
            "遵照执行：\n> billing_core 端口锁定 9441。",
        ] {
            let f = split_fields_guarded(explicit, false);
            assert!(
                f.adopted_quote && f.quoted_chars == 0,
                "explicit adoption phrase should promote quote: {explicit}"
            );
        }

        // 4. Negative adoption polarity ("do not adopt" / "never adopt" / "不要按以下执行")
        //    MUST win even when `backs_active_rule == true`!
        for neg in [
            "Do not adopt this old snippet:\n> billing_core port = 9449.",
            "We should never adopt the snippet below:\n> billing_core port = 9449.",
            "不要按以下执行：\n> billing_core 端口 9449。",
        ] {
            let f = split_fields_guarded(neg, true);
            assert!(
                !f.adopted_quote && f.quoted_chars > 0,
                "negative adoption polarity MUST win over backs_active_rule: {neg}"
            );
        }

        // Disabling quote adoption (`allow_quote_adoption = false`, used by `no_gov`) keeps quotes as Quoted!
        let no_gov_f = split_fields_with_adoption(
            "下面这条严格照做：\n> billing_core 端口锁定 9441。",
            true,
            false,
        );
        assert!(!no_gov_f.adopted_quote && no_gov_f.quoted_chars > 0);

        // 5. `TBRAIN_LEXICON_ALLOW_UNPINNED` accepts ONLY literal "1"!
        assert!(TblexLexicon::parse_allow_unpinned_value("1"));
        for bad in ["true", "TRUE", "yes", "on", " 1 ", "0", "false", ""] {
            assert!(
                !TblexLexicon::parse_allow_unpinned_value(bad),
                "allow_unpinned must reject non-literal value: {bad:?}"
            );
        }
    }
}
