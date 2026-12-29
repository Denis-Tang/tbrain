//! Pure-Rust disposable segmented search index (`S1_v2 / tbrain-segidx`) under `<project_root>/state/segidx/`.
//!
//! Architectural guarantees:
//! - 100% pure Rust, zero external C/FFI crates (built-in Castagnoli CRC32C & LEB128 varints).
//! - Completely disposable derived cache: authoritative truth remains `sessions/**/*.md`. If missing,
//!   corrupted, or `TBRAIN_SEGIDX=off`, search falls back or deterministically rebuilds from Markdown.
//! - True Size-Tiered LSM Compaction (`tier = floor(log4(max(1, doc_count / 32)))`, merges >=4 same-tier segs).
//! - True Streaming Chunked Rebuild (`1,000` sessions/chunk) + Streaming K-Way Segment Merger (`<256 MiB` Peak WS).
//! - Matched durability (`sync_data()` on WAL/journal appends, `sync_all()` on segments & dual-slot manifests).
//! - ZERO delete-before-rename anywhere: monotonic `seg_id` & `jrn_epoch`, alternating `manifest_{a,b}.bin`;
//!   obsolete files deleted ONLY AFTER the new dual-slot manifest is synced.
//! - Idempotent epoch WAL replay with canonical `(session_id, block_id)` deduplication & `WAL_OP_SESSION_COMMIT`,
//!   eliminating equal-doc-count edit duplicate-replay windows across mid-transaction crashes.
//! - Strict corruption propagation: corrupt posting blocks always return `Err` (never silently skipped).
//! - Reuses `tbrain-core`'s REAL `crate::storage::parse_session_with_spans_light()`, `crate::text::tokenize()`,
//!   and `crate::temporal::mentions()` so 100% of Tbrain's bilingual temporal & Markdown contracts stay intact.

use crate::origin::NOTICE;
use crate::storage::{
    parse_flexible_timestamp, parse_session_with_spans_light, Damage, IndexMeta, LongTermRule,
    MessageBlock, ProjectStore, RetiredRule, SessionIndexEntry,
};
use crate::temporal;
use crate::text::{stop_word, tokenize};
use anyhow::{anyhow, Context, Result};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

// ---------------------------------------------------------------------------
// Format constants

const MANIFEST_MAGIC: &[u8; 8] = b"TBMNF003";
const SEG_MAGIC: &[u8; 8] = b"TBSEG003";
const WAL_FRAME_MAGIC: u32 = 0x5442_5733; // "TBW3"
const JRN_FRAME_MAGIC: u32 = 0x5442_4A33; // "TBJ3"
const PEND_FRAME_MAGIC: u32 = 0x5442_5033; // "TBP3"

const BLOCK_SIZE: usize = 64;
const TERM_STRIDE: usize = 64;
const WAL_COMPACT_DOCS: usize = 32;
const WAL_COMPACT_BYTES: u64 = 512 * 1024;
const TIER_FANOUT: usize = 4;
const REBUILD_CHUNK_SESSIONS: usize = 1_000;

const WAL_OP_ADD_DOC: u8 = 1;
const WAL_OP_TOMBSTONE_DOC: u8 = 2;
const WAL_OP_SESSION_COMMIT: u8 = 3;

const JRN_OP_UPSERT_SESSION: u8 = 1;
const JRN_OP_APPEND_DOC: u8 = 2;
const JRN_OP_DELETE_SESSION: u8 = 3;
const JRN_OP_UPDATE_TITLE: u8 = 4;

const PEND_OP_ADD_SESSION: u8 = 1;
const PEND_OP_UPDATE_TITLE: u8 = 2;

const BMW_HDR_BYTES: usize = 45;
const SEG_DOC_FIXED_BYTES: usize = 60;
const DOC_NORM_BYTES: usize = 24;

// Fielded BM25F constants (matching S1_v2 / Track 1)
pub const W_PROSE: f64 = 5.0;
pub const W_CODE: f64 = 1.0;
pub const W_QUOTED: f64 = 2.0;
pub const B_PROSE: f64 = 0.75;
pub const B_CODE: f64 = 0.50;
pub const B_QUOTED: f64 = 0.75;
pub const K1_BM25F: f64 = 1.2;
pub const ROLE_USER_MULT: f64 = 1.25;
pub const ROLE_ASST_MULT: f64 = 0.85;
pub const TIME_BOOST_BM25F: f64 = 4.0;

// ---------------------------------------------------------------------------
// Pure-Rust Castagnoli CRC32C (0x82F63B78 reflected, 256-entry lookup table)

fn crc32c_table() -> &'static [u32; 256] {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let mut crc = i as u32;
            for _ in 0..8 {
                if (crc & 1) != 0 {
                    crc = (crc >> 1) ^ 0x82F6_3B78;
                } else {
                    crc >>= 1;
                }
            }
            *slot = crc;
        }
        t
    })
}

#[inline]
pub(crate) fn crc32c_append(prev: u32, data: &[u8]) -> u32 {
    let table = crc32c_table();
    let mut crc = !prev;
    for &b in data {
        crc = table[((crc ^ b as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    !crc
}

#[inline]
pub(crate) fn crc32c(data: &[u8]) -> u32 {
    crc32c_append(0, data)
}

// ---------------------------------------------------------------------------
// Compact LEB128 varint & delta-coded posting list codec

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Posting {
    pub doc_id: u32,
    pub tf_prose: u16,
    pub tf_code: u16,
    pub tf_quoted: u16,
}

#[inline]
pub(crate) fn write_uvarint(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let mut b = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
            out.push(b);
        } else {
            out.push(b);
            break;
        }
    }
}

#[inline]
pub(crate) fn read_uvarint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() && shift < 64 {
        let b = buf[*pos];
        *pos += 1;
        val |= ((b & 0x7f) as u64) << shift;
        if (b & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
    }
    None
}

fn encode_postings(postings: &[Posting], out: &mut Vec<u8>) {
    write_uvarint(postings.len() as u64, out);
    let mut prev = 0u32;
    for p in postings {
        let delta = p.doc_id.saturating_sub(prev);
        prev = p.doc_id;
        let mut mask = 0u8;
        if p.tf_prose > 0 {
            mask |= 1;
        }
        if p.tf_code > 0 {
            mask |= 2;
        }
        if p.tf_quoted > 0 {
            mask |= 4;
        }
        write_uvarint(((delta as u64) << 3) | (mask as u64), out);
        if p.tf_prose > 0 {
            write_uvarint((p.tf_prose - 1) as u64, out);
        }
        if p.tf_code > 0 {
            write_uvarint((p.tf_code - 1) as u64, out);
        }
        if p.tf_quoted > 0 {
            write_uvarint((p.tf_quoted - 1) as u64, out);
        }
    }
}

fn decode_postings(buf: &[u8], out: &mut Vec<Posting>) -> Result<()> {
    let mut pos = 0usize;
    let count = read_uvarint(buf, &mut pos).ok_or_else(|| anyhow!("corrupt postings count"))?;
    if count as usize > buf.len().saturating_add(1) {
        return Err(anyhow!("corrupt postings count overflow: {count}"));
    }
    out.reserve(count as usize);
    let mut prev = 0u32;
    for _ in 0..count {
        let tagged = read_uvarint(buf, &mut pos).ok_or_else(|| anyhow!("corrupt postings delta"))?;
        let delta = (tagged >> 3) as u32;
        let mask = (tagged & 0x7) as u8;
        let doc_id = prev.wrapping_add(delta);
        prev = doc_id;
        let tf_prose = if (mask & 1) != 0 {
            let v = read_uvarint(buf, &mut pos).ok_or_else(|| anyhow!("corrupt tf_prose"))?;
            (v + 1).min(u16::MAX as u64) as u16
        } else {
            0
        };
        let tf_code = if (mask & 2) != 0 {
            let v = read_uvarint(buf, &mut pos).ok_or_else(|| anyhow!("corrupt tf_code"))?;
            (v + 1).min(u16::MAX as u64) as u16
        } else {
            0
        };
        let tf_quoted = if (mask & 4) != 0 {
            let v = read_uvarint(buf, &mut pos).ok_or_else(|| anyhow!("corrupt tf_quoted"))?;
            (v + 1).min(u16::MAX as u64) as u16
        } else {
            0
        };
        out.push(Posting {
            doc_id,
            tf_prose,
            tf_code,
            tf_quoted,
        });
    }
    if pos != buf.len() {
        return Err(anyhow!("corrupt postings trailing bytes"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Structural field splitter (reused by search.rs & Tracks 1-4) + real Tbrain tokenizer & temporal

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Prose,
    Code,
    Quoted,
}

#[derive(Debug, Clone)]
pub struct FieldSpan {
    pub start: usize,
    pub end: usize,
    pub kind: FieldKind,
}

/// Split decoded message text into `prose`, fenced `code`, and blockquote `quoted` spans.
pub fn split_fields_with_spans(body: &str) -> (String, String, String, Vec<FieldSpan>) {
    let mut prose = String::with_capacity(body.len().min(2048));
    let mut code = String::new();
    let mut quoted = String::new();
    let mut spans = Vec::new();

    let mut in_fence = false;
    let mut offset = 0usize;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let line_len = line.len();
        let kind = if trimmed.starts_with("```") {
            in_fence = !in_fence;
            FieldKind::Code
        } else if in_fence {
            FieldKind::Code
        } else if trimmed.starts_with('>') {
            FieldKind::Quoted
        } else {
            FieldKind::Prose
        };
        match kind {
            FieldKind::Prose => prose.push_str(line),
            FieldKind::Code => code.push_str(line),
            FieldKind::Quoted => quoted.push_str(line),
        }
        spans.push(FieldSpan {
            start: offset,
            end: offset + line_len,
            kind,
        });
        offset += line_len;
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
        match kind {
            FieldKind::Prose => prose.push_str(tail),
            FieldKind::Code => code.push_str(tail),
            FieldKind::Quoted => quoted.push_str(tail),
        }
        spans.push(FieldSpan {
            start: offset,
            end: body.len(),
            kind,
        });
    }
    // C1 active-adoption guard: promote explicitly adopted blockquotes into `prose`
    if !quoted.is_empty() && crate::r2_unified::is_active_adoption_context(&prose) {
        prose.push('\n');
        prose.push_str(&quoted);
        quoted.clear();
        for sp in &mut spans {
            if sp.kind == FieldKind::Quoted {
                sp.kind = FieldKind::Prose;
            }
        }
    }
    (prose, code, quoted, spans)
}

/// Extract non-code (`prose` + `quoted`) slices of `body` so temporal scanning skips fenced logs/code.
pub(crate) fn non_code_text(body: &str) -> String {
    if !body.contains("```") {
        return body.to_string();
    }
    let mut out = String::with_capacity(body.len());
    let mut in_fence = false;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            out.push('\n');
        } else if !in_fence {
            out.push_str(line);
        } else {
            out.push('\n');
        }
    }
    out
}

#[inline]
pub(crate) fn naive_date_to_day(d: NaiveDate) -> i32 {
    let epoch = NaiveDate::from_ymd_opt(1970, 1, 1).expect("unix epoch valid");
    (d - epoch).num_days().clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

/// Extract discrete event-date intervals using Tbrain's REAL `temporal::mentions()` on prose & quoted fields.
fn extract_intervals_tbrain(timestamp: &str, role: &str, prose: &str, quoted: &str) -> Vec<(i32, i32)> {
    let mut set: BTreeSet<(i32, i32)> = BTreeSet::new();
    let Some(dt) = parse_flexible_timestamp(timestamp) else {
        return Vec::new();
    };
    let utc_date = dt.date_naive();
    let said_day = naive_date_to_day(utc_date);
    set.insert((said_day, said_day));

    if role == "user" {
        for field in [prose, quoted] {
            if field.trim().is_empty() {
                continue;
            }
            for m in temporal::mentions(field, utc_date) {
                if (m.span.end - m.span.start).num_days() <= 31 {
                    let s = naive_date_to_day(m.span.start);
                    let e = naive_date_to_day(m.span.end);
                    set.insert((s, e));
                }
            }
        }
    }
    set.into_iter().collect()
}

struct FieldedTokens {
    terms: Vec<(String, u16, u16, u16)>,
    dl_prose: u32,
    dl_code: u32,
    dl_quoted: u32,
}

/// Fielded tokenization using Tbrain's REAL `crate::text::tokenize(field, true, ...)`.
fn tokenize_fields_tbrain(prose: &str, code: &str, quoted: &str) -> FieldedTokens {
    let mut map: BTreeMap<String, (u16, u16, u16)> = BTreeMap::new();
    let mut dl_prose = 0u32;
    let mut dl_code = 0u32;
    let mut dl_quoted = 0u32;

    tokenize(prose, true, |term, _| {
        if !stop_word(&term) {
            dl_prose = dl_prose.saturating_add(1);
        }
        let e = map.entry(term).or_insert((0, 0, 0));
        e.0 = e.0.saturating_add(1);
    });
    tokenize(code, true, |term, _| {
        if !stop_word(&term) {
            dl_code = dl_code.saturating_add(1);
        }
        let e = map.entry(term).or_insert((0, 0, 0));
        e.1 = e.1.saturating_add(1);
    });
    tokenize(quoted, true, |term, _| {
        if !stop_word(&term) {
            dl_quoted = dl_quoted.saturating_add(1);
        }
        let e = map.entry(term).or_insert((0, 0, 0));
        e.2 = e.2.saturating_add(1);
    });

    // Preserve compound identifiers (`snake_case`/`kebab-case`/`dot.path`/`CamelCase`) without
    // altering `dl_*` norms so `segidx` supports O(1) exact compound-ID lookups.
    let mut add_compound = |field: &str, slot: usize| {
        crate::text::extract_compound_ids(field, |term, _| {
            if !term.bytes().all(|b| b.is_ascii_alphanumeric())
                || crate::text::english_stem(&term) != term
            {
                let e = map.entry(term).or_insert((0, 0, 0));
                match slot {
                    0 => e.0 = e.0.saturating_add(1),
                    1 => e.1 = e.1.saturating_add(1),
                    _ => e.2 = e.2.saturating_add(1),
                }
            }
        });
    };
    add_compound(prose, 0);
    add_compound(code, 1);
    add_compound(quoted, 2);

    FieldedTokens {
        terms: map.into_iter().map(|(k, (a, b, c))| (k, a, b, c)).collect(),
        dl_prose,
        dl_code,
        dl_quoted,
    }
}

#[inline]
pub(crate) fn file_stat(path: &Path) -> Result<(u64, u64)> {
    let meta = fs::metadata(path)?;
    let size = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    Ok((size, mtime_ns))
}

#[inline]
fn intervals_overlap(intervals: &[(i32, i32)], lo: i32, hi: i32) -> bool {
    intervals.iter().any(|&(s, e)| s <= hi && e >= lo)
}

// ---------------------------------------------------------------------------
// Scoring formulas (both Unified Tbrain BM25 and Fielded BM25F with sound BMW bounds)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScoringMode {
    /// Tbrain unified corpus-wide BM25 (`k1=1.5, b=0.75`, BUG-3 fix).
    UnifiedBm25,
    /// S1_v2 / Track-1 fielded BM25F (`prose` 5.0x, `code` log1p 1.0x, `quoted` 2.0x).
    FieldedBm25f,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CorpusStats {
    pub live_docs: u64,
    pub sum_dl_prose: u64,
    pub sum_dl_code: u64,
    pub sum_dl_quoted: u64,
}

impl CorpusStats {
    #[inline]
    pub fn avgdl_prose(&self) -> f64 {
        (self.sum_dl_prose as f64 / self.live_docs.max(1) as f64).max(1.0)
    }
    #[inline]
    pub fn avgdl_code(&self) -> f64 {
        (self.sum_dl_code as f64 / self.live_docs.max(1) as f64).max(1.0)
    }
    #[inline]
    pub fn avgdl_quoted(&self) -> f64 {
        (self.sum_dl_quoted as f64 / self.live_docs.max(1) as f64).max(1.0)
    }
    #[inline]
    pub fn avgdl_total(&self) -> f64 {
        let sum = self
            .sum_dl_prose
            .saturating_add(self.sum_dl_code)
            .saturating_add(self.sum_dl_quoted);
        (sum as f64 / self.live_docs.max(1) as f64).max(1.0)
    }
}

#[inline]
pub fn bm25_idf(live_docs: u64, df: u64) -> f64 {
    let n = live_docs.max(1) as f64;
    let d = df.min(live_docs) as f64;
    (1.0 + (n - d + 0.5) / (d + 0.5)).ln()
}

#[inline]
pub fn bm25_unified_term_score(idf: f64, tf_total: u32, dl_total: u32, avgdl_total: f64) -> f64 {
    if tf_total == 0 {
        return 0.0;
    }
    let tf = tf_total as f64;
    let norm = 1.5 * (0.25 + 0.75 * dl_total as f64 / avgdl_total);
    idf * tf * 2.5 / (tf + norm)
}

#[inline]
pub fn bm25f_term_score(
    idf: f64,
    tf_prose: u16,
    tf_code: u16,
    tf_quoted: u16,
    dl_prose: u32,
    dl_code: u32,
    dl_quoted: u32,
    avgdl_prose: f64,
    avgdl_code: f64,
    avgdl_quoted: f64,
) -> f64 {
    let mut tf_tilde = 0.0f64;
    if tf_prose > 0 {
        let norm_p = (1.0 - B_PROSE) + B_PROSE * (dl_prose as f64 / avgdl_prose);
        tf_tilde += W_PROSE * (tf_prose as f64 / norm_p);
    }
    if tf_code > 0 {
        let norm_c = (1.0 - B_CODE) + B_CODE * (dl_code as f64 / avgdl_code);
        tf_tilde += W_CODE * ((1.0 + tf_code as f64).ln() / norm_c);
    }
    if tf_quoted > 0 {
        let norm_q = (1.0 - B_QUOTED) + B_QUOTED * (dl_quoted as f64 / avgdl_quoted);
        tf_tilde += W_QUOTED * (tf_quoted as f64 / norm_q);
    }
    if tf_tilde <= 0.0 {
        return 0.0;
    }
    idf * (tf_tilde * (K1_BM25F + 1.0)) / (tf_tilde + K1_BM25F)
}

#[inline]
fn role_mult_bm25f(role: u8) -> f64 {
    if role == 1 {
        ROLE_USER_MULT
    } else {
        ROLE_ASST_MULT
    }
}

#[inline]
fn block_upper_bound(
    mode: ScoringMode,
    idf: f64,
    h: &BmwBlockHeader,
    stats: &CorpusStats,
) -> f64 {
    match mode {
        ScoringMode::UnifiedBm25 => {
            bm25_unified_term_score(idf, h.max_tf_total as u32, h.min_dl_total, stats.avgdl_total())
                + 1e-9
        }
        ScoringMode::FieldedBm25f => {
            let raw = bm25f_term_score(
                idf,
                h.max_tf_p,
                h.max_tf_c,
                h.max_tf_q,
                h.min_dl_p,
                h.min_dl_c,
                h.min_dl_q,
                stats.avgdl_prose(),
                stats.avgdl_code(),
                stats.avgdl_quoted(),
            );
            let role_max = if h.has_user {
                ROLE_USER_MULT
            } else {
                ROLE_ASST_MULT
            };
            raw * role_max + 1e-9
        }
    }
}

#[inline]
fn term_score(
    mode: ScoringMode,
    idf: f64,
    tf_p: u16,
    tf_c: u16,
    tf_q: u16,
    dl_p: u32,
    dl_c: u32,
    dl_q: u32,
    stats: &CorpusStats,
) -> f64 {
    match mode {
        ScoringMode::UnifiedBm25 => {
            let tf_tot = (tf_p as u32)
                .saturating_add(tf_c as u32)
                .saturating_add(tf_q as u32);
            let dl_tot = dl_p.saturating_add(dl_c).saturating_add(dl_q);
            bm25_unified_term_score(idf, tf_tot, dl_tot, stats.avgdl_total())
        }
        ScoringMode::FieldedBm25f => bm25f_term_score(
            idf,
            tf_p,
            tf_c,
            tf_q,
            dl_p,
            dl_c,
            dl_q,
            stats.avgdl_prose(),
            stats.avgdl_code(),
            stats.avgdl_quoted(),
        ),
    }
}

// ---------------------------------------------------------------------------
// On-disk structs: Manifest, SegMeta, BmwBlockHeader, SegDocFixed, DocNorm

#[derive(Debug, Clone, Copy)]
struct SegMeta {
    seg_id: u64,
    doc_count: u32,
    min_doc_id: u32,
    max_doc_id: u32,
}

#[inline]
fn tier_of(doc_count: u32) -> u32 {
    let units = (doc_count / (WAL_COMPACT_DOCS as u32)).max(1);
    (31 - units.leading_zeros()) / 2
}

#[derive(Debug, Clone)]
struct Manifest {
    generation: u64,
    wal_epoch: u64,
    jrn_epoch: u64,
    next_doc_id: u32,
    next_seg_id: u64,
    live_docs: u64,
    sum_dl_prose: u64,
    sum_dl_code: u64,
    sum_dl_quoted: u64,
    segments: Vec<SegMeta>,
    tombstones: Vec<u32>,
}

impl Manifest {
    fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(88 + self.segments.len() * 20 + self.tombstones.len() * 4);
        b.extend_from_slice(MANIFEST_MAGIC);
        b.extend_from_slice(&self.generation.to_le_bytes());
        b.extend_from_slice(&self.wal_epoch.to_le_bytes());
        b.extend_from_slice(&self.jrn_epoch.to_le_bytes());
        b.extend_from_slice(&self.next_doc_id.to_le_bytes());
        b.extend_from_slice(&self.next_seg_id.to_le_bytes());
        b.extend_from_slice(&self.live_docs.to_le_bytes());
        b.extend_from_slice(&self.sum_dl_prose.to_le_bytes());
        b.extend_from_slice(&self.sum_dl_code.to_le_bytes());
        b.extend_from_slice(&self.sum_dl_quoted.to_le_bytes());
        b.extend_from_slice(&(self.segments.len() as u32).to_le_bytes());
        for sm in &self.segments {
            b.extend_from_slice(&sm.seg_id.to_le_bytes());
            b.extend_from_slice(&sm.doc_count.to_le_bytes());
            b.extend_from_slice(&sm.min_doc_id.to_le_bytes());
            b.extend_from_slice(&sm.max_doc_id.to_le_bytes());
        }
        b.extend_from_slice(&(self.tombstones.len() as u32).to_le_bytes());
        for &t in &self.tombstones {
            b.extend_from_slice(&t.to_le_bytes());
        }
        let crc = crc32c(&b);
        b.extend_from_slice(&crc.to_le_bytes());
        b
    }

    fn decode(data: &[u8]) -> Result<Self> {
        let min_len = 8 + 8 + 8 + 8 + 4 + 8 + 32 + 4 + 4 + 4;
        if data.len() < min_len {
            return Err(anyhow!("manifest truncated"));
        }
        let crc_stored = u32::from_le_bytes(data[data.len() - 4..].try_into()?);
        let crc_calc = crc32c(&data[..data.len() - 4]);
        if crc_stored != crc_calc {
            return Err(anyhow!("manifest crc mismatch"));
        }
        if &data[0..8] != MANIFEST_MAGIC {
            return Err(anyhow!("manifest bad magic"));
        }
        let mut p = 8usize;
        let read_u64 = |pos: &mut usize| -> u64 {
            let v = u64::from_le_bytes(data[*pos..*pos + 8].try_into().unwrap());
            *pos += 8;
            v
        };
        let read_u32 = |pos: &mut usize| -> u32 {
            let v = u32::from_le_bytes(data[*pos..*pos + 4].try_into().unwrap());
            *pos += 4;
            v
        };
        let generation = read_u64(&mut p);
        let wal_epoch = read_u64(&mut p);
        let jrn_epoch = read_u64(&mut p);
        let next_doc_id = read_u32(&mut p);
        let next_seg_id = read_u64(&mut p);
        let live_docs = read_u64(&mut p);
        let sum_dl_prose = read_u64(&mut p);
        let sum_dl_code = read_u64(&mut p);
        let sum_dl_quoted = read_u64(&mut p);
        let seg_len = read_u32(&mut p) as usize;
        if p + seg_len * 20 + 8 > data.len() {
            return Err(anyhow!("manifest seg len overflow"));
        }
        let mut segments = Vec::with_capacity(seg_len);
        for _ in 0..seg_len {
            let seg_id = read_u64(&mut p);
            let doc_count = read_u32(&mut p);
            let min_doc_id = read_u32(&mut p);
            let max_doc_id = read_u32(&mut p);
            segments.push(SegMeta {
                seg_id,
                doc_count,
                min_doc_id,
                max_doc_id,
            });
        }
        let tomb_len = read_u32(&mut p) as usize;
        if p + tomb_len * 4 + 4 != data.len() {
            return Err(anyhow!("manifest tombstone len mismatch"));
        }
        let mut tombstones = Vec::with_capacity(tomb_len);
        for _ in 0..tomb_len {
            tombstones.push(read_u32(&mut p));
        }
        Ok(Self {
            generation,
            wal_epoch,
            jrn_epoch,
            next_doc_id,
            next_seg_id,
            live_docs,
            sum_dl_prose,
            sum_dl_code,
            sum_dl_quoted,
            segments,
            tombstones,
        })
    }

    /// Alternating dual-slot manifest persistence (`manifest_a.bin` / `manifest_b.bin` + `sync_all()`).
    /// Prior valid slot stays completely untouched while the new slot is written and synced.
    fn save_dual_slot(&self, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;
        let slot_name = if self.generation % 2 == 1 {
            "manifest_a.bin"
        } else {
            "manifest_b.bin"
        };
        let path = dir.join(slot_name);
        let bytes = self.encode();
        let mut f = File::create(&path)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        Ok(())
    }

    fn load_dual_slot(dir: &Path) -> Result<(Self, bool)> {
        let mut best: Option<Self> = None;
        let mut any_slot_corrupt = false;
        for slot in ["manifest_a.bin", "manifest_b.bin"] {
            let p = dir.join(slot);
            if !p.exists() {
                continue;
            }
            match fs::read(&p).and_then(|b| {
                Self::decode(&b).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
            }) {
                Ok(m) => {
                    if best.as_ref().map_or(true, |b| m.generation > b.generation) {
                        best = Some(m);
                    }
                }
                Err(_) => {
                    any_slot_corrupt = true;
                }
            }
        }
        let m = best.ok_or_else(|| anyhow!("no valid dual-slot manifest found"))?;
        Ok((m, any_slot_corrupt))
    }
}

#[derive(Debug, Clone)]
pub struct DocRecord {
    pub doc_id: u32,
    pub session_id: String,
    pub rel_path: String,
    pub block_id: String,
    pub role: u8,
    pub dl_prose: u32,
    pub dl_code: u32,
    pub dl_quoted: u32,
    pub raw_byte_start: u64,
    pub raw_byte_len: u32,
    pub decoded_byte_len: u32,
    pub line_number: u32,
    pub body_crc32c: u32,
    pub intervals: Vec<(i32, i32)>,
}

#[derive(Debug, Clone)]
struct IndexedDocData {
    rec: DocRecord,
    terms: Vec<(String, u16, u16, u16)>,
}

#[derive(Debug, Clone, Copy)]
struct BmwBlockHeader {
    last_local_doc: u32,
    data_rel_off: u32,
    data_len: u32,
    max_tf_p: u16,
    max_tf_c: u16,
    max_tf_q: u16,
    max_tf_total: u16,
    has_user: bool,
    min_dl_p: u32,
    min_dl_c: u32,
    min_dl_q: u32,
    min_dl_total: u32,
    blk_min_day: i32,
    blk_max_day: i32,
}

impl BmwBlockHeader {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.last_local_doc.to_le_bytes()); // 4
        out.extend_from_slice(&self.data_rel_off.to_le_bytes()); // 8
        out.extend_from_slice(&self.data_len.to_le_bytes()); // 12
        out.extend_from_slice(&self.max_tf_p.to_le_bytes()); // 14
        out.extend_from_slice(&self.max_tf_c.to_le_bytes()); // 16
        out.extend_from_slice(&self.max_tf_q.to_le_bytes()); // 18
        out.extend_from_slice(&self.max_tf_total.to_le_bytes()); // 20
        out.push(if self.has_user { 1 } else { 0 }); // 21
        out.extend_from_slice(&self.min_dl_p.to_le_bytes()); // 25
        out.extend_from_slice(&self.min_dl_c.to_le_bytes()); // 29
        out.extend_from_slice(&self.min_dl_q.to_le_bytes()); // 33
        out.extend_from_slice(&self.min_dl_total.to_le_bytes()); // 37
        out.extend_from_slice(&self.blk_min_day.to_le_bytes()); // 41
        out.extend_from_slice(&self.blk_max_day.to_le_bytes()); // 45
    }

    fn decode(b: &[u8]) -> Self {
        Self {
            last_local_doc: u32::from_le_bytes(b[0..4].try_into().unwrap()),
            data_rel_off: u32::from_le_bytes(b[4..8].try_into().unwrap()),
            data_len: u32::from_le_bytes(b[8..12].try_into().unwrap()),
            max_tf_p: u16::from_le_bytes(b[12..14].try_into().unwrap()),
            max_tf_c: u16::from_le_bytes(b[14..16].try_into().unwrap()),
            max_tf_q: u16::from_le_bytes(b[16..18].try_into().unwrap()),
            max_tf_total: u16::from_le_bytes(b[18..20].try_into().unwrap()),
            has_user: b[20] != 0,
            min_dl_p: u32::from_le_bytes(b[21..25].try_into().unwrap()),
            min_dl_c: u32::from_le_bytes(b[25..29].try_into().unwrap()),
            min_dl_q: u32::from_le_bytes(b[29..33].try_into().unwrap()),
            min_dl_total: u32::from_le_bytes(b[33..37].try_into().unwrap()),
            blk_min_day: i32::from_le_bytes(b[37..41].try_into().unwrap()),
            blk_max_day: i32::from_le_bytes(b[41..45].try_into().unwrap()),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct SegDocFixed {
    global_doc_id: u32,
    sess_idx: u32,
    block_id_off: u32,
    block_id_len: u16,
    interval_count: u16,
    role: u8,
    _pad: [u8; 3],
    dl_prose: u32,
    dl_code: u32,
    dl_quoted: u32,
    raw_byte_start: u64,
    raw_byte_len: u32,
    decoded_byte_len: u32,
    line_number: u32,
    body_crc32c: u32,
    interval_start: u32,
}

impl SegDocFixed {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.global_doc_id.to_le_bytes()); // 4
        out.extend_from_slice(&self.sess_idx.to_le_bytes()); // 8
        out.extend_from_slice(&self.block_id_off.to_le_bytes()); // 12
        out.extend_from_slice(&self.block_id_len.to_le_bytes()); // 14
        out.extend_from_slice(&self.interval_count.to_le_bytes()); // 16
        out.push(self.role); // 17
        out.extend_from_slice(&[0u8; 3]); // 20
        out.extend_from_slice(&self.dl_prose.to_le_bytes()); // 24
        out.extend_from_slice(&self.dl_code.to_le_bytes()); // 28
        out.extend_from_slice(&self.dl_quoted.to_le_bytes()); // 32
        out.extend_from_slice(&self.raw_byte_start.to_le_bytes()); // 40
        out.extend_from_slice(&self.raw_byte_len.to_le_bytes()); // 44
        out.extend_from_slice(&self.decoded_byte_len.to_le_bytes()); // 48
        out.extend_from_slice(&self.line_number.to_le_bytes()); // 52
        out.extend_from_slice(&self.body_crc32c.to_le_bytes()); // 56
        out.extend_from_slice(&self.interval_start.to_le_bytes()); // 60
    }

    fn decode(b: &[u8]) -> Self {
        Self {
            global_doc_id: u32::from_le_bytes(b[0..4].try_into().unwrap()),
            sess_idx: u32::from_le_bytes(b[4..8].try_into().unwrap()),
            block_id_off: u32::from_le_bytes(b[8..12].try_into().unwrap()),
            block_id_len: u16::from_le_bytes(b[12..14].try_into().unwrap()),
            interval_count: u16::from_le_bytes(b[14..16].try_into().unwrap()),
            role: b[16],
            _pad: [0; 3],
            dl_prose: u32::from_le_bytes(b[20..24].try_into().unwrap()),
            dl_code: u32::from_le_bytes(b[24..28].try_into().unwrap()),
            dl_quoted: u32::from_le_bytes(b[28..32].try_into().unwrap()),
            raw_byte_start: u64::from_le_bytes(b[32..40].try_into().unwrap()),
            raw_byte_len: u32::from_le_bytes(b[40..44].try_into().unwrap()),
            decoded_byte_len: u32::from_le_bytes(b[44..48].try_into().unwrap()),
            line_number: u32::from_le_bytes(b[48..52].try_into().unwrap()),
            body_crc32c: u32::from_le_bytes(b[52..56].try_into().unwrap()),
            interval_start: u32::from_le_bytes(b[56..60].try_into().unwrap()),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct DocNorm {
    global_doc_id: u32,
    dl_prose: u32,
    dl_code: u32,
    dl_quoted: u32,
    interval_start: u32,
    interval_count: u16,
    role: u8,
    _pad: u8,
}

impl DocNorm {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.global_doc_id.to_le_bytes());
        out.extend_from_slice(&self.dl_prose.to_le_bytes());
        out.extend_from_slice(&self.dl_code.to_le_bytes());
        out.extend_from_slice(&self.dl_quoted.to_le_bytes());
        out.extend_from_slice(&self.interval_start.to_le_bytes());
        out.extend_from_slice(&self.interval_count.to_le_bytes());
        out.push(self.role);
        out.push(0);
    }

    fn decode(b: &[u8]) -> Self {
        Self {
            global_doc_id: u32::from_le_bytes(b[0..4].try_into().unwrap()),
            dl_prose: u32::from_le_bytes(b[4..8].try_into().unwrap()),
            dl_code: u32::from_le_bytes(b[8..12].try_into().unwrap()),
            dl_quoted: u32::from_le_bytes(b[12..16].try_into().unwrap()),
            interval_start: u32::from_le_bytes(b[16..20].try_into().unwrap()),
            interval_count: u16::from_le_bytes(b[20..22].try_into().unwrap()),
            role: b[22],
            _pad: 0,
        }
    }
}

// ---------------------------------------------------------------------------
// Posting encoding, segment writing, and streaming K-way segment merging

fn encode_term_posting_list(
    plist: &[Posting],
    doc_norms: &[DocNorm],
    intervals_flat: &[(i32, i32)],
    out: &mut Vec<u8>,
) {
    out.clear();
    if plist.len() <= 8 {
        out.extend_from_slice(&0u32.to_le_bytes());
        encode_postings(plist, out);
        return;
    }
    let block_count = plist.len().div_ceil(BLOCK_SIZE);
    out.extend_from_slice(&(block_count as u32).to_le_bytes());
    let hdr_start = out.len();
    out.resize(hdr_start + block_count * BMW_HDR_BYTES, 0);
    let data_base = out.len();

    let mut hdrs = Vec::with_capacity(block_count);
    let mut blk_buf = Vec::new();
    for chunk in plist.chunks(BLOCK_SIZE) {
        let mut max_tf_p = 0u16;
        let mut min_dl_p = u32::MAX;
        let mut max_tf_c = 0u16;
        let mut min_dl_c = u32::MAX;
        let mut max_tf_q = 0u16;
        let mut min_dl_q = u32::MAX;
        let mut max_tf_total = 0u16;
        let mut min_dl_total = u32::MAX;
        let mut blk_min_day = i32::MAX;
        let mut blk_max_day = i32::MIN;
        let mut has_user = false;

        for p in chunk {
            let d = &doc_norms[p.doc_id as usize];
            if d.role == 1 {
                has_user = true;
            }
            if p.tf_prose > 0 {
                max_tf_p = max_tf_p.max(p.tf_prose);
                min_dl_p = min_dl_p.min(d.dl_prose);
            }
            if p.tf_code > 0 {
                max_tf_c = max_tf_c.max(p.tf_code);
                min_dl_c = min_dl_c.min(d.dl_code);
            }
            if p.tf_quoted > 0 {
                max_tf_q = max_tf_q.max(p.tf_quoted);
                min_dl_q = min_dl_q.min(d.dl_quoted);
            }
            let tf_tot = p
                .tf_prose
                .saturating_add(p.tf_code)
                .saturating_add(p.tf_quoted);
            let dl_tot = d
                .dl_prose
                .saturating_add(d.dl_code)
                .saturating_add(d.dl_quoted);
            max_tf_total = max_tf_total.max(tf_tot);
            min_dl_total = min_dl_total.min(dl_tot);

            let ist = d.interval_start as usize;
            let icn = d.interval_count as usize;
            for &(s, e) in &intervals_flat[ist..ist + icn] {
                blk_min_day = blk_min_day.min(s);
                blk_max_day = blk_max_day.max(e);
            }
        }
        if max_tf_p == 0 {
            min_dl_p = 0;
        }
        if max_tf_c == 0 {
            min_dl_c = 0;
        }
        if max_tf_q == 0 {
            min_dl_q = 0;
        }
        if max_tf_total == 0 {
            min_dl_total = 0;
        }

        blk_buf.clear();
        encode_postings(chunk, &mut blk_buf);
        let rel_off = (out.len() - data_base) as u32;
        let data_len = blk_buf.len() as u32;
        out.extend_from_slice(&blk_buf);

        hdrs.push(BmwBlockHeader {
            last_local_doc: chunk.last().unwrap().doc_id,
            data_rel_off: rel_off,
            data_len,
            max_tf_p,
            max_tf_c,
            max_tf_q,
            max_tf_total,
            has_user,
            min_dl_p,
            min_dl_c,
            min_dl_q,
            min_dl_total,
            blk_min_day,
            blk_max_day,
        });
    }
    let mut hbytes = Vec::with_capacity(block_count * BMW_HDR_BYTES);
    for h in &hdrs {
        h.encode(&mut hbytes);
    }
    out[hdr_start..hdr_start + hbytes.len()].copy_from_slice(&hbytes);
}

#[allow(clippy::too_many_arguments)]
fn assemble_segment_header(
    seg_id: u64,
    doc_count: u32,
    term_count: u32,
    stride_count: u32,
    sess_count: u32,
    intervals_count: u32,
    doc_norms_off: u64,
    doc_fixed_off: u64,
    str_pool_off: u64,
    str_pool_data_off: u64,
    intervals_off: u64,
    stride_off: u64,
    dict_off: u64,
    postings_off: u64,
    stride_len: u64,
) -> Vec<u8> {
    let mut hdr = Vec::with_capacity(112);
    hdr.extend_from_slice(SEG_MAGIC);
    hdr.extend_from_slice(&seg_id.to_le_bytes());
    hdr.extend_from_slice(&doc_count.to_le_bytes());
    hdr.extend_from_slice(&term_count.to_le_bytes());
    hdr.extend_from_slice(&stride_count.to_le_bytes());
    hdr.extend_from_slice(&sess_count.to_le_bytes());
    hdr.extend_from_slice(&intervals_count.to_le_bytes());
    hdr.extend_from_slice(&0u32.to_le_bytes());
    hdr.extend_from_slice(&doc_norms_off.to_le_bytes());
    hdr.extend_from_slice(&doc_fixed_off.to_le_bytes());
    hdr.extend_from_slice(&str_pool_off.to_le_bytes());
    hdr.extend_from_slice(&str_pool_data_off.to_le_bytes());
    hdr.extend_from_slice(&intervals_off.to_le_bytes());
    hdr.extend_from_slice(&stride_off.to_le_bytes());
    hdr.extend_from_slice(&dict_off.to_le_bytes());
    hdr.extend_from_slice(&postings_off.to_le_bytes());
    hdr.extend_from_slice(&stride_len.to_le_bytes());
    hdr
}

/// Write a brand-new immutable segment under a unique monotonic `seg_id` (`sync_all()`, ZERO delete-before-rename!).
fn write_segment_file(seg_path: &Path, seg_id: u64, docs: &[IndexedDocData]) -> Result<SegMeta> {
    if seg_path.exists() {
        return Err(anyhow!(
            "refusing to overwrite existing immutable segment: {}",
            seg_path.display()
        ));
    }
    let mut sess_map: HashMap<(&str, &str), u32> = HashMap::new();
    let mut sess_list: Vec<(&str, &str)> = Vec::new();
    let mut str_pool_off_tbl: Vec<u8> = Vec::new();
    let mut str_pool_data: Vec<u8> = Vec::new();
    let mut block_id_cache: HashMap<&str, (u32, u16)> = HashMap::new();

    let mut intervals_flat: Vec<(i32, i32)> = Vec::new();
    let mut doc_fixed: Vec<SegDocFixed> = Vec::with_capacity(docs.len());
    let mut doc_norms: Vec<DocNorm> = Vec::with_capacity(docs.len());
    let mut inverted: BTreeMap<&str, Vec<Posting>> = BTreeMap::new();

    let mut min_doc_id = u32::MAX;
    let mut max_doc_id = 0u32;

    for (local_id, item) in docs.iter().enumerate() {
        let rec = &item.rec;
        min_doc_id = min_doc_id.min(rec.doc_id);
        max_doc_id = max_doc_id.max(rec.doc_id);

        let sess_idx = *sess_map
            .entry((rec.session_id.as_str(), rec.rel_path.as_str()))
            .or_insert_with(|| {
                let idx = sess_list.len() as u32;
                sess_list.push((rec.session_id.as_str(), rec.rel_path.as_str()));
                str_pool_off_tbl.extend_from_slice(&(str_pool_data.len() as u32).to_le_bytes());
                let sb = rec.session_id.as_bytes();
                let rb = rec.rel_path.as_bytes();
                str_pool_data.extend_from_slice(&(sb.len() as u16).to_le_bytes());
                str_pool_data.extend_from_slice(sb);
                str_pool_data.extend_from_slice(&(rb.len() as u16).to_le_bytes());
                str_pool_data.extend_from_slice(rb);
                idx
            });

        let (bid_off, bid_len) = *block_id_cache.entry(rec.block_id.as_str()).or_insert_with(|| {
            let off = str_pool_data.len() as u32;
            let bb = rec.block_id.as_bytes();
            let len = bb.len().min(u16::MAX as usize) as u16;
            str_pool_data.extend_from_slice(&bb[..len as usize]);
            (off, len)
        });

        let int_start = intervals_flat.len() as u32;
        let int_cnt = rec.intervals.len().min(u16::MAX as usize) as u16;
        for &iv in rec.intervals.iter().take(u16::MAX as usize) {
            intervals_flat.push(iv);
        }

        doc_fixed.push(SegDocFixed {
            global_doc_id: rec.doc_id,
            sess_idx,
            block_id_off: bid_off,
            block_id_len: bid_len,
            interval_count: int_cnt,
            role: rec.role,
            _pad: [0; 3],
            dl_prose: rec.dl_prose,
            dl_code: rec.dl_code,
            dl_quoted: rec.dl_quoted,
            raw_byte_start: rec.raw_byte_start,
            raw_byte_len: rec.raw_byte_len,
            decoded_byte_len: rec.decoded_byte_len,
            line_number: rec.line_number,
            body_crc32c: rec.body_crc32c,
            interval_start: int_start,
        });
        doc_norms.push(DocNorm {
            global_doc_id: rec.doc_id,
            dl_prose: rec.dl_prose,
            dl_code: rec.dl_code,
            dl_quoted: rec.dl_quoted,
            interval_start: int_start,
            interval_count: int_cnt,
            role: rec.role,
            _pad: 0,
        });
        for (term, tf_p, tf_c, tf_q) in &item.terms {
            inverted.entry(term.as_str()).or_default().push(Posting {
                doc_id: local_id as u32,
                tf_prose: *tf_p,
                tf_code: *tf_c,
                tf_quoted: *tf_q,
            });
        }
    }

    let mut postings_buf: Vec<u8> = Vec::new();
    let mut one_post: Vec<u8> = Vec::new();
    struct TermEntry<'a> {
        term: &'a str,
        df: u32,
        post_off: u64,
        post_len: u32,
    }
    let mut term_entries: Vec<TermEntry<'_>> = Vec::with_capacity(inverted.len());
    for (term, plist) in &inverted {
        let post_off = postings_buf.len() as u64;
        encode_term_posting_list(plist, &doc_norms, &intervals_flat, &mut one_post);
        let post_len = one_post.len() as u32;
        postings_buf.extend_from_slice(&one_post);
        term_entries.push(TermEntry {
            term,
            df: plist.len() as u32,
            post_off,
            post_len,
        });
    }

    let mut dict_buf: Vec<u8> = Vec::new();
    let mut stride_buf: Vec<u8> = Vec::new();
    let mut stride_count = 0u32;
    for chunk in term_entries.chunks(TERM_STRIDE) {
        let blk_off = dict_buf.len() as u64;
        dict_buf.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
        for te in chunk {
            let tb = te.term.as_bytes();
            dict_buf.extend_from_slice(&(tb.len() as u16).to_le_bytes());
            dict_buf.extend_from_slice(tb);
            dict_buf.extend_from_slice(&te.df.to_le_bytes());
            dict_buf.extend_from_slice(&te.post_off.to_le_bytes());
            dict_buf.extend_from_slice(&te.post_len.to_le_bytes());
        }
        let blk_len = (dict_buf.len() as u64 - blk_off) as u32;
        let first_tb = chunk[0].term.as_bytes();
        stride_buf.extend_from_slice(&(first_tb.len() as u16).to_le_bytes());
        stride_buf.extend_from_slice(first_tb);
        stride_buf.extend_from_slice(&blk_off.to_le_bytes());
        stride_buf.extend_from_slice(&blk_len.to_le_bytes());
        stride_count += 1;
    }

    let doc_norms_off = 112u64;
    let mut doc_norms_bytes = Vec::with_capacity(doc_norms.len() * DOC_NORM_BYTES);
    for dn in &doc_norms {
        dn.encode(&mut doc_norms_bytes);
    }
    let doc_fixed_off = doc_norms_off + doc_norms_bytes.len() as u64;
    let mut doc_fixed_bytes = Vec::with_capacity(doc_fixed.len() * SEG_DOC_FIXED_BYTES);
    for df in &doc_fixed {
        df.encode(&mut doc_fixed_bytes);
    }
    let str_pool_off = doc_fixed_off + doc_fixed_bytes.len() as u64;
    let str_pool_data_off = str_pool_off + str_pool_off_tbl.len() as u64;
    let intervals_off = str_pool_data_off + str_pool_data.len() as u64;
    let mut intervals_bytes = Vec::with_capacity(intervals_flat.len() * 8);
    for (s, e) in &intervals_flat {
        intervals_bytes.extend_from_slice(&s.to_le_bytes());
        intervals_bytes.extend_from_slice(&e.to_le_bytes());
    }
    let stride_off = intervals_off + intervals_bytes.len() as u64;
    let dict_off = stride_off + stride_buf.len() as u64;
    let postings_off = dict_off + dict_buf.len() as u64;

    let hdr = assemble_segment_header(
        seg_id,
        docs.len() as u32,
        term_entries.len() as u32,
        stride_count,
        sess_list.len() as u32,
        intervals_flat.len() as u32,
        doc_norms_off,
        doc_fixed_off,
        str_pool_off,
        str_pool_data_off,
        intervals_off,
        stride_off,
        dict_off,
        postings_off,
        stride_buf.len() as u64,
    );

    let tmp = seg_path.with_extension(format!("tmp.{}", uuid::Uuid::new_v4().simple()));
    let mut crc = 0u32;
    let write_res = (|| -> Result<()> {
        let f = File::create(&tmp)?;
        let mut w = BufWriter::with_capacity(256 * 1024, f);
        for slice in [
            hdr.as_slice(),
            doc_norms_bytes.as_slice(),
            doc_fixed_bytes.as_slice(),
            str_pool_off_tbl.as_slice(),
            str_pool_data.as_slice(),
            intervals_bytes.as_slice(),
            stride_buf.as_slice(),
            dict_buf.as_slice(),
            postings_buf.as_slice(),
        ] {
            crc = crc32c_append(crc, slice);
            w.write_all(slice)?;
        }
        w.write_all(&crc.to_le_bytes())?;
        w.flush()?;
        w.get_ref().sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, seg_path)?;
    Ok(SegMeta {
        seg_id,
        doc_count: docs.len() as u32,
        min_doc_id: if docs.is_empty() { 0 } else { min_doc_id },
        max_doc_id,
    })
}

/// True Streaming K-Way Segment Merger: merges `K` immutable segments into ONE unique monotonic segment
/// (`< 100 MiB` RAM at 100k docs, strict posting-decode error propagation, ZERO delete-before-rename!).
fn merge_segments_streaming(
    input_paths: &[PathBuf],
    out_path: &Path,
    new_seg_id: u64,
    tombstones: &HashSet<u32>,
) -> Result<SegMeta> {
    if out_path.exists() {
        return Err(anyhow!(
            "refusing to overwrite existing merged segment: {}",
            out_path.display()
        ));
    }
    let mut readers: Vec<SegmentReader> = Vec::with_capacity(input_paths.len());
    for p in input_paths {
        readers.push(SegmentReader::open(p)?);
    }

    let mut sess_map: HashMap<(String, String), u32> = HashMap::new();
    let mut str_pool_off_tbl: Vec<u8> = Vec::new();
    let mut str_pool_data: Vec<u8> = Vec::new();
    let mut bid_cache: HashMap<String, (u32, u16)> = HashMap::new();
    let mut intervals_flat: Vec<(i32, i32)> = Vec::new();
    let mut doc_fixed: Vec<SegDocFixed> = Vec::new();
    let mut doc_norms: Vec<DocNorm> = Vec::new();

    let mut remap: Vec<Vec<Option<u32>>> = Vec::with_capacity(readers.len());
    let mut min_doc_id = u32::MAX;
    let mut max_doc_id = 0u32;
    let mut sess_count = 0u32;

    for r in &mut readers {
        let mut rmap = vec![None; r.doc_count as usize];
        let mut fixed_buf = vec![0u8; r.doc_count as usize * SEG_DOC_FIXED_BYTES];
        r.file.seek(SeekFrom::Start(r.doc_fixed_off))?;
        r.file.read_exact(&mut fixed_buf)?;

        let mut sp_off_buf = vec![0u8; r.sess_count as usize * 4];
        r.file.seek(SeekFrom::Start(r.str_pool_off))?;
        r.file.read_exact(&mut sp_off_buf)?;

        let sp_data_len = (r.intervals_off - r.str_pool_data_off) as usize;
        let mut sp_data = vec![0u8; sp_data_len];
        r.file.seek(SeekFrom::Start(r.str_pool_data_off))?;
        r.file.read_exact(&mut sp_data)?;

        let mut iv_buf = vec![0u8; r.intervals_count as usize * 8];
        r.file.seek(SeekFrom::Start(r.intervals_off))?;
        r.file.read_exact(&mut iv_buf)?;

        for (l, slot) in rmap.iter_mut().enumerate().take(r.doc_count as usize) {
            let f = SegDocFixed::decode(
                &fixed_buf[l * SEG_DOC_FIXED_BYTES..(l + 1) * SEG_DOC_FIXED_BYTES],
            );
            if tombstones.contains(&f.global_doc_id) {
                continue;
            }
            let new_local = doc_norms.len() as u32;
            *slot = Some(new_local);
            min_doc_id = min_doc_id.min(f.global_doc_id);
            max_doc_id = max_doc_id.max(f.global_doc_id);

            let soff = u32::from_le_bytes(
                sp_off_buf[f.sess_idx as usize * 4..f.sess_idx as usize * 4 + 4]
                    .try_into()
                    .unwrap(),
            ) as usize;
            let slen = u16::from_le_bytes(sp_data[soff..soff + 2].try_into().unwrap()) as usize;
            let sid = std::str::from_utf8(&sp_data[soff + 2..soff + 2 + slen])?;
            let rpos = soff + 2 + slen;
            let rlen = u16::from_le_bytes(sp_data[rpos..rpos + 2].try_into().unwrap()) as usize;
            let rel = std::str::from_utf8(&sp_data[rpos + 2..rpos + 2 + rlen])?;
            let bid = std::str::from_utf8(
                &sp_data[f.block_id_off as usize..f.block_id_off as usize + f.block_id_len as usize],
            )?;

            let new_sess_idx = if let Some(&idx) = sess_map.get(&(sid.to_string(), rel.to_string()))
            {
                idx
            } else {
                let idx = sess_count;
                sess_count += 1;
                sess_map.insert((sid.to_string(), rel.to_string()), idx);
                str_pool_off_tbl.extend_from_slice(&(str_pool_data.len() as u32).to_le_bytes());
                str_pool_data.extend_from_slice(&(sid.len() as u16).to_le_bytes());
                str_pool_data.extend_from_slice(sid.as_bytes());
                str_pool_data.extend_from_slice(&(rel.len() as u16).to_le_bytes());
                str_pool_data.extend_from_slice(rel.as_bytes());
                idx
            };

            let (new_bid_off, new_bid_len) = if let Some(&pair) = bid_cache.get(bid) {
                pair
            } else {
                let off = str_pool_data.len() as u32;
                let len = bid.len().min(u16::MAX as usize) as u16;
                str_pool_data.extend_from_slice(&bid.as_bytes()[..len as usize]);
                bid_cache.insert(bid.to_string(), (off, len));
                (off, len)
            };

            let new_int_start = intervals_flat.len() as u32;
            for k in 0..f.interval_count as usize {
                let ioff = (f.interval_start as usize + k) * 8;
                let s = i32::from_le_bytes(iv_buf[ioff..ioff + 4].try_into().unwrap());
                let e = i32::from_le_bytes(iv_buf[ioff + 4..ioff + 8].try_into().unwrap());
                intervals_flat.push((s, e));
            }

            doc_fixed.push(SegDocFixed {
                global_doc_id: f.global_doc_id,
                sess_idx: new_sess_idx,
                block_id_off: new_bid_off,
                block_id_len: new_bid_len,
                interval_count: f.interval_count,
                role: f.role,
                _pad: [0; 3],
                dl_prose: f.dl_prose,
                dl_code: f.dl_code,
                dl_quoted: f.dl_quoted,
                raw_byte_start: f.raw_byte_start,
                raw_byte_len: f.raw_byte_len,
                decoded_byte_len: f.decoded_byte_len,
                line_number: f.line_number,
                body_crc32c: f.body_crc32c,
                interval_start: new_int_start,
            });
            doc_norms.push(DocNorm {
                global_doc_id: f.global_doc_id,
                dl_prose: f.dl_prose,
                dl_code: f.dl_code,
                dl_quoted: f.dl_quoted,
                interval_start: new_int_start,
                interval_count: f.interval_count,
                role: f.role,
                _pad: 0,
            });
        }
        remap.push(rmap);
    }

    struct TermStream {
        stride_idx: usize,
        cur_block: Vec<(String, u32, u64, u32)>,
        pos_in_blk: usize,
    }
    impl TermStream {
        fn load_next_block(&mut self, r: &mut SegmentReader) -> Result<bool> {
            self.cur_block.clear();
            self.pos_in_blk = 0;
            if self.stride_idx >= r.stride.len() {
                return Ok(false);
            }
            let item = &r.stride[self.stride_idx];
            self.stride_idx += 1;
            r.file.seek(SeekFrom::Start(r.dict_off + item.blk_off))?;
            let mut buf = vec![0u8; item.blk_len as usize];
            r.file.read_exact(&mut buf)?;
            let cnt = u16::from_le_bytes(buf[0..2].try_into()?) as usize;
            let mut p = 2usize;
            for _ in 0..cnt {
                let tlen = u16::from_le_bytes(buf[p..p + 2].try_into()?) as usize;
                p += 2;
                let term = String::from_utf8(buf[p..p + tlen].to_vec())?;
                p += tlen;
                let df = u32::from_le_bytes(buf[p..p + 4].try_into()?);
                p += 4;
                let po = u64::from_le_bytes(buf[p..p + 8].try_into()?);
                p += 8;
                let pl = u32::from_le_bytes(buf[p..p + 4].try_into()?);
                p += 4;
                self.cur_block.push((term, df, po, pl));
            }
            Ok(!self.cur_block.is_empty())
        }
        fn peek(&self) -> Option<&(String, u32, u64, u32)> {
            self.cur_block.get(self.pos_in_blk)
        }
        fn advance(&mut self, r: &mut SegmentReader) -> Result<bool> {
            self.pos_in_blk += 1;
            if self.pos_in_blk < self.cur_block.len() {
                Ok(true)
            } else {
                self.load_next_block(r)
            }
        }
    }

    let mut streams: Vec<TermStream> = Vec::with_capacity(readers.len());
    let mut heap: BinaryHeap<Reverse<(String, usize)>> = BinaryHeap::new();
    for (si, reader) in readers.iter_mut().enumerate() {
        let mut ts = TermStream {
            stride_idx: 0,
            cur_block: Vec::new(),
            pos_in_blk: 0,
        };
        if ts.load_next_block(reader)? {
            if let Some((t, _, _, _)) = ts.peek() {
                heap.push(Reverse((t.clone(), si)));
            }
        }
        streams.push(ts);
    }

    let uid = uuid::Uuid::new_v4().simple().to_string();
    let tmp_post_path = out_path.with_extension(format!("post.{uid}.tmp"));
    let tmp_dict_path = out_path.with_extension(format!("dict.{uid}.tmp"));
    let tmp_seg_path = out_path.with_extension(format!("seg.{uid}.tmp"));

    let merge_res = (|| -> Result<()> {
        let mut post_w = BufWriter::with_capacity(256 * 1024, File::create(&tmp_post_path)?);
        let mut dict_w = BufWriter::with_capacity(256 * 1024, File::create(&tmp_dict_path)?);
        let mut post_off_acc = 0u64;
        let mut dict_off_acc = 0u64;

        let mut stride_buf: Vec<u8> = Vec::new();
        let mut stride_count = 0u32;
        let mut total_terms = 0u32;
        let mut cur_dict_batch: Vec<(String, u32, u64, u32)> = Vec::with_capacity(TERM_STRIDE);

        let flush_dict_batch = |batch: &mut Vec<(String, u32, u64, u32)>,
                                dw: &mut BufWriter<File>,
                                doff: &mut u64,
                                sbuf: &mut Vec<u8>,
                                scnt: &mut u32|
         -> Result<()> {
            if batch.is_empty() {
                return Ok(());
            }
            let blk_start = *doff;
            let mut tmp = Vec::with_capacity(batch.len() * 24);
            tmp.extend_from_slice(&(batch.len() as u16).to_le_bytes());
            for (t, df, po, pl) in batch.iter() {
                let tb = t.as_bytes();
                tmp.extend_from_slice(&(tb.len() as u16).to_le_bytes());
                tmp.extend_from_slice(tb);
                tmp.extend_from_slice(&df.to_le_bytes());
                tmp.extend_from_slice(&po.to_le_bytes());
                tmp.extend_from_slice(&pl.to_le_bytes());
            }
            dw.write_all(&tmp)?;
            *doff += tmp.len() as u64;

            let first_tb = batch[0].0.as_bytes();
            sbuf.extend_from_slice(&(first_tb.len() as u16).to_le_bytes());
            sbuf.extend_from_slice(first_tb);
            sbuf.extend_from_slice(&blk_start.to_le_bytes());
            sbuf.extend_from_slice(&(tmp.len() as u32).to_le_bytes());
            *scnt += 1;
            batch.clear();
            Ok(())
        };

        let mut merged_plist: Vec<Posting> = Vec::new();
        let mut p_dec: Vec<Posting> = Vec::new();
        let mut one_post: Vec<u8> = Vec::new();

        while let Some(Reverse((term, first_si))) = heap.pop() {
            merged_plist.clear();
            let mut contributors = vec![first_si];
            while let Some(Reverse((ref nt, nsi))) = heap.peek() {
                if nt == &term {
                    contributors.push(*nsi);
                    heap.pop();
                } else {
                    break;
                }
            }
            contributors.sort_unstable();

            for si in contributors {
                let (_, _, po, pl) = streams[si].peek().unwrap().clone();
                let (hdrs, data) = readers[si].read_posting_section(po, pl)?;
                for h in &hdrs {
                    p_dec.clear();
                    let s = h.data_rel_off as usize;
                    let e = s + h.data_len as usize;
                    if e > data.len() {
                        return Err(anyhow!("corrupt posting block slice during merge"));
                    }
                    // Strict error propagation (Codex Audit #56/#57 fix — NEVER silent skip!)
                    decode_postings(&data[s..e], &mut p_dec)?;
                    for mut pst in p_dec.drain(..) {
                        if let Some(new_local) = remap[si]
                            .get(pst.doc_id as usize)
                            .copied()
                            .flatten()
                        {
                            pst.doc_id = new_local;
                            merged_plist.push(pst);
                        }
                    }
                }
                if streams[si].advance(&mut readers[si])? {
                    if let Some((nt, _, _, _)) = streams[si].peek() {
                        heap.push(Reverse((nt.clone(), si)));
                    }
                }
            }

            if !merged_plist.is_empty() {
                merged_plist.sort_by_key(|p| p.doc_id);
                let po = post_off_acc;
                encode_term_posting_list(&merged_plist, &doc_norms, &intervals_flat, &mut one_post);
                let pl = one_post.len() as u32;
                post_w.write_all(&one_post)?;
                post_off_acc += pl as u64;
                total_terms += 1;
                cur_dict_batch.push((term, merged_plist.len() as u32, po, pl));
                if cur_dict_batch.len() >= TERM_STRIDE {
                    flush_dict_batch(
                        &mut cur_dict_batch,
                        &mut dict_w,
                        &mut dict_off_acc,
                        &mut stride_buf,
                        &mut stride_count,
                    )?;
                }
            }
        }
        flush_dict_batch(
            &mut cur_dict_batch,
            &mut dict_w,
            &mut dict_off_acc,
            &mut stride_buf,
            &mut stride_count,
        )?;
        post_w.flush()?;
        dict_w.flush()?;
        drop(post_w);
        drop(dict_w);
        drop(readers);

        let doc_norms_off = 112u64;
        let doc_norms_len = doc_norms.len() as u64 * DOC_NORM_BYTES as u64;
        let doc_fixed_off = doc_norms_off + doc_norms_len;
        let doc_fixed_len = doc_fixed.len() as u64 * SEG_DOC_FIXED_BYTES as u64;
        let str_pool_off = doc_fixed_off + doc_fixed_len;
        let str_pool_data_off = str_pool_off + str_pool_off_tbl.len() as u64;
        let intervals_off = str_pool_data_off + str_pool_data.len() as u64;
        let intervals_len = intervals_flat.len() as u64 * 8;
        let stride_off = intervals_off + intervals_len;
        let dict_off = stride_off + stride_buf.len() as u64;
        let postings_off = dict_off + dict_off_acc;

        let hdr = assemble_segment_header(
            new_seg_id,
            doc_norms.len() as u32,
            total_terms,
            stride_count,
            sess_count,
            intervals_flat.len() as u32,
            doc_norms_off,
            doc_fixed_off,
            str_pool_off,
            str_pool_data_off,
            intervals_off,
            stride_off,
            dict_off,
            postings_off,
            stride_buf.len() as u64,
        );

        let mut crc = 0u32;
        let f = File::create(&tmp_seg_path)?;
        let mut w = BufWriter::with_capacity(256 * 1024, f);
        let mut write_crc = |slice: &[u8]| -> Result<()> {
            crc = crc32c_append(crc, slice);
            w.write_all(slice)?;
            Ok(())
        };
        write_crc(&hdr)?;
        let mut tmp_b = Vec::with_capacity(64 * 1024);
        for dn in &doc_norms {
            dn.encode(&mut tmp_b);
            if tmp_b.len() >= 32 * 1024 {
                write_crc(&tmp_b)?;
                tmp_b.clear();
            }
        }
        if !tmp_b.is_empty() {
            write_crc(&tmp_b)?;
            tmp_b.clear();
        }
        for df in &doc_fixed {
            df.encode(&mut tmp_b);
            if tmp_b.len() >= 32 * 1024 {
                write_crc(&tmp_b)?;
                tmp_b.clear();
            }
        }
        if !tmp_b.is_empty() {
            write_crc(&tmp_b)?;
            tmp_b.clear();
        }
        write_crc(&str_pool_off_tbl)?;
        write_crc(&str_pool_data)?;
        for &(s, e) in &intervals_flat {
            tmp_b.extend_from_slice(&s.to_le_bytes());
            tmp_b.extend_from_slice(&e.to_le_bytes());
            if tmp_b.len() >= 32 * 1024 {
                write_crc(&tmp_b)?;
                tmp_b.clear();
            }
        }
        if !tmp_b.is_empty() {
            write_crc(&tmp_b)?;
            tmp_b.clear();
        }
        write_crc(&stride_buf)?;

        let mut copy_buf = vec![0u8; 256 * 1024];
        for src_p in [&tmp_dict_path, &tmp_post_path] {
            let mut rf = BufReader::new(File::open(src_p)?);
            loop {
                let n = rf.read(&mut copy_buf)?;
                if n == 0 {
                    break;
                }
                write_crc(&copy_buf[..n])?;
            }
        }
        w.write_all(&crc.to_le_bytes())?;
        w.flush()?;
        w.get_ref().sync_all()?;
        Ok(())
    })();

    let _ = fs::remove_file(&tmp_dict_path);
    let _ = fs::remove_file(&tmp_post_path);
    if let Err(e) = merge_res {
        let _ = fs::remove_file(&tmp_seg_path);
        return Err(e);
    }
    fs::rename(&tmp_seg_path, out_path)?;

    Ok(SegMeta {
        seg_id: new_seg_id,
        doc_count: doc_norms.len() as u32,
        min_doc_id: if doc_norms.is_empty() { 0 } else { min_doc_id },
        max_doc_id,
    })
}

// ---------------------------------------------------------------------------
// SegmentReader (with bounded 64 KiB aligned block-buffer cache; toggleable via
// `TBRAIN_R2_ABLATE=no_segidx_buf` for apples-to-apples systems ablation)

const SEG_BUF_PAGE_SIZE: usize = 65_536;
const SEG_BUF_PAGE_SLOTS: usize = 32; // <= 2 MiB bounded cache per open segment

struct StrideItem {
    first_term: String,
    blk_off: u64,
    blk_len: u32,
}

struct PageSlot {
    page_idx: u64,
    valid_len: usize,
    data: Vec<u8>,
}

struct SegmentReader {
    meta: SegMeta,
    file: File,
    file_len: u64,
    buffered: bool,
    pages: Vec<Option<PageSlot>>,
    read_ops: u64,
    doc_count: u32,
    sess_count: u32,
    intervals_count: u32,
    doc_norms_off: u64,
    doc_fixed_off: u64,
    str_pool_off: u64,
    str_pool_data_off: u64,
    intervals_off: u64,
    dict_off: u64,
    postings_off: u64,
    stride: Vec<StrideItem>,
    norms_cache: Option<Vec<DocNorm>>,
    intervals_cache: Option<Vec<(i32, i32)>>,
}

impl SegmentReader {
    fn open(path: &Path) -> Result<Self> {
        let buffered = !crate::r1_hooks::R2Ablations::from_env().no_segidx_buf;
        Self::open_with_buffering(path, buffered)
    }

    fn open_with_buffering(path: &Path, buffered: bool) -> Result<Self> {
        let mut file = File::open(path)?;
        let file_len = file.metadata()?.len();
        let mut hdr = [0u8; 112];
        file.read_exact(&mut hdr)?;
        if &hdr[0..8] != SEG_MAGIC {
            return Err(anyhow!("segment bad magic: {}", path.display()));
        }
        let seg_id = u64::from_le_bytes(hdr[8..16].try_into()?);
        let doc_count = u32::from_le_bytes(hdr[16..20].try_into()?);
        let _term_count = u32::from_le_bytes(hdr[20..24].try_into()?);
        let stride_count = u32::from_le_bytes(hdr[24..28].try_into()?);
        let sess_count = u32::from_le_bytes(hdr[28..32].try_into()?);
        let intervals_count = u32::from_le_bytes(hdr[32..36].try_into()?);
        let doc_norms_off = u64::from_le_bytes(hdr[40..48].try_into()?);
        let doc_fixed_off = u64::from_le_bytes(hdr[48..56].try_into()?);
        let str_pool_off = u64::from_le_bytes(hdr[56..64].try_into()?);
        let str_pool_data_off = u64::from_le_bytes(hdr[64..72].try_into()?);
        let intervals_off = u64::from_le_bytes(hdr[72..80].try_into()?);
        let stride_off = u64::from_le_bytes(hdr[80..88].try_into()?);
        let dict_off = u64::from_le_bytes(hdr[88..96].try_into()?);
        let postings_off = u64::from_le_bytes(hdr[96..104].try_into()?);
        let stride_len = u64::from_le_bytes(hdr[104..112].try_into()?) as usize;

        file.seek(SeekFrom::Start(stride_off))?;
        let mut sbuf = vec![0u8; stride_len];
        file.read_exact(&mut sbuf)?;
        let mut stride = Vec::with_capacity(stride_count as usize);
        let mut p = 0usize;
        for _ in 0..stride_count {
            if p + 2 > sbuf.len() {
                return Err(anyhow!("corrupt stride"));
            }
            let tlen = u16::from_le_bytes(sbuf[p..p + 2].try_into()?) as usize;
            p += 2;
            if p + tlen + 12 > sbuf.len() {
                return Err(anyhow!("corrupt stride item"));
            }
            let first_term = String::from_utf8(sbuf[p..p + tlen].to_vec())?;
            p += tlen;
            let blk_off = u64::from_le_bytes(sbuf[p..p + 8].try_into()?);
            p += 8;
            let blk_len = u32::from_le_bytes(sbuf[p..p + 4].try_into()?);
            p += 4;
            stride.push(StrideItem {
                first_term,
                blk_off,
                blk_len,
            });
        }

        let (min_doc_id, max_doc_id) = if doc_count > 0 {
            let mut b4 = [0u8; 4];
            file.seek(SeekFrom::Start(doc_norms_off))?;
            file.read_exact(&mut b4)?;
            let lo = u32::from_le_bytes(b4);
            file.seek(SeekFrom::Start(
                doc_norms_off + (doc_count as u64 - 1) * DOC_NORM_BYTES as u64,
            ))?;
            file.read_exact(&mut b4)?;
            let hi = u32::from_le_bytes(b4);
            (lo, hi)
        } else {
            (0, 0)
        };

        let pages = if buffered {
            (0..SEG_BUF_PAGE_SLOTS).map(|_| None).collect()
        } else {
            Vec::new()
        };

        Ok(Self {
            meta: SegMeta {
                seg_id,
                doc_count,
                min_doc_id,
                max_doc_id,
            },
            file,
            file_len,
            buffered,
            pages,
            read_ops: 2 + if doc_count > 0 { 2 } else { 0 },
            doc_count,
            sess_count,
            intervals_count,
            doc_norms_off,
            doc_fixed_off,
            str_pool_off,
            str_pool_data_off,
            intervals_off,
            dict_off,
            postings_off,
            stride,
            norms_cache: None,
            intervals_cache: None,
        })
    }

    /// Read exact byte slice at `offset` through the 64 KiB aligned page cache when `buffered`
    /// is enabled, or via direct unbuffered `seek` + `read_exact` when ablated (`no_segidx_buf`).
    fn read_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<()> {
        if dst.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(dst.len() as u64)
            .ok_or_else(|| anyhow!("segment read offset overflow"))?;
        if end > self.file_len {
            return Err(anyhow!("segment read out of bounds ({end} > {})", self.file_len));
        }
        if !self.buffered || dst.len() > SEG_BUF_PAGE_SIZE {
            self.file.seek(SeekFrom::Start(offset))?;
            self.file.read_exact(dst)?;
            self.read_ops += 1;
            return Ok(());
        }

        let mut written = 0usize;
        while written < dst.len() {
            let cur_off = offset + written as u64;
            let page_idx = cur_off / SEG_BUF_PAGE_SIZE as u64;
            let in_page = (cur_off % SEG_BUF_PAGE_SIZE as u64) as usize;
            let slot_idx = (page_idx as usize) & (SEG_BUF_PAGE_SLOTS - 1);

            let miss = match self.pages[slot_idx] {
                Some(ref slot) => slot.page_idx != page_idx,
                None => true,
            };
            if miss {
                let page_start = page_idx * SEG_BUF_PAGE_SIZE as u64;
                let to_read = (self.file_len - page_start).min(SEG_BUF_PAGE_SIZE as u64) as usize;
                let mut buf = match self.pages[slot_idx].take() {
                    Some(mut old) => {
                        old.data.resize(to_read, 0);
                        old.data
                    }
                    None => vec![0u8; to_read],
                };
                self.file.seek(SeekFrom::Start(page_start))?;
                self.file.read_exact(&mut buf[..to_read])?;
                self.read_ops += 1;
                self.pages[slot_idx] = Some(PageSlot {
                    page_idx,
                    valid_len: to_read,
                    data: buf,
                });
            }
            let slot = self.pages[slot_idx].as_ref().unwrap();
            let avail = slot.valid_len.saturating_sub(in_page);
            let take = avail.min(dst.len() - written);
            if take == 0 {
                return Err(anyhow!("unexpected short buffered segment read"));
            }
            dst[written..written + take].copy_from_slice(&slot.data[in_page..in_page + take]);
            written += take;
        }
        Ok(())
    }

    fn verify_crc32c(path: &Path) -> Result<()> {
        let mut f = File::open(path)?;
        let len = f.metadata()?.len();
        if len < 116 {
            return Err(anyhow!("segment truncated"));
        }
        let mut buf = vec![0u8; 256 * 1024];
        let mut rem = (len - 4) as usize;
        let mut crc = 0u32;
        let mut first = true;
        while rem > 0 {
            let want = rem.min(buf.len());
            f.read_exact(&mut buf[..want])?;
            if first {
                if &buf[0..8] != SEG_MAGIC {
                    return Err(anyhow!("segment bad magic"));
                }
                first = false;
            }
            crc = crc32c_append(crc, &buf[..want]);
            rem -= want;
        }
        let mut tail = [0u8; 4];
        f.read_exact(&mut tail)?;
        if u32::from_le_bytes(tail) != crc {
            return Err(anyhow!("segment crc mismatch"));
        }
        Ok(())
    }

    fn find_global_doc(&mut self, target_global: u32) -> Result<Option<(u32, DocNorm)>> {
        if self.doc_count == 0
            || target_global < self.meta.min_doc_id
            || target_global > self.meta.max_doc_id
        {
            return Ok(None);
        }
        if let Some(ref c) = self.norms_cache {
            return Ok(c
                .binary_search_by_key(&target_global, |d| d.global_doc_id)
                .ok()
                .map(|i| (i as u32, c[i])));
        }
        let mut lo = 0u32;
        let mut hi = self.doc_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let dn = self.read_single_norm(mid)?;
            match dn.global_doc_id.cmp(&target_global) {
                Ordering::Equal => return Ok(Some((mid, dn))),
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
            }
        }
        Ok(None)
    }

    fn lookup_term(&mut self, term: &str) -> Result<Option<(u32, u64, u32)>> {
        if self.stride.is_empty() {
            return Ok(None);
        }
        let idx = match self
            .stride
            .binary_search_by(|s| s.first_term.as_str().cmp(term))
        {
            Ok(i) => i,
            Err(0) => return Ok(None),
            Err(i) => i - 1,
        };
        let item = &self.stride[idx];
        let item_off = self.dict_off + item.blk_off;
        let item_len = item.blk_len as usize;
        let mut buf = vec![0u8; item_len];
        self.read_at(item_off, &mut buf)?;
        let count = u16::from_le_bytes(buf[0..2].try_into()?) as usize;
        let mut p = 2usize;
        for _ in 0..count {
            let tlen = u16::from_le_bytes(buf[p..p + 2].try_into()?) as usize;
            p += 2;
            let t = std::str::from_utf8(&buf[p..p + tlen])?;
            p += tlen;
            let df = u32::from_le_bytes(buf[p..p + 4].try_into()?);
            p += 4;
            let po = u64::from_le_bytes(buf[p..p + 8].try_into()?);
            p += 8;
            let pl = u32::from_le_bytes(buf[p..p + 4].try_into()?);
            p += 4;
            match t.cmp(term) {
                Ordering::Equal => return Ok(Some((df, po, pl))),
                Ordering::Greater => return Ok(None),
                Ordering::Less => {}
            }
        }
        Ok(None)
    }

    fn read_posting_section(
        &mut self,
        post_off: u64,
        post_len: u32,
    ) -> Result<(Vec<BmwBlockHeader>, Vec<u8>)> {
        if post_len < 4 {
            return Err(anyhow!("posting section too short"));
        }
        let mut raw = vec![0u8; post_len as usize];
        self.read_at(self.postings_off + post_off, &mut raw)?;
        let blk_cnt = u32::from_le_bytes(raw[0..4].try_into()?) as usize;
        if blk_cnt == 0 {
            let data = raw[4..].to_vec();
            let mut tmp = Vec::new();
            decode_postings(&data, &mut tmp)?;
            let mut max_p = 0u16;
            let mut max_c = 0u16;
            let mut max_q = 0u16;
            let mut max_tot = 0u16;
            let last_doc = tmp.last().map(|p| p.doc_id).unwrap_or(0);
            for p in &tmp {
                max_p = max_p.max(p.tf_prose);
                max_c = max_c.max(p.tf_code);
                max_q = max_q.max(p.tf_quoted);
                max_tot = max_tot.max(
                    p.tf_prose
                        .saturating_add(p.tf_code)
                        .saturating_add(p.tf_quoted),
                );
            }
            let hdr = BmwBlockHeader {
                last_local_doc: last_doc,
                data_rel_off: 0,
                data_len: data.len() as u32,
                max_tf_p: max_p,
                max_tf_c: max_c,
                max_tf_q: max_q,
                max_tf_total: max_tot,
                has_user: true,
                min_dl_p: 0,
                min_dl_c: 0,
                min_dl_q: 0,
                min_dl_total: 0,
                blk_min_day: i32::MIN,
                blk_max_day: i32::MAX,
            };
            return Ok((vec![hdr], data));
        }
        let hdr_end = 4 + blk_cnt * BMW_HDR_BYTES;
        if hdr_end > raw.len() {
            return Err(anyhow!("corrupt bmw header table"));
        }
        let mut hdrs = Vec::with_capacity(blk_cnt);
        for i in 0..blk_cnt {
            let off = 4 + i * BMW_HDR_BYTES;
            hdrs.push(BmwBlockHeader::decode(&raw[off..off + BMW_HDR_BYTES]));
        }
        let data = raw[hdr_end..].to_vec();
        Ok((hdrs, data))
    }

    fn ensure_norms(&mut self) -> Result<()> {
        if self.norms_cache.is_none() {
            self.file.seek(SeekFrom::Start(self.doc_norms_off))?;
            let mut buf = vec![0u8; self.doc_count as usize * DOC_NORM_BYTES];
            self.file.read_exact(&mut buf)?;
            let mut out = Vec::with_capacity(self.doc_count as usize);
            for i in 0..self.doc_count as usize {
                out.push(DocNorm::decode(
                    &buf[i * DOC_NORM_BYTES..(i + 1) * DOC_NORM_BYTES],
                ));
            }
            self.norms_cache = Some(out);
        }
        Ok(())
    }

    fn read_single_norm(&mut self, local_doc: u32) -> Result<DocNorm> {
        if let Some(ref c) = self.norms_cache {
            return Ok(c[local_doc as usize]);
        }
        let off = self.doc_norms_off + local_doc as u64 * DOC_NORM_BYTES as u64;
        let mut b = [0u8; DOC_NORM_BYTES];
        self.read_at(off, &mut b)?;
        Ok(DocNorm::decode(&b))
    }

    fn ensure_intervals(&mut self) -> Result<()> {
        if self.intervals_cache.is_none() {
            self.file.seek(SeekFrom::Start(self.intervals_off))?;
            let mut buf = vec![0u8; self.intervals_count as usize * 8];
            self.file.read_exact(&mut buf)?;
            let mut out = Vec::with_capacity(self.intervals_count as usize);
            for i in 0..self.intervals_count as usize {
                let s = i32::from_le_bytes(buf[i * 8..i * 8 + 4].try_into().unwrap());
                let e = i32::from_le_bytes(buf[i * 8 + 4..i * 8 + 8].try_into().unwrap());
                out.push((s, e));
            }
            self.intervals_cache = Some(out);
        }
        Ok(())
    }

    fn doc_overlaps_window(&mut self, start: u32, count: u16, lo: i32, hi: i32) -> Result<bool> {
        if count == 0 {
            return Ok(false);
        }
        if let Some(ref ivs) = self.intervals_cache {
            let s = start as usize;
            return Ok(intervals_overlap(&ivs[s..s + count as usize], lo, hi));
        }
        let mut buf = vec![0u8; count as usize * 8];
        self.read_at(self.intervals_off + start as u64 * 8, &mut buf)?;
        for i in 0..count as usize {
            let s = i32::from_le_bytes(buf[i * 8..i * 8 + 4].try_into().unwrap());
            let e = i32::from_le_bytes(buf[i * 8 + 4..i * 8 + 8].try_into().unwrap());
            if s <= hi && e >= lo {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn read_full_doc(&mut self, local_doc: u32) -> Result<DocRecord> {
        let off = self.doc_fixed_off + local_doc as u64 * SEG_DOC_FIXED_BYTES as u64;
        let mut b = [0u8; SEG_DOC_FIXED_BYTES];
        self.read_at(off, &mut b)?;
        let f = SegDocFixed::decode(&b);

        let mut soff_b = [0u8; 4];
        self.read_at(self.str_pool_off + f.sess_idx as u64 * 4, &mut soff_b)?;
        let soff = u32::from_le_bytes(soff_b) as u64;
        let mut p = self.str_pool_data_off + soff;
        let mut len_b = [0u8; 2];
        self.read_at(p, &mut len_b)?;
        p += 2;
        let slen = u16::from_le_bytes(len_b) as usize;
        let mut sb = vec![0u8; slen];
        self.read_at(p, &mut sb)?;
        p += slen as u64;
        self.read_at(p, &mut len_b)?;
        p += 2;
        let rlen = u16::from_le_bytes(len_b) as usize;
        let mut rb = vec![0u8; rlen];
        self.read_at(p, &mut rb)?;

        let mut bid_b = vec![0u8; f.block_id_len as usize];
        self.read_at(self.str_pool_data_off + f.block_id_off as u64, &mut bid_b)?;

        let mut intervals = Vec::with_capacity(f.interval_count as usize);
        if f.interval_count > 0 {
            let mut ibuf = vec![0u8; f.interval_count as usize * 8];
            self.read_at(self.intervals_off + f.interval_start as u64 * 8, &mut ibuf)?;
            for i in 0..f.interval_count as usize {
                let s = i32::from_le_bytes(ibuf[i * 8..i * 8 + 4].try_into().unwrap());
                let e = i32::from_le_bytes(ibuf[i * 8 + 4..i * 8 + 8].try_into().unwrap());
                intervals.push((s, e));
            }
        }

        Ok(DocRecord {
            doc_id: f.global_doc_id,
            session_id: String::from_utf8(sb)?,
            rel_path: String::from_utf8(rb)?,
            block_id: String::from_utf8(bid_b)?,
            role: f.role,
            dl_prose: f.dl_prose,
            dl_code: f.dl_code,
            dl_quoted: f.dl_quoted,
            raw_byte_start: f.raw_byte_start,
            raw_byte_len: f.raw_byte_len,
            decoded_byte_len: f.decoded_byte_len,
            line_number: f.line_number,
            body_crc32c: f.body_crc32c,
            intervals,
        })
    }
}

fn count_dead_postings_in_section(
    hdrs: &[BmwBlockHeader],
    data: &[u8],
    dead_locals_sorted: &[u32],
) -> Result<u64> {
    if dead_locals_sorted.is_empty() || hdrs.is_empty() {
        return Ok(0);
    }
    let mut dead_hits = 0u64;
    let mut p_dec = Vec::new();
    let mut last_decoded_bi: Option<usize> = None;

    for &target in dead_locals_sorted {
        let bi = hdrs.partition_point(|h| h.last_local_doc < target);
        if bi >= hdrs.len() {
            break;
        }
        if last_decoded_bi != Some(bi) {
            p_dec.clear();
            let h = hdrs[bi];
            let s = h.data_rel_off as usize;
            let e = s + h.data_len as usize;
            decode_postings(&data[s..e], &mut p_dec)?;
            last_decoded_bi = Some(bi);
        }
        if p_dec.binary_search_by_key(&target, |p| p.doc_id).is_ok() {
            dead_hits += 1;
        }
    }
    Ok(dead_hits)
}

// ---------------------------------------------------------------------------
// Epoch-stamped WAL & monotonic-epoch session metadata journal

fn write_str(s: &str, out: &mut Vec<u8>) {
    let b = s.as_bytes();
    write_uvarint(b.len() as u64, out);
    out.extend_from_slice(b);
}

fn read_str(buf: &[u8], pos: &mut usize) -> Option<String> {
    let len = read_uvarint(buf, pos)? as usize;
    if *pos + len > buf.len() {
        return None;
    }
    let s = std::str::from_utf8(&buf[*pos..*pos + len]).ok()?.to_string();
    *pos += len;
    Some(s)
}

fn write_wal_frame(path: &Path, wal_epoch: u64, op: u8, payload: &[u8]) -> Result<()> {
    let mut frame = Vec::with_capacity(21 + payload.len());
    frame.extend_from_slice(&WAL_FRAME_MAGIC.to_le_bytes());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(&wal_epoch.to_le_bytes());
    frame.push(op);
    frame.extend_from_slice(payload);
    let crc = crc32c(&frame);
    frame.extend_from_slice(&crc.to_le_bytes());

    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(&frame)?;
    f.sync_data()?;
    Ok(())
}

fn read_wal_frames(path: &Path, expected_epoch: u64) -> Result<(Vec<(u8, Vec<u8>)>, u64, bool)> {
    if !path.exists() {
        return Ok((Vec::new(), 0, false));
    }
    let data = fs::read(path)?;
    let mut pos = 0usize;
    let mut frames = Vec::new();
    let mut had_corrupt = false;
    while pos < data.len() {
        if pos + 21 > data.len() {
            had_corrupt = true;
            break;
        }
        let magic = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap());
        if magic != WAL_FRAME_MAGIC {
            had_corrupt = true;
            break;
        }
        let plen = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let frame_end = pos.saturating_add(17).saturating_add(plen).saturating_add(4);
        if frame_end > data.len() {
            had_corrupt = true;
            break;
        }
        let stored_crc = u32::from_le_bytes(data[frame_end - 4..frame_end].try_into().unwrap());
        if stored_crc != crc32c(&data[pos..frame_end - 4]) {
            had_corrupt = true;
            break;
        }
        let ep = u64::from_le_bytes(data[pos + 8..pos + 16].try_into().unwrap());
        let op = data[pos + 16];
        if ep == expected_epoch {
            frames.push((op, data[pos + 17..frame_end - 4].to_vec()));
        }
        pos = frame_end;
    }
    Ok((frames, pos as u64, had_corrupt))
}

fn write_jrn_frame(path: &Path, op: u8, payload: &[u8]) -> Result<()> {
    let mut frame = Vec::with_capacity(13 + payload.len());
    frame.extend_from_slice(&JRN_FRAME_MAGIC.to_le_bytes());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.push(op);
    frame.extend_from_slice(payload);
    let crc = crc32c(&frame);
    frame.extend_from_slice(&crc.to_le_bytes());

    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(&frame)?;
    f.sync_data()?;
    Ok(())
}

fn read_jrn_frames(path: &Path) -> Result<(Vec<(u8, Vec<u8>)>, u64, bool)> {
    if !path.exists() {
        return Ok((Vec::new(), 0, false));
    }
    let data = fs::read(path)?;
    let mut pos = 0usize;
    let mut frames = Vec::new();
    let mut had_corrupt = false;
    while pos < data.len() {
        if pos + 13 > data.len() {
            had_corrupt = true;
            break;
        }
        let magic = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap());
        if magic != JRN_FRAME_MAGIC {
            had_corrupt = true;
            break;
        }
        let plen = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let frame_end = pos.saturating_add(9).saturating_add(plen).saturating_add(4);
        if frame_end > data.len() {
            had_corrupt = true;
            break;
        }
        let stored_crc = u32::from_le_bytes(data[frame_end - 4..frame_end].try_into().unwrap());
        if stored_crc != crc32c(&data[pos..frame_end - 4]) {
            had_corrupt = true;
            break;
        }
        let op = data[pos + 8];
        frames.push((op, data[pos + 9..frame_end - 4].to_vec()));
        pos = frame_end;
    }
    Ok((frames, pos as u64, had_corrupt))
}

fn encode_wal_add_doc(doc: &IndexedDocData) -> Vec<u8> {
    let mut b = Vec::with_capacity(256 + doc.terms.len() * 12);
    let r = &doc.rec;
    write_uvarint(r.doc_id as u64, &mut b);
    write_str(&r.session_id, &mut b);
    write_str(&r.rel_path, &mut b);
    write_str(&r.block_id, &mut b);
    b.push(r.role);
    write_uvarint(r.dl_prose as u64, &mut b);
    write_uvarint(r.dl_code as u64, &mut b);
    write_uvarint(r.dl_quoted as u64, &mut b);
    write_uvarint(r.raw_byte_start, &mut b);
    write_uvarint(r.raw_byte_len as u64, &mut b);
    write_uvarint(r.decoded_byte_len as u64, &mut b);
    write_uvarint(r.line_number as u64, &mut b);
    b.extend_from_slice(&r.body_crc32c.to_le_bytes());
    write_uvarint(r.intervals.len() as u64, &mut b);
    for &(s, e) in &r.intervals {
        b.extend_from_slice(&s.to_le_bytes());
        b.extend_from_slice(&e.to_le_bytes());
    }
    write_uvarint(doc.terms.len() as u64, &mut b);
    for (t, tp, tc, tq) in &doc.terms {
        write_str(t, &mut b);
        write_uvarint(*tp as u64, &mut b);
        write_uvarint(*tc as u64, &mut b);
        write_uvarint(*tq as u64, &mut b);
    }
    b
}

fn decode_wal_add_doc(buf: &[u8]) -> Option<IndexedDocData> {
    let mut p = 0usize;
    let doc_id = read_uvarint(buf, &mut p)? as u32;
    let session_id = read_str(buf, &mut p)?;
    let rel_path = read_str(buf, &mut p)?;
    let block_id = read_str(buf, &mut p)?;
    let role = *buf.get(p)?;
    p += 1;
    let dl_prose = read_uvarint(buf, &mut p)? as u32;
    let dl_code = read_uvarint(buf, &mut p)? as u32;
    let dl_quoted = read_uvarint(buf, &mut p)? as u32;
    let raw_byte_start = read_uvarint(buf, &mut p)?;
    let raw_byte_len = read_uvarint(buf, &mut p)? as u32;
    let decoded_byte_len = read_uvarint(buf, &mut p)? as u32;
    let line_number = read_uvarint(buf, &mut p)? as u32;
    if p + 4 > buf.len() {
        return None;
    }
    let body_crc32c = u32::from_le_bytes(buf[p..p + 4].try_into().ok()?);
    p += 4;
    let icnt = read_uvarint(buf, &mut p)? as usize;
    let mut intervals = Vec::with_capacity(icnt);
    for _ in 0..icnt {
        if p + 8 > buf.len() {
            return None;
        }
        let s = i32::from_le_bytes(buf[p..p + 4].try_into().ok()?);
        let e = i32::from_le_bytes(buf[p + 4..p + 8].try_into().ok()?);
        p += 8;
        intervals.push((s, e));
    }
    let tcnt = read_uvarint(buf, &mut p)? as usize;
    let mut terms = Vec::with_capacity(tcnt);
    for _ in 0..tcnt {
        let t = read_str(buf, &mut p)?;
        let tp = read_uvarint(buf, &mut p)? as u16;
        let tc = read_uvarint(buf, &mut p)? as u16;
        let tq = read_uvarint(buf, &mut p)? as u16;
        terms.push((t, tp, tc, tq));
    }
    Some(IndexedDocData {
        rec: DocRecord {
            doc_id,
            session_id,
            rel_path,
            block_id,
            role,
            dl_prose,
            dl_code,
            dl_quoted,
            raw_byte_start,
            raw_byte_len,
            decoded_byte_len,
            line_number,
            body_crc32c,
            intervals,
        },
        terms,
    })
}

fn encode_wal_tombstone(doc_id: u32, dl_p: u32, dl_c: u32, dl_q: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(20);
    write_uvarint(doc_id as u64, &mut b);
    write_uvarint(dl_p as u64, &mut b);
    write_uvarint(dl_c as u64, &mut b);
    write_uvarint(dl_q as u64, &mut b);
    b
}

fn decode_wal_tombstone(buf: &[u8]) -> Option<(u32, u32, u32, u32)> {
    let mut p = 0usize;
    let doc_id = read_uvarint(buf, &mut p)? as u32;
    let dl_p = read_uvarint(buf, &mut p)? as u32;
    let dl_c = read_uvarint(buf, &mut p)? as u32;
    let dl_q = read_uvarint(buf, &mut p)? as u32;
    Some((doc_id, dl_p, dl_c, dl_q))
}

#[derive(Debug, Clone)]
pub(crate) struct SessionJournalEntry {
    pub session_id: String,
    pub host_key: String,
    pub rel_path: String,
    pub title: String,
    pub date: String,
    pub host: String,
    pub event_at: Option<String>,
    pub file_size: u64,
    pub file_mtime_ns: u64,
    pub file_crc32c: u32,
    pub doc_ids: Vec<u32>,
}

impl SessionJournalEntry {
    pub(crate) fn to_index_entry(&self) -> SessionIndexEntry {
        SessionIndexEntry {
            session_id: self.session_id.clone(),
            date: self.date.clone(),
            title: self.title.clone(),
            raw_rel_path: self.rel_path.clone(),
            host: self.host.clone(),
            event_at: self.event_at.clone(),
            recorded_at: None,
        }
    }
}

fn encode_jrn_upsert(e: &SessionJournalEntry) -> Vec<u8> {
    let mut b = Vec::with_capacity(160 + e.doc_ids.len() * 4);
    write_str(&e.session_id, &mut b);
    write_str(&e.host_key, &mut b);
    write_str(&e.rel_path, &mut b);
    write_str(&e.title, &mut b);
    write_str(&e.date, &mut b);
    write_str(&e.host, &mut b);
    write_str(e.event_at.as_deref().unwrap_or(""), &mut b);
    b.extend_from_slice(&e.file_size.to_le_bytes());
    b.extend_from_slice(&e.file_mtime_ns.to_le_bytes());
    b.extend_from_slice(&e.file_crc32c.to_le_bytes());
    write_uvarint(e.doc_ids.len() as u64, &mut b);
    for &d in &e.doc_ids {
        write_uvarint(d as u64, &mut b);
    }
    b
}

fn decode_jrn_upsert(payload: &[u8]) -> Option<SessionJournalEntry> {
    let mut p = 0usize;
    let session_id = read_str(payload, &mut p)?;
    let host_key = read_str(payload, &mut p)?;
    let rel_path = read_str(payload, &mut p)?;
    let title = read_str(payload, &mut p)?;
    let date = read_str(payload, &mut p)?;
    let host = read_str(payload, &mut p)?;
    let event_at_raw = read_str(payload, &mut p)?;
    if p + 20 > payload.len() {
        return None;
    }
    let file_size = u64::from_le_bytes(payload[p..p + 8].try_into().ok()?);
    let file_mtime_ns = u64::from_le_bytes(payload[p + 8..p + 16].try_into().ok()?);
    let file_crc32c = u32::from_le_bytes(payload[p + 16..p + 20].try_into().ok()?);
    p += 20;
    let cnt = read_uvarint(payload, &mut p)? as usize;
    let mut doc_ids = Vec::with_capacity(cnt);
    for _ in 0..cnt {
        doc_ids.push(read_uvarint(payload, &mut p)? as u32);
    }
    Some(SessionJournalEntry {
        session_id,
        host_key,
        rel_path,
        title,
        date,
        host,
        event_at: (!event_at_raw.is_empty()).then_some(event_at_raw),
        file_size,
        file_mtime_ns,
        file_crc32c,
        doc_ids,
    })
}

fn encode_jrn_append_doc(
    sid: &str,
    rel_path: &str,
    file_size: u64,
    file_mtime_ns: u64,
    file_crc32c: u32,
    doc_id: u32,
) -> Vec<u8> {
    let mut b = Vec::with_capacity(96);
    write_str(sid, &mut b);
    write_str(rel_path, &mut b);
    b.extend_from_slice(&file_size.to_le_bytes());
    b.extend_from_slice(&file_mtime_ns.to_le_bytes());
    b.extend_from_slice(&file_crc32c.to_le_bytes());
    write_uvarint(doc_id as u64, &mut b);
    b
}

fn encode_jrn_update_title(
    sid: &str,
    title: &str,
    file_size: u64,
    file_mtime_ns: u64,
    file_crc32c: u32,
) -> Vec<u8> {
    let mut b = Vec::with_capacity(96);
    write_str(sid, &mut b);
    write_str(title, &mut b);
    b.extend_from_slice(&file_size.to_le_bytes());
    b.extend_from_slice(&file_mtime_ns.to_le_bytes());
    b.extend_from_slice(&file_crc32c.to_le_bytes());
    b
}

fn encode_jrn_delete(sid: &str) -> Vec<u8> {
    let mut b = Vec::new();
    write_str(sid, &mut b);
    b
}

fn load_meta_journal(path: &Path) -> Result<(HashMap<String, SessionJournalEntry>, u64, bool)> {
    let (frames, valid_off, corrupt) = read_jrn_frames(path)?;
    let mut map: HashMap<String, SessionJournalEntry> = HashMap::new();
    for (op, payload) in frames {
        let mut p = 0usize;
        match op {
            JRN_OP_UPSERT_SESSION => {
                if let Some(entry) = decode_jrn_upsert(&payload) {
                    map.insert(entry.session_id.clone(), entry);
                }
            }
            JRN_OP_APPEND_DOC => {
                if let (Some(sid), Some(rel)) =
                    (read_str(&payload, &mut p), read_str(&payload, &mut p))
                {
                    if p + 20 <= payload.len() {
                        let fsz = u64::from_le_bytes(payload[p..p + 8].try_into().unwrap());
                        let fmt = u64::from_le_bytes(payload[p + 8..p + 16].try_into().unwrap());
                        let fcrc = u32::from_le_bytes(payload[p + 16..p + 20].try_into().unwrap());
                        p += 20;
                        if let Some(did) = read_uvarint(&payload, &mut p) {
                            let entry = map.entry(sid.clone()).or_insert_with(|| {
                                SessionJournalEntry {
                                    session_id: sid,
                                    host_key: String::new(),
                                    rel_path: rel.clone(),
                                    title: String::new(),
                                    date: String::new(),
                                    host: String::new(),
                                    event_at: None,
                                    file_size: fsz,
                                    file_mtime_ns: fmt,
                                    file_crc32c: fcrc,
                                    doc_ids: Vec::new(),
                                }
                            });
                            entry.rel_path = rel;
                            entry.file_size = fsz;
                            entry.file_mtime_ns = fmt;
                            entry.file_crc32c = fcrc;
                            if !entry.doc_ids.contains(&(did as u32)) {
                                entry.doc_ids.push(did as u32);
                            }
                        }
                    }
                }
            }
            JRN_OP_UPDATE_TITLE => {
                if let (Some(sid), Some(title)) =
                    (read_str(&payload, &mut p), read_str(&payload, &mut p))
                {
                    if p + 20 <= payload.len() {
                        let fsz = u64::from_le_bytes(payload[p..p + 8].try_into().unwrap());
                        let fmt = u64::from_le_bytes(payload[p + 8..p + 16].try_into().unwrap());
                        let fcrc = u32::from_le_bytes(payload[p + 16..p + 20].try_into().unwrap());
                        if let Some(entry) = map.get_mut(&sid) {
                            entry.title = title;
                            entry.file_size = fsz;
                            entry.file_mtime_ns = fmt;
                            entry.file_crc32c = fcrc;
                        }
                    }
                }
            }
            JRN_OP_DELETE_SESSION => {
                if let Some(sid) = read_str(&payload, &mut p) {
                    map.remove(&sid);
                }
            }
            _ => {}
        }
    }
    Ok((map, valid_off, corrupt))
}

/// Write compacted journal snapshot to a BRAND-NEW unique `journal_<jrn_epoch>.jrn` (`sync_all()`,
/// ZERO delete-before-rename!). Caller publishes manifest with `jrn_epoch` BEFORE deleting older epoch.
fn write_meta_journal_epoch(
    path: &Path,
    map: &HashMap<String, SessionJournalEntry>,
) -> Result<()> {
    if path.exists() {
        return Err(anyhow!(
            "refusing to overwrite existing journal epoch: {}",
            path.display()
        ));
    }
    let tmp = path.with_extension(format!("jrn.{}.tmp", uuid::Uuid::new_v4().simple()));
    let write_res = (|| -> Result<()> {
        let f = File::create(&tmp)?;
        let mut w = BufWriter::with_capacity(256 * 1024, f);
        let mut keys: Vec<&String> = map.keys().collect();
        keys.sort();
        for sid in keys {
            let payload = encode_jrn_upsert(&map[sid]);
            let mut frame = Vec::with_capacity(13 + payload.len());
            frame.extend_from_slice(&JRN_FRAME_MAGIC.to_le_bytes());
            frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            frame.push(JRN_OP_UPSERT_SESSION);
            frame.extend_from_slice(&payload);
            let crc = crc32c(&frame);
            frame.extend_from_slice(&crc.to_le_bytes());
            w.write_all(&frame)?;
        }
        w.flush()?;
        w.get_ref().sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Pending session index journal (`BUG-6`: avoid 4 MiB INDEX.md/index_meta.json rewrite on append)

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingAddSession {
    base_meta_size: u64,
    base_meta_mtime_ns: u64,
    entry: SessionIndexEntry,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingUpdateTitle {
    base_meta_size: u64,
    base_meta_mtime_ns: u64,
    session_id: String,
    title: String,
}

fn pending_journal_path(store: &ProjectStore) -> PathBuf {
    store.segidx_dir().join("pending_sessions.jrn")
}

fn write_pending_frame(path: &Path, op: u8, payload: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut frame = Vec::with_capacity(13 + payload.len());
    frame.extend_from_slice(&PEND_FRAME_MAGIC.to_le_bytes());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.push(op);
    frame.extend_from_slice(payload);
    let crc = crc32c(&frame);
    frame.extend_from_slice(&crc.to_le_bytes());

    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(&frame)?;
    f.sync_data()?;
    Ok(())
}

pub(crate) fn append_pending_session(
    store: &ProjectStore,
    base_size: u64,
    base_mtime_ns: u64,
    entry: &SessionIndexEntry,
) -> Result<()> {
    let payload = serde_json::to_vec(&PendingAddSession {
        base_meta_size: base_size,
        base_meta_mtime_ns: base_mtime_ns,
        entry: entry.clone(),
    })?;
    write_pending_frame(&pending_journal_path(store), PEND_OP_ADD_SESSION, &payload)
}

pub(crate) fn append_pending_title(
    store: &ProjectStore,
    base_size: u64,
    base_meta_mtime_ns: u64,
    session_id: &str,
    title: &str,
) -> Result<()> {
    let payload = serde_json::to_vec(&PendingUpdateTitle {
        base_meta_size: base_size,
        base_meta_mtime_ns,
        session_id: session_id.to_string(),
        title: title.to_string(),
    })?;
    write_pending_frame(&pending_journal_path(store), PEND_OP_UPDATE_TITLE, &payload)
}

pub(crate) fn clear_pending_sessions(store: &ProjectStore) {
    let _ = fs::remove_file(pending_journal_path(store));
}

pub(crate) fn has_pending_sessions(store: &ProjectStore) -> bool {
    pending_journal_path(store).is_file()
}

/// Overlay matching `pending_sessions.jrn` entries onto `meta` iff `index_meta.json`'s `(size, mtime_ns)` matches!
pub(crate) fn overlay_pending_sessions(
    store: &ProjectStore,
    meta: &mut IndexMeta,
    meta_size: u64,
    meta_mtime_ns: u64,
) -> usize {
    let path = pending_journal_path(store);
    let Ok(data) = fs::read(&path) else {
        return 0;
    };
    let mut pos = 0usize;
    let mut applied = 0usize;
    while pos + 13 <= data.len() {
        let magic = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap());
        if magic != PEND_FRAME_MAGIC {
            break;
        }
        let plen = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let end = pos.saturating_add(9).saturating_add(plen).saturating_add(4);
        if end > data.len() {
            break;
        }
        let stored_crc = u32::from_le_bytes(data[end - 4..end].try_into().unwrap());
        if stored_crc != crc32c(&data[pos..end - 4]) {
            break;
        }
        let op = data[pos + 8];
        let payload = &data[pos + 9..end - 4];
        match op {
            PEND_OP_ADD_SESSION => {
                if let Ok(add) = serde_json::from_slice::<PendingAddSession>(payload) {
                    if add.base_meta_size == meta_size && add.base_meta_mtime_ns == meta_mtime_ns {
                        if let Some(ex) = meta
                            .sessions
                            .iter_mut()
                            .find(|s| s.session_id == add.entry.session_id)
                        {
                            *ex = add.entry;
                        } else {
                            meta.sessions.insert(0, add.entry);
                        }
                        applied += 1;
                    }
                }
            }
            PEND_OP_UPDATE_TITLE => {
                if let Ok(upd) = serde_json::from_slice::<PendingUpdateTitle>(payload) {
                    if upd.base_meta_size == meta_size && upd.base_meta_mtime_ns == meta_mtime_ns {
                        if let Some(ex) = meta
                            .sessions
                            .iter_mut()
                            .find(|s| s.session_id == upd.session_id)
                        {
                            ex.title = upd.title;
                            applied += 1;
                        }
                    }
                }
            }
            _ => {}
        }
        pos = end;
    }
    applied
}

// ---------------------------------------------------------------------------
// Fast Rules Snapshot (`rules_snap.json`) to avoid parsing multi-MiB index_meta.json at 10k sessions

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RulesSnapshot {
    pub index_meta_size: u64,
    pub index_meta_mtime_ns: u64,
    pub session_count: usize,
    pub rules: Vec<LongTermRule>,
    pub retired_rules: Vec<RetiredRule>,
    pub damaged: Vec<Damage>,
    /// Month-subdir mtimes under `sessions/` when snapshot was built/updated.
    pub dir_mtimes: Vec<(String, u64)>,
}

fn collect_sessions_dir_mtimes(store: &ProjectStore) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let root = store.root.join("sessions");
    let Ok(rm) = file_stat(&root) else {
        return out;
    };
    out.push((".".to_string(), rm.1));
    let Ok(rd) = fs::read_dir(&root) else {
        return out;
    };
    for entry in rd.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with(['_', '.']) {
                if let Ok((_, mt)) = file_stat(&entry.path()) {
                    out.push((name, mt));
                }
            }
        }
    }
    out.sort();
    out
}

fn write_small_file_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", uuid::Uuid::new_v4().simple()));
    let res = (|| -> Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_data()?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

pub(crate) fn save_rules_snapshot(store: &ProjectStore, meta: &IndexMeta) -> Result<()> {
    let dir = store.segidx_dir();
    if !dir.is_dir() {
        return Ok(());
    }
    let Ok((sz, mt)) = file_stat(&store.index_meta_path()) else {
        return Ok(());
    };
    let snap = RulesSnapshot {
        index_meta_size: sz,
        index_meta_mtime_ns: mt,
        session_count: meta.sessions.len(),
        rules: meta.rules.clone(),
        retired_rules: meta.retired_rules.clone(),
        damaged: meta.damaged.clone(),
        dir_mtimes: collect_sessions_dir_mtimes(store),
    };
    let path = dir.join("rules_snap.json");
    let bytes = serde_json::to_vec(&snap)?;
    write_small_file_atomic(&path, &bytes)
}

pub(crate) fn refresh_rules_snapshot_dir_mtimes(store: &ProjectStore, session_delta: isize) {
    let path = store.segidx_dir().join("rules_snap.json");
    let Ok(raw) = fs::read(&path) else {
        return;
    };
    let Ok(mut snap) = serde_json::from_slice::<RulesSnapshot>(&raw) else {
        return;
    };
    snap.session_count = snap.session_count.saturating_add_signed(session_delta);
    snap.dir_mtimes = collect_sessions_dir_mtimes(store);
    if let Ok(bytes) = serde_json::to_vec(&snap) {
        let _ = write_small_file_atomic(&path, &bytes);
    }
}

pub(crate) fn load_valid_rules_snapshot(store: &ProjectStore) -> Option<RulesSnapshot> {
    if store.stale_path().try_exists().ok().unwrap_or(true) {
        return None;
    }
    let (sz, mt) = file_stat(&store.index_meta_path()).ok()?;
    let raw = fs::read(store.segidx_dir().join("rules_snap.json")).ok()?;
    let snap: RulesSnapshot = serde_json::from_slice(&raw).ok()?;
    if snap.index_meta_size != sz || snap.index_meta_mtime_ns != mt {
        return None;
    }
    if snap.dir_mtimes != collect_sessions_dir_mtimes(store) {
        return None;
    }
    Some(snap)
}

// ---------------------------------------------------------------------------
// Parsing canonical Tbrain session Markdown into IndexedDocData

fn block_to_indexed(
    doc_id: u32,
    session_id: &str,
    rel_path: &str,
    block: &MessageBlock,
    raw_byte_start: u64,
    raw_byte_len: u32,
    line_number: u32,
) -> IndexedDocData {
    let (prose, code, quoted, _) = split_fields_with_spans(&block.content);
    let tok = tokenize_fields_tbrain(&prose, &code, &quoted);
    let intervals = extract_intervals_tbrain(&block.timestamp, &block.role, &prose, &quoted);
    let role = if block.role == "user" { 1u8 } else { 0u8 };
    let body_crc = crc32c(block.content.as_bytes());
    IndexedDocData {
        rec: DocRecord {
            doc_id,
            session_id: session_id.to_string(),
            rel_path: rel_path.to_string(),
            block_id: block.block_id.clone(),
            role,
            dl_prose: tok.dl_prose,
            dl_code: tok.dl_code,
            dl_quoted: tok.dl_quoted,
            raw_byte_start,
            raw_byte_len,
            decoded_byte_len: block.content.len() as u32,
            line_number,
            body_crc32c: body_crc,
            intervals,
        },
        terms: tok.terms,
    }
}

struct ParsedForIndex {
    session_id: String,
    host_key: String,
    rel_path: String,
    title: String,
    date: String,
    host: String,
    event_at: Option<String>,
    file_size: u64,
    file_mtime_ns: u64,
    file_crc32c: u32,
    blocks: Vec<(MessageBlock, u64, u32, u32)>, // (block, raw_body_start, raw_body_len, line_number)
}

fn parse_session_for_index(store_root: &Path, abs_path: &Path) -> Result<ParsedForIndex> {
    let rel_path = abs_path
        .strip_prefix(store_root)
        .with_context(|| format!("path {} not under {}", abs_path.display(), store_root.display()))?
        .to_string_lossy()
        .replace('\\', "/");
    let (file_size, file_mtime_ns) = file_stat(abs_path)?;
    let raw_bytes = fs::read(abs_path)?;
    let file_crc32c = crc32c(&raw_bytes);
    let raw = String::from_utf8(raw_bytes)
        .with_context(|| format!("invalid utf-8 session {}", abs_path.display()))?;
    let (parsed, spans) = parse_session_with_spans_light(&raw);
    if parsed.session_id.is_empty() {
        return Err(anyhow!("empty session_id in {rel_path}"));
    }
    let host_key = if !parsed.host.is_empty() && !parsed.host_session_id.is_empty() {
        format!("{}:{}", parsed.host.to_ascii_lowercase(), parsed.host_session_id)
    } else {
        String::new()
    };
    let date = parse_flexible_timestamp(&parsed.started_at)
        .map(|at| at.date_naive().to_string())
        .unwrap_or_default();
    let event_at = (!parsed.started_at.is_empty()).then(|| parsed.started_at.clone());
    let mut blocks = Vec::with_capacity(parsed.blocks.len());
    for (block, span) in parsed.blocks.into_iter().zip(&spans) {
        if block.role == NOTICE {
            continue;
        }
        blocks.push((
            block,
            span.body as u64,
            (span.end - span.body) as u32,
            span.line as u32,
        ));
    }
    Ok(ParsedForIndex {
        session_id: parsed.session_id,
        host_key,
        rel_path,
        title: parsed.title,
        date,
        host: parsed.host,
        event_at,
        file_size,
        file_mtime_ns,
        file_crc32c,
        blocks,
    })
}

// ---------------------------------------------------------------------------
// Block-Max WAND Cursor

struct BmwCursor {
    idf: f64,
    hdrs: Vec<BmwBlockHeader>,
    block_ubs: Vec<f64>,
    max_ub: f64,
    data: Vec<u8>,
    blk_idx: usize,
    decoded_blk: Option<usize>,
    postings: Vec<Posting>,
    pos_in_blk: usize,
    cur_doc: u32,
}

impl BmwCursor {
    fn new(
        mode: ScoringMode,
        idf: f64,
        hdrs: Vec<BmwBlockHeader>,
        data: Vec<u8>,
        stats: &CorpusStats,
    ) -> Result<Self> {
        let mut block_ubs = Vec::with_capacity(hdrs.len());
        let mut max_ub = 0.0f64;
        for h in &hdrs {
            let ub = block_upper_bound(mode, idf, h, stats);
            max_ub = max_ub.max(ub);
            block_ubs.push(ub);
        }
        let mut c = Self {
            idf,
            hdrs,
            block_ubs,
            max_ub,
            data,
            blk_idx: 0,
            decoded_blk: None,
            postings: Vec::new(),
            pos_in_blk: 0,
            cur_doc: u32::MAX,
        };
        if !c.hdrs.is_empty() {
            c.decode_current_block()?;
        }
        Ok(c)
    }

    fn decode_current_block(&mut self) -> Result<()> {
        if self.blk_idx >= self.hdrs.len() {
            self.cur_doc = u32::MAX;
            return Ok(());
        }
        if self.decoded_blk != Some(self.blk_idx) {
            self.postings.clear();
            let h = self.hdrs[self.blk_idx];
            let s = h.data_rel_off as usize;
            let e = s + h.data_len as usize;
            if e > self.data.len() {
                return Err(anyhow!("corrupt bmw posting slice"));
            }
            decode_postings(&self.data[s..e], &mut self.postings)?;
            self.decoded_blk = Some(self.blk_idx);
            self.pos_in_blk = 0;
        }
        if self.pos_in_blk < self.postings.len() {
            self.cur_doc = self.postings[self.pos_in_blk].doc_id;
        } else {
            self.cur_doc = u32::MAX;
        }
        Ok(())
    }

    #[inline]
    fn current_posting(&self) -> Posting {
        self.postings[self.pos_in_blk]
    }

    #[inline]
    fn shallow_block_for(&self, target_doc: u32) -> Option<usize> {
        let mut bi = self.blk_idx;
        while bi < self.hdrs.len() && self.hdrs[bi].last_local_doc < target_doc {
            bi += 1;
        }
        if bi < self.hdrs.len() {
            Some(bi)
        } else {
            None
        }
    }

    fn advance_to(&mut self, target_doc: u32) -> Result<()> {
        if self.cur_doc >= target_doc {
            return Ok(());
        }
        while self.blk_idx < self.hdrs.len() && self.hdrs[self.blk_idx].last_local_doc < target_doc {
            self.blk_idx += 1;
        }
        if self.blk_idx >= self.hdrs.len() {
            self.cur_doc = u32::MAX;
            return Ok(());
        }
        self.decode_current_block()?;
        while self.pos_in_blk < self.postings.len()
            && self.postings[self.pos_in_blk].doc_id < target_doc
        {
            self.pos_in_blk += 1;
        }
        if self.pos_in_blk < self.postings.len() {
            self.cur_doc = self.postings[self.pos_in_blk].doc_id;
        } else {
            self.blk_idx += 1;
            self.decode_current_block()?;
        }
        Ok(())
    }

    fn next_doc(&mut self) -> Result<()> {
        if self.cur_doc == u32::MAX {
            return Ok(());
        }
        self.pos_in_blk += 1;
        if self.pos_in_blk < self.postings.len() {
            self.cur_doc = self.postings[self.pos_in_blk].doc_id;
        } else {
            self.blk_idx += 1;
            self.decode_current_block()?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Search output structs

#[derive(Debug, Clone)]
pub struct CandidateHit {
    pub score: f64,
    pub doc: DocRecord,
    pub matched_term_indices: Vec<usize>,
    pub in_window: bool,
}

#[derive(Debug, Clone)]
pub struct SegSearchOutput {
    pub hits: Vec<CandidateHit>,
    pub global_df: Vec<u64>,
    pub stats: CorpusStats,
    pub total_cand_postings: u64,
    pub pruned: bool,
}

#[derive(Debug, Clone)]
enum CandLoc {
    Seg(usize, u32),
    Wal(u32),
}

#[derive(Debug, Clone)]
struct TopCand {
    score: f64,
    global_doc_id: u32,
    loc: CandLoc,
    matched_terms: Vec<usize>,
    in_window: bool,
}

// ---------------------------------------------------------------------------
// SegIdxEngine

pub struct SegIdxEngine {
    index_dir: PathBuf,
    manifest: Manifest,
    segments: Vec<SegmentReader>,
    wal_docs: HashMap<u32, DocRecord>,
    wal_postings: HashMap<String, Vec<(u32, u16, u16, u16)>>,
    /// Canonical `(session_id, block_id) -> doc_id` for live WAL entries (idempotent replay dedup!).
    wal_canonical: HashMap<(String, String), u32>,
    /// WAL-committed session fingerprints replayed from `WAL_OP_SESSION_COMMIT`.
    wal_session_commits: HashMap<String, SessionJournalEntry>,
    tombstones: HashSet<u32>,
    stats: CorpusStats,
    next_doc_id: u32,
    wal_add_count: usize,
    wal_bytes: u64,
}

impl SegIdxEngine {
    fn wal_path(dir: &Path, epoch: u64) -> PathBuf {
        dir.join(format!("wal_{epoch:06}.wal"))
    }
    fn seg_path(dir: &Path, seg_id: u64) -> PathBuf {
        dir.join(format!("seg_{seg_id:06}.bin"))
    }
    fn jrn_path(dir: &Path, jrn_epoch: u64) -> PathBuf {
        dir.join(format!("journal_{jrn_epoch:06}.jrn"))
    }

    pub fn open(index_dir: &Path) -> Result<Self> {
        let (manifest, _slot_corrupt) = Manifest::load_dual_slot(index_dir)?;
        let mut segments = Vec::with_capacity(manifest.segments.len());
        for sm in &manifest.segments {
            segments.push(SegmentReader::open(&Self::seg_path(index_dir, sm.seg_id))?);
        }

        let wp = Self::wal_path(index_dir, manifest.wal_epoch);
        let (frames, valid_off, _wal_corrupt) = read_wal_frames(&wp, manifest.wal_epoch)?;
        let mut wal_docs: HashMap<u32, DocRecord> = HashMap::new();
        let mut wal_postings: HashMap<String, Vec<(u32, u16, u16, u16)>> = HashMap::new();
        let mut wal_canonical: HashMap<(String, String), u32> = HashMap::new();
        let mut wal_session_commits: HashMap<String, SessionJournalEntry> = HashMap::new();
        let mut tombstones: HashSet<u32> = manifest.tombstones.iter().copied().collect();

        let mut stats = CorpusStats {
            live_docs: manifest.live_docs,
            sum_dl_prose: manifest.sum_dl_prose,
            sum_dl_code: manifest.sum_dl_code,
            sum_dl_quoted: manifest.sum_dl_quoted,
        };
        let mut next_doc_id = manifest.next_doc_id;
        let mut wal_add_count = 0usize;

        for (op, payload) in frames {
            match op {
                WAL_OP_ADD_DOC => {
                    if let Some(item) = decode_wal_add_doc(&payload) {
                        let did = item.rec.doc_id;
                        // Idempotent replay guard: skip exact duplicate doc_id!
                        if wal_docs.contains_key(&did) {
                            continue;
                        }
                        // Canonical `(session_id, block_id)` dedup: supersede any prior live WAL doc with same key!
                        let ckey = (item.rec.session_id.clone(), item.rec.block_id.clone());
                        if let Some(&prev_did) = wal_canonical.get(&ckey) {
                            if prev_did != did && tombstones.insert(prev_did) {
                                if let Some(prev_rec) = wal_docs.get(&prev_did) {
                                    stats.live_docs = stats.live_docs.saturating_sub(1);
                                    stats.sum_dl_prose =
                                        stats.sum_dl_prose.saturating_sub(prev_rec.dl_prose as u64);
                                    stats.sum_dl_code =
                                        stats.sum_dl_code.saturating_sub(prev_rec.dl_code as u64);
                                    stats.sum_dl_quoted =
                                        stats.sum_dl_quoted.saturating_sub(prev_rec.dl_quoted as u64);
                                }
                            }
                        }
                        next_doc_id = next_doc_id.max(did + 1);
                        if !tombstones.contains(&did) {
                            stats.live_docs += 1;
                            stats.sum_dl_prose += item.rec.dl_prose as u64;
                            stats.sum_dl_code += item.rec.dl_code as u64;
                            stats.sum_dl_quoted += item.rec.dl_quoted as u64;
                            wal_canonical.insert(ckey, did);
                        }
                        for (t, tp, tc, tq) in item.terms {
                            wal_postings.entry(t).or_default().push((did, tp, tc, tq));
                        }
                        wal_docs.insert(did, item.rec);
                        wal_add_count += 1;
                    }
                }
                WAL_OP_TOMBSTONE_DOC => {
                    if let Some((did, dl_p, dl_c, dl_q)) = decode_wal_tombstone(&payload) {
                        if tombstones.insert(did) {
                            stats.live_docs = stats.live_docs.saturating_sub(1);
                            stats.sum_dl_prose = stats.sum_dl_prose.saturating_sub(dl_p as u64);
                            stats.sum_dl_code = stats.sum_dl_code.saturating_sub(dl_c as u64);
                            stats.sum_dl_quoted = stats.sum_dl_quoted.saturating_sub(dl_q as u64);
                            if let Some(rec) = wal_docs.get(&did) {
                                let ckey = (rec.session_id.clone(), rec.block_id.clone());
                                if wal_canonical.get(&ckey) == Some(&did) {
                                    wal_canonical.remove(&ckey);
                                }
                            }
                        }
                    }
                }
                WAL_OP_SESSION_COMMIT => {
                    if let Some(entry) = decode_jrn_upsert(&payload) {
                        wal_session_commits.insert(entry.session_id.clone(), entry);
                    }
                }
                _ => {}
            }
        }

        Ok(Self {
            index_dir: index_dir.to_path_buf(),
            manifest,
            segments,
            wal_docs,
            wal_postings,
            wal_canonical,
            wal_session_commits,
            tombstones,
            stats,
            next_doc_id,
            wal_add_count,
            wal_bytes: valid_off,
        })
    }

    pub fn live_docs(&self) -> u64 {
        self.stats.live_docs
    }

    pub fn stats(&self) -> CorpusStats {
        self.stats
    }

    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    /// Load the active session metadata map (merging `journal_<jrn_epoch>.jrn` + `WAL_OP_SESSION_COMMIT`).
    pub(crate) fn load_sessions_map(&self) -> Result<HashMap<String, SessionJournalEntry>> {
        let jp = Self::jrn_path(&self.index_dir, self.manifest.jrn_epoch);
        let (mut map, _, _) = load_meta_journal(&jp)?;
        for (sid, entry) in &self.wal_session_commits {
            map.insert(sid.clone(), entry.clone());
        }
        Ok(map)
    }

    /// O(1)-read host_key lookup for `BUG-6` (`find_or_create_session`), avoiding O(N) full-corpus file reads.
    pub(crate) fn lookup_host_key_and_known_paths(
        index_dir: &Path,
        host_key: &str,
    ) -> Option<(Option<String>, HashSet<String>)> {
        let eng = Self::open(index_dir).ok()?;
        let map = eng.load_sessions_map().ok()?;
        let mut found_rel = None;
        let mut known_paths = HashSet::with_capacity(map.len());
        for entry in map.values() {
            known_paths.insert(entry.rel_path.clone());
            if !host_key.is_empty() && entry.host_key.eq_ignore_ascii_case(host_key) {
                found_rel = Some(entry.rel_path.clone());
            }
        }
        Some((found_rel, known_paths))
    }

    /// Verify dual-slot manifest + every segment CRC32C + journal/WAL frame framing (`reindex --check`).
    pub fn verify_integrity(index_dir: &Path) -> Result<()> {
        let (m, slot_corrupt) = Manifest::load_dual_slot(index_dir)?;
        if slot_corrupt {
            return Err(anyhow!("one manifest slot is corrupted"));
        }
        for sm in &m.segments {
            SegmentReader::verify_crc32c(&Self::seg_path(index_dir, sm.seg_id))?;
        }
        let (_, _, wal_corrupt) = read_wal_frames(&Self::wal_path(index_dir, m.wal_epoch), m.wal_epoch)?;
        if wal_corrupt {
            return Err(anyhow!("wal frame corruption detected"));
        }
        let (_, _, jrn_corrupt) = read_jrn_frames(&Self::jrn_path(index_dir, m.jrn_epoch))?;
        if jrn_corrupt {
            return Err(anyhow!("journal frame corruption detected"));
        }
        Ok(())
    }

    /// True Streaming Chunked Rebuild (`1,000` sessions/chunk + Streaming K-Way Segment Merger -> `<256 MiB` Peak WS).
    /// Uses monotonic generation/seg_id/jrn_epoch with ZERO delete-before-rename!
    pub fn rebuild_store(store: &ProjectStore) -> Result<(Self, usize, u64)> {
        let index_dir = store.segidx_dir();
        fs::create_dir_all(&index_dir)?;

        // Read prior manifest (if any) so new generation/seg_id/wal_epoch/jrn_epoch are strictly higher!
        let prev = Manifest::load_dual_slot(&index_dir).ok().map(|(m, _)| m);
        let base_gen = prev.as_ref().map_or(0, |m| m.generation);
        let new_wal_epoch = prev.as_ref().map_or(1, |m| m.wal_epoch + 1);
        let new_jrn_epoch = prev.as_ref().map_or(1, |m| m.jrn_epoch + 1);
        let mut next_seg_id = prev.as_ref().map_or(1, |m| m.next_seg_id.max(1));

        let files = crate::reindex::session_files(store, true)?;
        let mut sorted_files: Vec<(String, PathBuf)> = files
            .into_iter()
            .filter_map(|p| {
                let rel = p.strip_prefix(&store.root).ok()?.to_string_lossy().replace('\\', "/");
                Some((rel, p))
            })
            .collect();
        sorted_files.sort_by(|a, b| a.0.cmp(&b.0));

        let mut sess_meta: HashMap<String, SessionJournalEntry> =
            HashMap::with_capacity(sorted_files.len());
        let mut seen_session_ids: HashSet<String> = HashSet::with_capacity(sorted_files.len());

        let mut next_doc_id = 1u32;
        let mut live_docs = 0u64;
        let mut sum_dl_prose = 0u64;
        let mut sum_dl_code = 0u64;
        let mut sum_dl_quoted = 0u64;

        let mut chunk_paths: Vec<PathBuf> = Vec::new();
        let mut chunk_docs: Vec<IndexedDocData> = Vec::new();
        let mut indexed_sessions = 0usize;

        for (fi, (_rel, abs)) in sorted_files.iter().enumerate() {
            if let Ok(parsed) = parse_session_for_index(&store.root, abs) {
                if seen_session_ids.insert(parsed.session_id.clone()) {
                    let mut dids = Vec::with_capacity(parsed.blocks.len());
                    for (blk, raw_start, raw_len, line_no) in &parsed.blocks {
                        let did = next_doc_id;
                        next_doc_id += 1;
                        let item = block_to_indexed(
                            did,
                            &parsed.session_id,
                            &parsed.rel_path,
                            blk,
                            *raw_start,
                            *raw_len,
                            *line_no,
                        );
                        live_docs += 1;
                        sum_dl_prose += item.rec.dl_prose as u64;
                        sum_dl_code += item.rec.dl_code as u64;
                        sum_dl_quoted += item.rec.dl_quoted as u64;
                        dids.push(did);
                        chunk_docs.push(item);
                    }
                    sess_meta.insert(
                        parsed.session_id.clone(),
                        SessionJournalEntry {
                            session_id: parsed.session_id,
                            host_key: parsed.host_key,
                            rel_path: parsed.rel_path,
                            title: parsed.title,
                            date: parsed.date,
                            host: parsed.host,
                            event_at: parsed.event_at,
                            file_size: parsed.file_size,
                            file_mtime_ns: parsed.file_mtime_ns,
                            file_crc32c: parsed.file_crc32c,
                            doc_ids: dids,
                        },
                    );
                    indexed_sessions += 1;
                }
            }

            if (fi + 1) % REBUILD_CHUNK_SESSIONS == 0 || fi + 1 == sorted_files.len() {
                if !chunk_docs.is_empty() {
                    let cid = next_seg_id;
                    next_seg_id += 1;
                    let cp = Self::seg_path(&index_dir, cid);
                    write_segment_file(&cp, cid, &chunk_docs)?;
                    chunk_paths.push(cp);
                    chunk_docs.clear();
                    chunk_docs.shrink_to_fit();
                }
            }
        }

        let seg_metas = if chunk_paths.is_empty() {
            Vec::new()
        } else if chunk_paths.len() == 1 {
            let sr = SegmentReader::open(&chunk_paths[0])?;
            vec![sr.meta]
        } else {
            let merged_seg_id = next_seg_id;
            next_seg_id += 1;
            let merged_path = Self::seg_path(&index_dir, merged_seg_id);
            let empty_tombs = HashSet::new();
            let meta = merge_segments_streaming(&chunk_paths, &merged_path, merged_seg_id, &empty_tombs)?;
            for cp in &chunk_paths {
                let _ = fs::remove_file(cp);
            }
            vec![meta]
        };

        let new_jrn_path = Self::jrn_path(&index_dir, new_jrn_epoch);
        write_meta_journal_epoch(&new_jrn_path, &sess_meta)?;

        let manifest = Manifest {
            generation: base_gen + 1,
            wal_epoch: new_wal_epoch,
            jrn_epoch: new_jrn_epoch,
            next_doc_id,
            next_seg_id,
            live_docs,
            sum_dl_prose,
            sum_dl_code,
            sum_dl_quoted,
            segments: seg_metas,
            tombstones: Vec::new(),
        };
        manifest.save_dual_slot(&index_dir)?;

        // Clean up superseded segments, WALs, and journal epochs ONLY AFTER manifest commit!
        if let Some(old_m) = prev {
            let _ = fs::remove_file(Self::wal_path(&index_dir, old_m.wal_epoch));
            let _ = fs::remove_file(Self::jrn_path(&index_dir, old_m.jrn_epoch));
            for sm in &old_m.segments {
                let _ = fs::remove_file(Self::seg_path(&index_dir, sm.seg_id));
            }
        }

        let eng = Self::open(&index_dir)?;
        Ok((eng, indexed_sessions, live_docs))
    }

    /// True Size-Tiered LSM Compaction (`floor(log4(max(1, docs/32)))`, merges ONLY >=4 same-tier segments).
    pub fn maybe_compact(&mut self, force_flush: bool) -> Result<bool> {
        let need_flush = force_flush
            || self.wal_add_count >= WAL_COMPACT_DOCS
            || self.wal_bytes >= WAL_COMPACT_BYTES;
        if !need_flush {
            return Ok(false);
        }

        let old_wal_epoch = self.manifest.wal_epoch;
        let old_jrn_epoch = self.manifest.jrn_epoch;
        let mut obsolete_seg_files: Vec<PathBuf> = Vec::new();
        let mut seg_metas: Vec<SegMeta> = self.manifest.segments.clone();
        let mut active_tombs: HashSet<u32> = self.tombstones.clone();

        // Flush live WAL docs into ONE tiny Tier-0 immutable segment
        let mut wal_map: HashMap<u32, IndexedDocData> = HashMap::new();
        for (&did, rec) in &self.wal_docs {
            if !active_tombs.contains(&did) {
                wal_map.insert(
                    did,
                    IndexedDocData {
                        rec: rec.clone(),
                        terms: Vec::new(),
                    },
                );
            } else {
                active_tombs.remove(&did);
            }
        }
        for (term, plist) in &self.wal_postings {
            for &(did, tp, tc, tq) in plist {
                if let Some(d) = wal_map.get_mut(&did) {
                    d.terms.push((term.clone(), tp, tc, tq));
                }
            }
        }
        let mut batch: Vec<IndexedDocData> = wal_map.into_values().collect();
        batch.sort_by_key(|d| d.rec.doc_id);
        if !batch.is_empty() {
            let new_seg_id = self.manifest.next_seg_id;
            self.manifest.next_seg_id += 1;
            let sp = Self::seg_path(&self.index_dir, new_seg_id);
            let meta = write_segment_file(&sp, new_seg_id, &batch)?;
            seg_metas.push(meta);
        }

        // Release Windows file handles before removing obsolete segments after manifest commit
        self.segments.clear();

        // Size-Tiered LSM Compaction loop: merge ONLY >= TIER_FANOUT segments in the SAME tier!
        loop {
            let mut by_tier: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
            for (idx, sm) in seg_metas.iter().enumerate() {
                by_tier.entry(tier_of(sm.doc_count)).or_default().push(idx);
            }
            let merge_group = by_tier
                .into_iter()
                .find(|(_, indices)| indices.len() >= TIER_FANOUT)
                .map(|(_, mut indices)| {
                    indices.sort_by_key(|&i| seg_metas[i].min_doc_id);
                    indices.truncate(TIER_FANOUT);
                    indices
                });
            let Some(indices) = merge_group else {
                break;
            };

            let mut input_paths = Vec::with_capacity(indices.len());
            let mut merged_id_ranges = Vec::with_capacity(indices.len());
            for &idx in &indices {
                let sm = seg_metas[idx];
                input_paths.push(Self::seg_path(&self.index_dir, sm.seg_id));
                merged_id_ranges.push((sm.min_doc_id, sm.max_doc_id));
            }
            let merged_seg_id = self.manifest.next_seg_id;
            self.manifest.next_seg_id += 1;
            let merged_path = Self::seg_path(&self.index_dir, merged_seg_id);
            let merged_meta = merge_segments_streaming(
                &input_paths,
                &merged_path,
                merged_seg_id,
                &active_tombs,
            )?;

            active_tombs
                .retain(|&tid| !merged_id_ranges.iter().any(|&(lo, hi)| tid >= lo && tid <= hi));

            for &idx in indices.iter().rev() {
                let removed = seg_metas.remove(idx);
                obsolete_seg_files.push(Self::seg_path(&self.index_dir, removed.seg_id));
            }
            if merged_meta.doc_count > 0 {
                seg_metas.push(merged_meta);
            } else {
                let _ = fs::remove_file(&merged_path);
            }
        }

        // Flush any WAL-committed session entries into the active journal before retiring old WAL epoch!
        let mut new_jrn_epoch = old_jrn_epoch;
        if !self.wal_session_commits.is_empty() {
            let jp = Self::jrn_path(&self.index_dir, old_jrn_epoch);
            let (mut map, _, _) = load_meta_journal(&jp)?;
            for (sid, entry) in &self.wal_session_commits {
                map.insert(sid.clone(), entry.clone());
            }
            new_jrn_epoch = old_jrn_epoch + 1;
            write_meta_journal_epoch(&Self::jrn_path(&self.index_dir, new_jrn_epoch), &map)?;
        }

        // Publish dual-slot atomic manifest (`wal_epoch += 1`, `sync_all()`) BEFORE deleting obsolete files!
        let mut tomb_vec: Vec<u32> = active_tombs.iter().copied().collect();
        tomb_vec.sort_unstable();
        self.manifest.generation += 1;
        self.manifest.wal_epoch = old_wal_epoch + 1;
        self.manifest.jrn_epoch = new_jrn_epoch;
        self.manifest.next_doc_id = self.next_doc_id;
        self.manifest.live_docs = self.stats.live_docs;
        self.manifest.sum_dl_prose = self.stats.sum_dl_prose;
        self.manifest.sum_dl_code = self.stats.sum_dl_code;
        self.manifest.sum_dl_quoted = self.stats.sum_dl_quoted;
        self.manifest.segments = seg_metas;
        self.manifest.tombstones = tomb_vec;
        self.manifest.save_dual_slot(&self.index_dir)?;

        // Delete obsolete WAL / journal / merged segments strictly AFTER manifest commit!
        let _ = fs::remove_file(Self::wal_path(&self.index_dir, old_wal_epoch));
        if new_jrn_epoch != old_jrn_epoch {
            let _ = fs::remove_file(Self::jrn_path(&self.index_dir, old_jrn_epoch));
        }
        for p in obsolete_seg_files {
            let _ = fs::remove_file(p);
        }

        for sm in &self.manifest.segments {
            self.segments
                .push(SegmentReader::open(&Self::seg_path(&self.index_dir, sm.seg_id))?);
        }
        self.wal_docs.clear();
        self.wal_postings.clear();
        self.wal_canonical.clear();
        self.wal_session_commits.clear();
        self.tombstones = active_tombs;
        self.wal_add_count = 0;
        self.wal_bytes = 0;
        Ok(true)
    }

    fn append_doc_to_wal(&mut self, item: &IndexedDocData) -> Result<()> {
        let ckey = (item.rec.session_id.clone(), item.rec.block_id.clone());
        if let Some(&prev_did) = self.wal_canonical.get(&ckey) {
            if let Some(prev_rec) = self.wal_docs.get(&prev_did).cloned() {
                self.append_tombstone_to_wal(
                    prev_did,
                    prev_rec.dl_prose,
                    prev_rec.dl_code,
                    prev_rec.dl_quoted,
                )?;
            }
        }
        let payload = encode_wal_add_doc(item);
        let wp = Self::wal_path(&self.index_dir, self.manifest.wal_epoch);
        write_wal_frame(&wp, self.manifest.wal_epoch, WAL_OP_ADD_DOC, &payload)?;
        self.wal_bytes += 21 + payload.len() as u64;
        self.wal_add_count += 1;
        self.stats.live_docs += 1;
        self.stats.sum_dl_prose += item.rec.dl_prose as u64;
        self.stats.sum_dl_code += item.rec.dl_code as u64;
        self.stats.sum_dl_quoted += item.rec.dl_quoted as u64;
        for (t, tp, tc, tq) in &item.terms {
            self.wal_postings
                .entry(t.clone())
                .or_default()
                .push((item.rec.doc_id, *tp, *tc, *tq));
        }
        self.wal_canonical.insert(ckey, item.rec.doc_id);
        self.wal_docs.insert(item.rec.doc_id, item.rec.clone());
        Ok(())
    }

    fn append_tombstone_to_wal(&mut self, doc_id: u32, dl_p: u32, dl_c: u32, dl_q: u32) -> Result<()> {
        if !self.tombstones.insert(doc_id) {
            return Ok(());
        }
        let payload = encode_wal_tombstone(doc_id, dl_p, dl_c, dl_q);
        let wp = Self::wal_path(&self.index_dir, self.manifest.wal_epoch);
        write_wal_frame(&wp, self.manifest.wal_epoch, WAL_OP_TOMBSTONE_DOC, &payload)?;
        self.wal_bytes += 21 + payload.len() as u64;
        self.stats.live_docs = self.stats.live_docs.saturating_sub(1);
        self.stats.sum_dl_prose = self.stats.sum_dl_prose.saturating_sub(dl_p as u64);
        self.stats.sum_dl_code = self.stats.sum_dl_code.saturating_sub(dl_c as u64);
        self.stats.sum_dl_quoted = self.stats.sum_dl_quoted.saturating_sub(dl_q as u64);
        if let Some(rec) = self.wal_docs.get(&doc_id) {
            let ckey = (rec.session_id.clone(), rec.block_id.clone());
            if self.wal_canonical.get(&ckey) == Some(&doc_id) {
                self.wal_canonical.remove(&ckey);
            }
        }
        Ok(())
    }

    fn tombstone_doc_id(&mut self, did: u32) -> Result<()> {
        if self.tombstones.contains(&did) {
            return Ok(());
        }
        if let Some(rec) = self.wal_docs.get(&did).cloned() {
            return self.append_tombstone_to_wal(did, rec.dl_prose, rec.dl_code, rec.dl_quoted);
        }
        for seg in &mut self.segments {
            if let Some((_, dn)) = seg.find_global_doc(did)? {
                return self.append_tombstone_to_wal(did, dn.dl_prose, dn.dl_code, dn.dl_quoted);
            }
        }
        Ok(())
    }

    /// Incrementally index a newly created or replaced session file (`WAL_OP_ADD_DOC` + `WAL_OP_SESSION_COMMIT` + journal).
    fn index_parsed_session(&mut self, parsed: &ParsedForIndex) -> Result<bool> {
        let mut dids = Vec::with_capacity(parsed.blocks.len());
        for (blk, raw_start, raw_len, line_no) in &parsed.blocks {
            let did = self.next_doc_id;
            self.next_doc_id += 1;
            let item = block_to_indexed(
                did,
                &parsed.session_id,
                &parsed.rel_path,
                blk,
                *raw_start,
                *raw_len,
                *line_no,
            );
            self.append_doc_to_wal(&item)?;
            dids.push(did);
        }
        let entry = SessionJournalEntry {
            session_id: parsed.session_id.clone(),
            host_key: parsed.host_key.clone(),
            rel_path: parsed.rel_path.clone(),
            title: parsed.title.clone(),
            date: parsed.date.clone(),
            host: parsed.host.clone(),
            event_at: parsed.event_at.clone(),
            file_size: parsed.file_size,
            file_mtime_ns: parsed.file_mtime_ns,
            file_crc32c: parsed.file_crc32c,
            doc_ids: dids,
        };
        let payload = encode_jrn_upsert(&entry);
        // Atomic commit inside WAL FIRST (closes equal-doc-count crash gap before journal upsert!)
        write_wal_frame(
            &Self::wal_path(&self.index_dir, self.manifest.wal_epoch),
            self.manifest.wal_epoch,
            WAL_OP_SESSION_COMMIT,
            &payload,
        )?;
        self.wal_bytes += 21 + payload.len() as u64;
        self.wal_session_commits
            .insert(entry.session_id.clone(), entry);
        // Also append to active journal so journal stays hot without replaying WAL
        write_jrn_frame(
            &Self::jrn_path(&self.index_dir, self.manifest.jrn_epoch),
            JRN_OP_UPSERT_SESSION,
            &payload,
        )?;
        self.maybe_compact(false)
    }

    /// Best-effort incremental hook called by `storage.rs` when a new session is created.
    pub(crate) fn on_session_written(store: &ProjectStore, abs_path: &Path) -> Result<()> {
        let index_dir = store.segidx_dir();
        if !index_dir.join("manifest_a.bin").exists() && !index_dir.join("manifest_b.bin").exists() {
            // Initialize empty index on first write if project is fresh/small, or rebuild if existing sessions exist
            let (_, _, _) = Self::rebuild_store(store)?;
            return Ok(());
        }
        let mut eng = Self::open(&index_dir)?;
        let parsed = parse_session_for_index(&store.root, abs_path)?;
        let sess_map = eng.load_sessions_map()?;
        let is_new = !sess_map.contains_key(&parsed.session_id);
        if let Some(old) = sess_map.get(&parsed.session_id) {
            for &did in &old.doc_ids {
                eng.tombstone_doc_id(did)?;
            }
        }
        eng.index_parsed_session(&parsed)?;
        refresh_rules_snapshot_dir_mtimes(store, if is_new { 1 } else { 0 });
        Ok(())
    }

    /// Best-effort O(1) incremental hook called by `storage.rs` when ONE message block is appended.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_block_appended(
        store: &ProjectStore,
        session_id: &str,
        rel_path: &str,
        block: &MessageBlock,
        raw_byte_start: u64,
        raw_byte_len: u32,
        line_number: u32,
        new_title: Option<&str>,
        abs_path: &Path,
    ) -> Result<()> {
        let index_dir = store.segidx_dir();
        if !index_dir.join("manifest_a.bin").exists() && !index_dir.join("manifest_b.bin").exists() {
            let (_, _, _) = Self::rebuild_store(store)?;
            return Ok(());
        }
        let mut eng = Self::open(&index_dir)?;
        let (fsz, fmt) = file_stat(abs_path)?;
        let fcrc = fs::read(abs_path).map(|b| crc32c(&b)).unwrap_or(0);
        let jrn_path = Self::jrn_path(&index_dir, eng.manifest.jrn_epoch);

        if let Some(title) = new_title {
            let tp = encode_jrn_update_title(session_id, title, fsz, fmt, fcrc);
            write_jrn_frame(&jrn_path, JRN_OP_UPDATE_TITLE, &tp)?;
        }
        if block.role != NOTICE {
            let did = eng.next_doc_id;
            eng.next_doc_id += 1;
            let item = block_to_indexed(
                did,
                session_id,
                rel_path,
                block,
                raw_byte_start,
                raw_byte_len,
                line_number,
            );
            eng.append_doc_to_wal(&item)?;
            let jp = encode_jrn_append_doc(session_id, rel_path, fsz, fmt, fcrc, did);
            write_jrn_frame(&jrn_path, JRN_OP_APPEND_DOC, &jp)?;
            eng.maybe_compact(false)?;
        }
        Ok(())
    }

    /// Incremental O(delta) Reconcile with idempotent `(session_id, block_id)` dedup and strict CRC checks.
    /// Rebuilds from Markdown ONLY if manifest/segment is corrupted; handles edits/deletes via tombstones + WAL.
    pub fn reconcile_store(store: &ProjectStore) -> Result<(usize, usize, usize, bool)> {
        let index_dir = store.segidx_dir();
        let integrity = (|| -> Result<(Manifest, bool)> {
            let (m, slot_corrupt) = Manifest::load_dual_slot(&index_dir)?;
            for sm in &m.segments {
                SegmentReader::verify_crc32c(&Self::seg_path(&index_dir, sm.seg_id))?;
            }
            Ok((m, slot_corrupt))
        })();

        let Ok((m, slot_corrupt)) = integrity else {
            let (_, sessions, _) = Self::rebuild_store(store)?;
            return Ok((sessions, 0, 0, true));
        };

        let wp = Self::wal_path(&index_dir, m.wal_epoch);
        let jp = Self::jrn_path(&index_dir, m.jrn_epoch);
        let (_, wal_valid_off, wal_corrupt) = read_wal_frames(&wp, m.wal_epoch)?;
        if wal_corrupt && wp.exists() {
            let f = OpenOptions::new().write(true).open(&wp)?;
            f.set_len(wal_valid_off)?;
            f.sync_all()?;
        }
        let (_, jrn_valid_off, jrn_corrupt) = read_jrn_frames(&jp)?;
        if jrn_corrupt && jp.exists() {
            let f = OpenOptions::new().write(true).open(&jp)?;
            f.set_len(jrn_valid_off)?;
            f.sync_all()?;
        }

        let mut eng = Self::open(&index_dir)?;
        let mut sess_meta = eng.load_sessions_map()?;

        // Check for uncommitted WAL docs (equal-doc-count mid-crash detection: Codex #56/#57 Catch #2!)
        let known_doc_ids: HashSet<u32> = sess_meta
            .values()
            .flat_map(|e| e.doc_ids.iter().copied())
            .collect();
        let orphan_wal_dids: Vec<u32> = eng
            .wal_docs
            .keys()
            .copied()
            .filter(|did| !eng.tombstones.contains(did) && !known_doc_ids.contains(did))
            .collect();
        for did in orphan_wal_dids {
            eng.tombstone_doc_id(did)?;
        }

        let jrn_live_sum: u64 = sess_meta
            .values()
            .map(|e| {
                e.doc_ids
                    .iter()
                    .filter(|d| !eng.tombstones.contains(d))
                    .count() as u64
            })
            .sum();
        if jrn_live_sum != eng.stats.live_docs {
            drop(eng);
            let (_, sessions, _) = Self::rebuild_store(store)?;
            return Ok((sessions, 0, 0, true));
        }

        // Diff on-disk sessions against `sess_meta`
        let disk_files = crate::reindex::session_files(store, true)?;
        let mut disk_by_rel: HashMap<String, PathBuf> = HashMap::with_capacity(disk_files.len());
        for p in disk_files {
            if let Ok(rel) = p.strip_prefix(&store.root) {
                disk_by_rel.insert(rel.to_string_lossy().replace('\\', "/"), p);
            }
        }

        let mut to_delete: Vec<String> = Vec::new();
        let mut to_update: Vec<ParsedForIndex> = Vec::new();
        let mut to_add: Vec<ParsedForIndex> = Vec::new();
        let mut seen_rels: HashSet<String> = HashSet::new();

        for (sid, entry) in &sess_meta {
            let Some(abs) = disk_by_rel.get(&entry.rel_path) else {
                to_delete.push(sid.clone());
                continue;
            };
            seen_rels.insert(entry.rel_path.clone());
            let Ok((sz, mt)) = file_stat(abs) else {
                to_delete.push(sid.clone());
                continue;
            };
            if sz != entry.file_size || mt != entry.file_mtime_ns {
                if let Ok(parsed) = parse_session_for_index(&store.root, abs) {
                    if parsed.file_crc32c != entry.file_crc32c || parsed.session_id != *sid {
                        to_update.push(parsed);
                    }
                } else {
                    to_delete.push(sid.clone());
                }
            }
        }

        for (rel, abs) in &disk_by_rel {
            if !seen_rels.contains(rel) {
                if let Ok(parsed) = parse_session_for_index(&store.root, abs) {
                    if sess_meta.contains_key(&parsed.session_id) {
                        to_delete.retain(|id| id != &parsed.session_id);
                        to_update.push(parsed);
                    } else {
                        to_add.push(parsed);
                    }
                }
            }
        }

        if to_delete.is_empty() && to_update.is_empty() && to_add.is_empty() {
            return Ok((0, 0, 0, slot_corrupt || wal_corrupt || jrn_corrupt));
        }

        let mut to_tombstone: Vec<u32> = Vec::new();
        let active_jrn = Self::jrn_path(&index_dir, eng.manifest.jrn_epoch);
        for sid in &to_delete {
            if let Some(entry) = sess_meta.remove(sid) {
                to_tombstone.extend(entry.doc_ids);
            }
            for (&did, rec) in &eng.wal_docs {
                if rec.session_id == *sid && !eng.tombstones.contains(&did) {
                    to_tombstone.push(did);
                }
            }
            write_jrn_frame(&active_jrn, JRN_OP_DELETE_SESSION, &encode_jrn_delete(sid))?;
        }
        for p in &to_update {
            if let Some(entry) = sess_meta.remove(&p.session_id) {
                to_tombstone.extend(entry.doc_ids);
            }
            for (&did, rec) in &eng.wal_docs {
                if rec.session_id == p.session_id && !eng.tombstones.contains(&did) {
                    to_tombstone.push(did);
                }
            }
        }
        to_tombstone.sort_unstable();
        to_tombstone.dedup();
        for did in to_tombstone {
            eng.tombstone_doc_id(did)?;
        }

        for p in to_update.iter().chain(to_add.iter()) {
            eng.index_parsed_session(p)?;
        }
        let delta = to_add.len() as isize - to_delete.len() as isize;
        refresh_rules_snapshot_dir_mtimes(store, delta);

        Ok((
            to_add.len(),
            to_update.len(),
            to_delete.len(),
            slot_corrupt || wal_corrupt || jrn_corrupt,
        ))
    }

    /// Find all live `DocRecord`s whose discrete event-date intervals overlap `[lo, hi]` (for `time_only` / `by_time`).
    pub fn find_docs_in_window(
        &mut self,
        wlo: i32,
        whi: i32,
        role_filter: &str,
        max_docs: usize,
    ) -> Result<Vec<DocRecord>> {
        let mut out = Vec::new();
        let want_role = |r: u8| match role_filter {
            "user" => r == 1,
            "assistant" => r == 0,
            _ => true,
        };

        for seg in &mut self.segments {
            seg.ensure_norms()?;
            seg.ensure_intervals()?;
            let norms = seg.norms_cache.as_ref().unwrap().clone();
            for (ldoc, dn) in norms.iter().enumerate() {
                if self.tombstones.contains(&dn.global_doc_id) || !want_role(dn.role) {
                    continue;
                }
                if seg.doc_overlaps_window(dn.interval_start, dn.interval_count, wlo, whi)? {
                    out.push(seg.read_full_doc(ldoc as u32)?);
                    if out.len() >= max_docs {
                        return Ok(out);
                    }
                }
            }
        }
        for (&did, rec) in &self.wal_docs {
            if self.tombstones.contains(&did) || !want_role(rec.role) {
                continue;
            }
            if intervals_overlap(&rec.intervals, wlo, whi) {
                out.push(rec.clone());
                if out.len() >= max_docs {
                    return Ok(out);
                }
            }
        }
        Ok(out)
    }

    /// Search using provably-sound Block-Max WAND (or exhaustive mode for differential verification).
    /// Returns top `limit` candidate `DocRecord`s along with exact live global DF and corpus stats.
    pub fn search_candidates(
        &mut self,
        terms: &[String],
        role_filter: &str,
        date_window: Option<(i32, i32)>,
        limit: usize,
        mode: ScoringMode,
        exhaustive: bool,
    ) -> Result<SegSearchOutput> {
        if terms.is_empty() || self.stats.live_docs == 0 {
            return Ok(SegSearchOutput {
                hits: Vec::new(),
                global_df: vec![0; terms.len()],
                stats: self.stats,
                total_cand_postings: 0,
                pruned: false,
            });
        }

        let want_role = |r: u8| match role_filter {
            "user" => r == 1,
            "assistant" => r == 0,
            _ => true,
        };

        let mut dead_locals_by_seg: Vec<Vec<u32>> = vec![Vec::new(); self.segments.len()];
        if !self.tombstones.is_empty() {
            let mut sorted_t: Vec<u32> = self.tombstones.iter().copied().collect();
            sorted_t.sort_unstable();
            for (si, seg) in self.segments.iter_mut().enumerate() {
                for &tid in &sorted_t {
                    if tid >= seg.meta.min_doc_id && tid <= seg.meta.max_doc_id {
                        if let Some((ldoc, _)) = seg.find_global_doc(tid)? {
                            dead_locals_by_seg[si].push(ldoc);
                        }
                    }
                }
                dead_locals_by_seg[si].sort_unstable();
            }
        }

        let mut seg_lookups: Vec<Vec<Option<(u32, u64, u32)>>> =
            vec![vec![None; terms.len()]; self.segments.len()];
        let mut preloaded_sections: Vec<Vec<Option<(Vec<BmwBlockHeader>, Vec<u8>)>>> =
            vec![vec![None; terms.len()]; self.segments.len()];
        let mut global_df: Vec<u64> = vec![0; terms.len()];
        let mut total_cand_postings = 0u64;

        for (ti, term) in terms.iter().enumerate() {
            let mut df_acc: u64 = 0;
            if let Some(plist) = self.wal_postings.get(term) {
                for &(did, _, _, _) in plist {
                    if !self.tombstones.contains(&did) {
                        df_acc += 1;
                        total_cand_postings += 1;
                    }
                }
            }
            for (si, seg) in self.segments.iter_mut().enumerate() {
                if let Some(info) = seg.lookup_term(term)? {
                    seg_lookups[si][ti] = Some(info);
                    total_cand_postings += info.0 as u64;
                    if dead_locals_by_seg[si].is_empty() {
                        df_acc += info.0 as u64;
                    } else {
                        let (hdrs, data) = seg.read_posting_section(info.1, info.2)?;
                        let dead = count_dead_postings_in_section(
                            &hdrs,
                            &data,
                            &dead_locals_by_seg[si],
                        )?;
                        df_acc += (info.0 as u64).saturating_sub(dead);
                        preloaded_sections[si][ti] = Some((hdrs, data));
                    }
                }
            }
            global_df[ti] = df_acc;
        }

        let idfs: Vec<f64> = global_df
            .iter()
            .map(|&df| if df > 0 { bm25_idf(self.stats.live_docs, df) } else { 0.0 })
            .collect();

        let keep_k = limit.max(1);
        let mut top_cands: Vec<TopCand> = Vec::with_capacity(keep_k * 2);
        let mut threshold = 0.0f64;
        let time_boost = match mode {
            ScoringMode::FieldedBm25f => TIME_BOOST_BM25F,
            ScoringMode::UnifiedBm25 => 0.0,
        };
        let stats = self.stats;
        let mut pruned = false;

        let push_cand = |cands: &mut Vec<TopCand>, thr: &mut f64, c: TopCand, k: usize| {
            cands.push(c);
            if cands.len() >= k * 4 {
                cands.sort_by(|a, b| {
                    b.score
                        .total_cmp(&a.score)
                        .then_with(|| a.global_doc_id.cmp(&b.global_doc_id))
                });
                if cands.len() > k {
                    let kth = cands[k - 1].score;
                    let mut cut = k;
                    while cut < cands.len() && (kth - cands[cut].score).abs() <= 1e-12 {
                        cut += 1;
                    }
                    cands.truncate(cut);
                    *thr = (kth - 1e-11).max(0.0);
                }
            } else if cands.len() >= k {
                cands.sort_by(|a, b| {
                    b.score
                        .total_cmp(&a.score)
                        .then_with(|| a.global_doc_id.cmp(&b.global_doc_id))
                });
                let kth = cands[k - 1].score;
                *thr = (kth - 1e-11).max(0.0);
            }
        };

        for si in 0..self.segments.len() {
            let mut cursors: Vec<(usize, BmwCursor)> = Vec::new();
            let mut seg_postings = 0u64;
            // Sort term posting reads by on-disk `post_off` so nearby sections coalesce inside 64 KiB pages.
            let mut term_order: Vec<(u64, usize, u32, u32)> = Vec::new();
            for (ti, &idf) in idfs.iter().enumerate() {
                if let Some((df, po, pl)) = seg_lookups[si][ti] {
                    if idf > 0.0 {
                        seg_postings += df as u64;
                        term_order.push((po, ti, df, pl));
                    }
                }
            }
            term_order.sort_unstable_by_key(|&(po, _, _, _)| po);
            for (po, ti, _, pl) in term_order {
                let idf = idfs[ti];
                let (hdrs, data) = match preloaded_sections[si][ti].take() {
                    Some(pair) => pair,
                    None => self.segments[si].read_posting_section(po, pl)?,
                };
                let cur = BmwCursor::new(mode, idf, hdrs, data, &stats)?;
                if cur.cur_doc != u32::MAX {
                    cursors.push((ti, cur));
                }
            }
            if cursors.is_empty() {
                continue;
            }
            if seg_postings > 256 {
                self.segments[si].ensure_norms()?;
                if date_window.is_some() {
                    self.segments[si].ensure_intervals()?;
                }
            }

            if exhaustive {
                let mut acc: HashMap<u32, (f64, Vec<usize>)> = HashMap::new();
                for (ti, mut c) in cursors {
                    while c.cur_doc != u32::MAX {
                        let ldoc = c.cur_doc;
                        let pst = c.current_posting();
                        let norm = self.segments[si].read_single_norm(ldoc)?;
                        if !self.tombstones.contains(&norm.global_doc_id) && want_role(norm.role) {
                            let s = term_score(
                                mode,
                                c.idf,
                                pst.tf_prose,
                                pst.tf_code,
                                pst.tf_quoted,
                                norm.dl_prose,
                                norm.dl_code,
                                norm.dl_quoted,
                                &stats,
                            );
                            let entry = acc.entry(ldoc).or_insert_with(|| (0.0, Vec::new()));
                            entry.0 += s;
                            entry.1.push(ti);
                        }
                        c.next_doc()?;
                    }
                }
                for (ldoc, (lex, mut mterms)) in acc {
                    if lex <= 0.0 {
                        continue;
                    }
                    mterms.sort_unstable();
                    mterms.dedup();
                    let norm = self.segments[si].read_single_norm(ldoc)?;
                    let mut sc = match mode {
                        ScoringMode::FieldedBm25f => lex * role_mult_bm25f(norm.role),
                        ScoringMode::UnifiedBm25 => lex,
                    };
                    let in_win = if let Some((wlo, whi)) = date_window {
                        let ov = self.segments[si].doc_overlaps_window(
                            norm.interval_start,
                            norm.interval_count,
                            wlo,
                            whi,
                        )?;
                        if ov {
                            sc += time_boost;
                        }
                        ov
                    } else {
                        false
                    };
                    push_cand(
                        &mut top_cands,
                        &mut threshold,
                        TopCand {
                            score: sc,
                            global_doc_id: norm.global_doc_id,
                            loc: CandLoc::Seg(si, ldoc),
                            matched_terms: mterms,
                            in_window: in_win,
                        },
                        keep_k,
                    );
                }
            } else {
                // Provably-sound Block-Max WAND loop
                loop {
                    cursors.retain(|(_, c)| c.cur_doc != u32::MAX);
                    if cursors.is_empty() {
                        break;
                    }
                    cursors.sort_by_key(|(_, c)| c.cur_doc);

                    let max_time = if date_window.is_some() { time_boost } else { 0.0 };
                    let mut acc_ub = max_time;
                    let mut pivot_idx = None;
                    for (idx, (_, c)) in cursors.iter().enumerate() {
                        acc_ub += c.max_ub;
                        if acc_ub > threshold {
                            pivot_idx = Some(idx);
                            break;
                        }
                    }
                    let Some(p_idx) = pivot_idx else {
                        pruned = true;
                        break;
                    };
                    let pivot_doc = cursors[p_idx].1.cur_doc;

                    let mut blk_ub_sum = 0.0f64;
                    let mut any_blk_overlaps_time = false;
                    let mut min_block_end = u32::MAX;
                    let mut next_later_doc = u32::MAX;
                    for (_, c) in cursors.iter() {
                        if c.cur_doc > pivot_doc {
                            next_later_doc = c.cur_doc;
                            break;
                        }
                        if let Some(bi) = c.shallow_block_for(pivot_doc) {
                            blk_ub_sum += c.block_ubs[bi];
                            let h = c.hdrs[bi];
                            min_block_end = min_block_end.min(h.last_local_doc);
                            if let Some((wlo, whi)) = date_window {
                                if h.blk_min_day <= whi && h.blk_max_day >= wlo {
                                    any_blk_overlaps_time = true;
                                }
                            }
                        }
                    }
                    let total_blk_ub =
                        blk_ub_sum + if any_blk_overlaps_time { time_boost } else { 0.0 };

                    if total_blk_ub <= threshold {
                        pruned = true;
                        let next_target = min_block_end.saturating_add(1).min(next_later_doc);
                        let target = next_target.max(pivot_doc.saturating_add(1));
                        cursors[0].1.advance_to(target)?;
                        continue;
                    }

                    if cursors[0].1.cur_doc == pivot_doc {
                        let norm = self.segments[si].read_single_norm(pivot_doc)?;
                        if !self.tombstones.contains(&norm.global_doc_id) && want_role(norm.role) {
                            let mut lex = 0.0f64;
                            let mut mterms = Vec::new();
                            for (ti, c) in cursors.iter() {
                                if c.cur_doc == pivot_doc {
                                    let pst = c.current_posting();
                                    lex += term_score(
                                        mode,
                                        c.idf,
                                        pst.tf_prose,
                                        pst.tf_code,
                                        pst.tf_quoted,
                                        norm.dl_prose,
                                        norm.dl_code,
                                        norm.dl_quoted,
                                        &stats,
                                    );
                                    mterms.push(*ti);
                                } else {
                                    break;
                                }
                            }
                            if lex > 0.0 {
                                mterms.sort_unstable();
                                let mut sc = match mode {
                                    ScoringMode::FieldedBm25f => lex * role_mult_bm25f(norm.role),
                                    ScoringMode::UnifiedBm25 => lex,
                                };
                                let in_win = if let Some((wlo, whi)) = date_window {
                                    let ov = self.segments[si].doc_overlaps_window(
                                        norm.interval_start,
                                        norm.interval_count,
                                        wlo,
                                        whi,
                                    )?;
                                    if ov {
                                        sc += time_boost;
                                    }
                                    ov
                                } else {
                                    false
                                };
                                if sc > threshold {
                                    push_cand(
                                        &mut top_cands,
                                        &mut threshold,
                                        TopCand {
                                            score: sc,
                                            global_doc_id: norm.global_doc_id,
                                            loc: CandLoc::Seg(si, pivot_doc),
                                            matched_terms: mterms,
                                            in_window: in_win,
                                        },
                                        keep_k,
                                    );
                                } else {
                                    pruned = true;
                                }
                            }
                        }
                        for (_, c) in cursors.iter_mut() {
                            if c.cur_doc == pivot_doc {
                                c.next_doc()?;
                            } else {
                                break;
                            }
                        }
                    } else {
                        for (_, c) in cursors.iter_mut() {
                            if c.cur_doc < pivot_doc {
                                c.advance_to(pivot_doc)?;
                            } else {
                                break;
                            }
                        }
                    }
                }
            }
        }

        // Score live WAL delta docs
        if !self.wal_docs.is_empty() {
            let mut wal_acc: HashMap<u32, (f64, Vec<usize>)> = HashMap::new();
            for (ti, term) in terms.iter().enumerate() {
                let idf = idfs[ti];
                if idf <= 0.0 {
                    continue;
                }
                if let Some(plist) = self.wal_postings.get(term) {
                    for &(did, tp, tc, tq) in plist {
                        if self.tombstones.contains(&did) {
                            continue;
                        }
                        if let Some(rec) = self.wal_docs.get(&did) {
                            if !want_role(rec.role) {
                                continue;
                            }
                            let s = term_score(
                                mode,
                                idf,
                                tp,
                                tc,
                                tq,
                                rec.dl_prose,
                                rec.dl_code,
                                rec.dl_quoted,
                                &stats,
                            );
                            let entry = wal_acc.entry(did).or_insert_with(|| (0.0, Vec::new()));
                            entry.0 += s;
                            entry.1.push(ti);
                        }
                    }
                }
            }
            for (did, (lex, mut mterms)) in wal_acc {
                if lex > 0.0 {
                    mterms.sort_unstable();
                    mterms.dedup();
                    let rec = &self.wal_docs[&did];
                    let mut sc = match mode {
                        ScoringMode::FieldedBm25f => lex * role_mult_bm25f(rec.role),
                        ScoringMode::UnifiedBm25 => lex,
                    };
                    let in_win = if let Some((wlo, whi)) = date_window {
                        let ov = intervals_overlap(&rec.intervals, wlo, whi);
                        if ov {
                            sc += time_boost;
                        }
                        ov
                    } else {
                        false
                    };
                    push_cand(
                        &mut top_cands,
                        &mut threshold,
                        TopCand {
                            score: sc,
                            global_doc_id: did,
                            loc: CandLoc::Wal(did),
                            matched_terms: mterms,
                            in_window: in_win,
                        },
                        keep_k,
                    );
                }
            }
        }

        top_cands.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.global_doc_id.cmp(&b.global_doc_id))
        });
        let fetch_n = if top_cands.len() > keep_k {
            let kth = top_cands[keep_k - 1].score;
            let mut n = keep_k;
            while n < top_cands.len() && (kth - top_cands[n].score).abs() <= 1e-12 {
                n += 1;
            }
            n
        } else {
            top_cands.len()
        };

        let mut to_fetch: Vec<TopCand> = top_cands.into_iter().take(fetch_n).collect();
        // Sort segment doc fetches sequentially by `(seg_idx, local_doc)` to maximize 64 KiB page hits!
        to_fetch.sort_by_key(|c| match c.loc {
            CandLoc::Seg(si, ldoc) => (0u8, si, ldoc),
            CandLoc::Wal(did) => (1u8, 0, did),
        });
        let mut hits = Vec::with_capacity(to_fetch.len());
        for c in to_fetch {
            let rec = match c.loc {
                CandLoc::Seg(si, ldoc) => self.segments[si].read_full_doc(ldoc)?,
                CandLoc::Wal(did) => self.wal_docs[&did].clone(),
            };
            hits.push(CandidateHit {
                score: c.score,
                doc: rec,
                matched_term_indices: c.matched_terms,
                in_window: c.in_window,
            });
        }
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.doc.session_id.cmp(&b.doc.session_id))
                .then_with(|| a.doc.block_id.cmp(&b.doc.block_id))
        });
        hits.truncate(keep_k);

        Ok(SegSearchOutput {
            hits,
            global_df,
            stats,
            total_cand_postings,
            pruned,
        })
    }

    /// Fast O(segments) dictionary DF probe without decoding any posting list.
    pub fn term_df(&mut self, term: &str) -> Result<u64> {
        let mut df = 0u64;
        if let Some(plist) = self.wal_postings.get(term) {
            for &(did, _, _, _) in plist {
                if !self.tombstones.contains(&did) {
                    df += 1;
                }
            }
        }
        for seg in &mut self.segments {
            if let Some((seg_df, _, _)) = seg.lookup_term(term)? {
                df = df.saturating_add(seg_df as u64);
            }
        }
        Ok(df)
    }

    /// Bounded expansion lookup for RM3 / 1-hop / lexicon terms (`df <= max_df`).
    pub fn search_expansion_terms(
        &mut self,
        terms: &[String],
        role_filter: &str,
        max_df: u64,
        limit: usize,
        scoring_mode: ScoringMode,
    ) -> Result<Vec<CandidateHit>> {
        let mut kept: Vec<String> = Vec::new();
        for t in terms {
            let df = self.term_df(t)?;
            if df >= 1 && df <= max_df && !kept.contains(t) {
                kept.push(t.clone());
            }
        }
        if kept.is_empty() {
            return Ok(Vec::new());
        }
        let out = self.search_candidates(&kept, role_filter, None, limit, scoring_mode, false)?;
        Ok(out.hits)
    }

    /// Total low-level segment file read operations performed by open `SegmentReader`s (diagnostic).
    #[cfg(test)]
    fn total_segment_read_ops(&self) -> u64 {
        self.segments.iter().map(|s| s.read_ops).sum()
    }
}

/// Verified block seek using canonical `(session_id, block_id)` fallback (`BUG-4` immunity!).
/// Returns `(decoded_body, exact_line_number, healed)`.
pub fn seek_verified_block(
    store: &ProjectStore,
    rec: &DocRecord,
) -> Result<(String, usize, bool)> {
    let abs = store.resolve_memory_file(&rec.rel_path)?;
    // Fast path: direct seek + CRC32C check (zero full-file parse when offsets unchanged)
    if rec.raw_byte_len > 0 {
        if let Ok(mut f) = File::open(&abs) {
            if f.seek(SeekFrom::Start(rec.raw_byte_start)).is_ok() {
                let mut buf = vec![0u8; rec.raw_byte_len as usize];
                if f.read_exact(&mut buf).is_ok() {
                    if let Ok(raw_str) = std::str::from_utf8(&buf) {
                        let content = raw_str
                            .strip_suffix("\n\n")
                            .or_else(|| raw_str.strip_suffix("\r\n\r\n"))
                            .unwrap_or(raw_str);
                        let decoded = crate::storage::unescape_body_pub(content);
                        if crc32c(decoded.as_bytes()) == rec.body_crc32c {
                            return Ok((decoded, rec.line_number as usize, false));
                        }
                    }
                }
            }
        }
    }
    // Self-healing canonical `(session_id, block_id)` resolution (handles `[DECISION]` & title shifts!)
    let raw = fs::read_to_string(&abs)?;
    let (parsed, spans) = parse_session_with_spans_light(&raw);
    if parsed.session_id != rec.session_id {
        return Err(anyhow!(
            "canonical session_id mismatch: expected {}, got {}",
            rec.session_id,
            parsed.session_id
        ));
    }
    for (block, span) in parsed.blocks.into_iter().zip(&spans) {
        if block.block_id == rec.block_id {
            return Ok((block.content, span.line, true));
        }
    }
    Err(anyhow!(
        "canonical block missing: {}#{}",
        rec.session_id,
        rec.block_id
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn castagnoli_crc32c_matches_standard_vector() {
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        let partial = crc32c(b"1234");
        assert_eq!(crc32c_append(partial, b"56789"), 0xE306_9283);
    }

    #[test]
    fn tiered_lsm_compaction_and_bmw_differential_parity() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "seg", "Seg");
        let base = parse_flexible_timestamp("2026-06-01T10:00:00Z").unwrap();

        // Write 140 messages across sessions to trigger >=4 Tier-0 flushes + L0->L1 merge!
        for i in 0..140u32 {
            let at = base + chrono::Duration::hours(i as i64);
            let sid = format!("s{i}");
            let msg = if i % 7 == 0 {
                format!("部署网关 port_9443 超时排查第 {i} 次，昨天调整了重试策略。\n```\nERR_DEADLOCK_{i}\n```")
            } else {
                format!("普通会议纪要第 {i} 轮：讨论架构与模块划分。")
            };
            store.append_message("codex", &sid, "user", &msg, at).unwrap();
        }

        let (eng_init, n_sess, live) = SegIdxEngine::rebuild_store(&store).unwrap();
        assert_eq!((n_sess, live), (140, 140));
        drop(eng_init);

        // Append 135 more docs incrementally via storage::append_message -> auto-indexed into segidx,
        // crossing WAL flush thresholds (#32,#64,#96,#128) + L0->L1 tiered compaction automatically!
        for i in 140..275u32 {
            let at = base + chrono::Duration::hours(i as i64);
            let sid = format!("s{i}");
            let msg = format!("新增增量消息 {i}：port_9443 网关超时与重试策略确认。");
            store.append_message("codex", &sid, "user", &msg, at).unwrap();
        }
        // Reconcile confirms incremental writes already kept segidx 100% synced (0 missing!)
        let (added, updated, deleted, _) = SegIdxEngine::reconcile_store(&store).unwrap();
        assert_eq!((added, updated, deleted), (0, 0, 0));

        // Edit one session externally & delete one -> incremental tombstones!
        let mut sfiles = crate::reindex::session_files(&store, false).unwrap();
        sfiles.sort();
        let edited_path = sfiles[0].clone();
        let edited_raw = fs::read_to_string(&edited_path).unwrap();
        fs::write(&edited_path, edited_raw.replace("port_9443", "port_8888")).unwrap();
        fs::remove_file(&sfiles[1]).unwrap();
        let (_, upd2, del2, _) = SegIdxEngine::reconcile_store(&store).unwrap();
        assert_eq!((upd2, del2), (1, 1));

        // Differential BMW vs Exhaustive check across both scoring modes on live multi-tier tombstoned state!
        let mut eng = SegIdxEngine::open(&store.segidx_dir()).unwrap();
        assert_eq!(eng.live_docs(), 274);
        assert!(eng.segment_count() >= 1);
        let q = vec!["port".into(), "9443".into(), "网关".into(), "超时".into()];
        let win = Some((
            naive_date_to_day(NaiveDate::from_ymd_opt(2026, 6, 1).unwrap()),
            naive_date_to_day(NaiveDate::from_ymd_opt(2026, 6, 10).unwrap()),
        ));
        for mode in [ScoringMode::UnifiedBm25, ScoringMode::FieldedBm25f] {
            let bmw = eng.search_candidates(&q, "all", win, 10, mode, false).unwrap();
            let exh = eng.search_candidates(&q, "all", win, 10, mode, true).unwrap();
            assert_eq!(bmw.hits.len(), exh.hits.len());
            assert!(!bmw.hits.is_empty());
            for (a, b) in bmw.hits.iter().zip(&exh.hits) {
                assert_eq!((&a.doc.session_id, &a.doc.block_id), (&b.doc.session_id, &b.doc.block_id));
                assert!((a.score - b.score).abs() < 1e-11, "{} vs {}", a.score, b.score);
            }
        }
    }

    #[test]
    fn equal_doc_count_edit_crash_between_wal_and_journal_never_double_indexes() {
        // Directly tests Codex #56/#57 Catch #2: equal-doc-count replacement crashes after WAL write,
        // before journal upsert; reconcile MUST NOT double-index any block!
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "crash2", "Crash2");
        let at = Utc::now();
        store.append_message("codex", "s1", "user", "initial token alpha_v1", at).unwrap();
        store.append_message("codex", "s2", "user", "second session beta_v1", at).unwrap();
        let (mut eng, _, live) = SegIdxEngine::rebuild_store(&store).unwrap();
        assert_eq!(live, 2);

        // Simulate equal-doc-count edit to s1: edit file on disk
        let meta = store.load_index_meta().unwrap();
        let s1_entry = meta.sessions.iter().find(|s| s.title.contains("alpha_v1")).unwrap();
        let s1_abs = store.root.join(&s1_entry.raw_rel_path);
        let raw = fs::read_to_string(&s1_abs).unwrap();
        fs::write(&s1_abs, raw.replace("alpha_v1", "alpha_v2")).unwrap();

        // Simulate crash: tombstone old doc + write new doc to WAL, WITHOUT updating journal or writing SESSION_COMMIT!
        let sess_map = eng.load_sessions_map().unwrap();
        let old_did = sess_map[&s1_entry.session_id].doc_ids[0];
        eng.tombstone_doc_id(old_did).unwrap();
        let parsed = parse_session_for_index(&store.root, &s1_abs).unwrap();
        let new_did = eng.next_doc_id;
        eng.next_doc_id += 1;
        let (blk, rs, rl, ln) = &parsed.blocks[0];
        let item = block_to_indexed(new_did, &parsed.session_id, &parsed.rel_path, blk, *rs, *rl, *ln);
        eng.append_doc_to_wal(&item).unwrap();
        drop(eng);

        // Now reconcile after crash -> live_docs MUST remain exactly 2 (zero duplicates!) and alpha_v2 is found once!
        SegIdxEngine::reconcile_store(&store).unwrap();
        let mut eng2 = SegIdxEngine::open(&store.segidx_dir()).unwrap();
        assert_eq!(eng2.live_docs(), 2, "must not double-index after mid-crash");
        let res = eng2
            .search_candidates(&["alpha".into(), "v2".into()], "all", None, 10, ScoringMode::UnifiedBm25, true)
            .unwrap();
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].doc.session_id, s1_entry.session_id);
    }

    #[test]
    fn dual_slot_manifest_recovers_when_latest_slot_corrupted_and_corrupt_postings_error() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "dur", "Dur");
        let at = Utc::now();
        store.append_message("codex", "s1", "user", "hello durability world", at).unwrap();
        let (mut eng, _, _) = SegIdxEngine::rebuild_store(&store).unwrap();
        // Force a compaction to advance generation from 1 (manifest_a) -> 2 (manifest_b)
        eng.maybe_compact(true).unwrap();
        drop(eng);

        // Corrupt manifest_b.bin -> open MUST recover cleanly from manifest_a.bin!
        let dir = store.segidx_dir();
        fs::write(dir.join("manifest_b.bin"), b"CORRUPTED_PARTIAL_WRITE").unwrap();
        let recovered = SegIdxEngine::open(&dir).unwrap();
        assert_eq!(recovered.live_docs(), 1);

        // Corrupt postings decode MUST return Err (never silently skip!)
        let mut out = Vec::new();
        assert!(decode_postings(&[0x05, 0x80], &mut out).is_err());
    }

    #[test]
    fn canonical_seek_self_heals_after_decision_header_insertion() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "heal", "Heal");
        let at = Utc::now();
        store.append_message("codex", "s1", "user", "重要原话：禁止回退 offsets。", at).unwrap();
        let (mut eng, _, _) = SegIdxEngine::rebuild_store(&store).unwrap();
        let res = eng
            .search_candidates(&["禁止".into()], "all", None, 5, ScoringMode::UnifiedBm25, true)
            .unwrap();
        assert_eq!(res.hits.len(), 1);
        let rec = &res.hits[0].doc;

        // Verify fast path (not healed) before header shift
        let (body0, _, healed0) = seek_verified_block(&store, rec).unwrap();
        assert!(!healed0);
        assert!(body0.contains("禁止回退 offsets"));

        // Insert TWO [DECISION] lines above ## 会话原话 (BUG-4 byte AND line-number shift!)
        store
            .append_session_records(&rec.rel_path, r#"- [DECISION] {"action":"test1","pad":"shifting_all_byte_offsets_by_100_bytes"}"#)
            .unwrap();
        store
            .append_session_records(&rec.rel_path, r#"- [DECISION] {"action":"test2","pad":"shifting_line_numbers_too"}"#)
            .unwrap();

        // Seek MUST self-heal via canonical (session_id, block_id) and return updated line number!
        let (body1, line1, healed1) = seek_verified_block(&store, rec).unwrap();
        assert!(healed1, "offset shift should trigger canonical self-healing");
        assert_eq!(body1, body0);
        assert!(line1 > rec.line_number as usize, "{line1} vs {}", rec.line_number);
    }

    #[test]
    fn buffered_segment_reads_slash_read_ops_with_bit_exact_search_parity() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProjectStore::new(tmp.path(), "buf", "Buf");
        let base = parse_flexible_timestamp("2026-07-01T10:00:00Z").unwrap();
        // Create 200 identical-score high-DF docs matching "兼容" to trigger tie-storm doc reads!
        for i in 0..200u32 {
            let at = base + chrono::Duration::minutes(i as i64);
            let msg = format!("标准模板消息：兼容旧协议版本配置，模块编号 m{i:03}。");
            store.append_message("codex", &format!("s{i:03}"), "user", &msg, at).unwrap();
        }
        let (_, _, live) = SegIdxEngine::rebuild_store(&store).unwrap();
        assert_eq!(live, 200);

        let dir = store.segidx_dir();
        let (manifest, _) = Manifest::load_dual_slot(&dir).unwrap();
        let seg_p = SegIdxEngine::seg_path(&dir, manifest.segments[0].seg_id);

        let mut eng_buf = SegIdxEngine::open(&dir).unwrap();
        eng_buf.segments = vec![SegmentReader::open_with_buffering(&seg_p, true).unwrap()];
        let mut eng_raw = SegIdxEngine::open(&dir).unwrap();
        eng_raw.segments = vec![SegmentReader::open_with_buffering(&seg_p, false).unwrap()];

        let q = vec!["兼容".to_string()];
        let out_buf = eng_buf
            .search_candidates(&q, "all", None, 48, ScoringMode::FieldedBm25f, false)
            .unwrap();
        let out_raw = eng_raw
            .search_candidates(&q, "all", None, 48, ScoringMode::FieldedBm25f, false)
            .unwrap();

        assert_eq!(out_buf.hits.len(), out_raw.hits.len());
        assert_eq!(out_buf.hits.len(), 48);
        for (a, b) in out_buf.hits.iter().zip(&out_raw.hits) {
            assert_eq!((&a.doc.session_id, &a.doc.block_id), (&b.doc.session_id, &b.doc.block_id));
            assert!((a.score - b.score).abs() < 1e-12);
        }
        let ops_buf = eng_buf.total_segment_read_ops();
        let ops_raw = eng_raw.total_segment_read_ops();
        assert!(
            ops_buf * 10 < ops_raw,
            "buffered reads ({ops_buf}) must be >10x fewer ReadOps than unbuffered ({ops_raw})"
        );
    }
}
