//! Vector fallback (docs/VECTOR.md): when the words of a query are nowhere in the memory, a
//! small local multilingual model finds the messages closest in meaning.
//!
//! Everything here is optional and derived. The model and the `tbrain-embed` helper are installed
//! on demand; vectors are cached outside the memory directory and can be deleted at any time.

use crate::config::app_home;
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

pub const MODEL_NAME: &str = "paraphrase-multilingual-MiniLM-L12-v2-q";
pub const MODEL_REPO: &str = "Qdrant/paraphrase-multilingual-MiniLM-L12-v2-onnx-Q";
/// Pinned so every install gets the same bytes; each file is checked against its SHA-256.
pub const MODEL_REVISION: &str = "faf4aa4225822f3bc6376869cb1164e8e3feedd0";
pub const MODEL_FILES: &[(&str, &str, u64)] = &[
    ("model_optimized.onnx", "634d0f66c29dc934c8fa72b8a4fe91dd4d420a22f1d82a241058d4316e659a99", 235_052_644),
    ("tokenizer.json", "fa685fc160bbdbab64058d4fc91b60e62d207e8dc60b9af5c002c5ab946ded00", 17_083_009),
    ("config.json", "c8ec081fdad2df991bf5abbf18418fec7a5cdaa421f60ffb060a30040b8c376f", 673),
    ("special_tokens_map.json", "8c785abebea9ae3257b61681b4e6fd8365ceafde980c21970d001e834cf10835", 964),
    ("tokenizer_config.json", "0666eebf692422757e1dddf3c9fb1ded73ba3dc726c5828671fc89e45bf3609f", 1_416),
];

/// Anything that turns texts into unit vectors of one fixed dimension.
pub trait Embed: Send + Sync {
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    /// Cache files are kept per model.
    fn model(&self) -> &str;
}

#[derive(Clone)]
pub struct EmbedderRef(pub Arc<dyn Embed>);

impl fmt::Debug for EmbedderRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EmbedderRef({})", self.0.model())
    }
}

pub fn model_dir() -> PathBuf {
    match std::env::var("TBRAIN_VECTOR_MODEL_DIR") {
        Ok(dir) if !dir.trim().is_empty() => PathBuf::from(dir.trim()),
        _ => app_home().join("models").join(MODEL_NAME),
    }
}

/// `tbrain-embed` next to the running executable, or `TBRAIN_EMBED_EXE`.
pub fn helper_exe() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("TBRAIN_EMBED_EXE") {
        let path = PathBuf::from(path.trim());
        return path.is_file().then_some(path);
    }
    let name = if cfg!(windows) { "tbrain-embed.exe" } else { "tbrain-embed" };
    let path = std::env::current_exe().ok()?.parent()?.join(name);
    path.is_file().then_some(path)
}

/// Missing or wrong-sized model files; empty when the model is installed.
pub fn missing_model_files(dir: &Path) -> Vec<&'static str> {
    MODEL_FILES
        .iter()
        .filter(|(name, _, size)| std::fs::metadata(dir.join(name)).map(|m| m.len() != *size).unwrap_or(true))
        .map(|(name, _, _)| *name)
        .collect()
}

/// The installed helper and model, or why vectors are unavailable.
pub fn system_embedder() -> std::result::Result<EmbedderRef, String> {
    let Some(exe) = helper_exe() else {
        return Err("未找到 tbrain-embed（向量组件未安装）".into());
    };
    let dir = model_dir();
    let missing = missing_model_files(&dir);
    if !missing.is_empty() {
        return Err(format!("向量模型未安装或不完整（{}），可运行 `tbrain vector install`", missing.join(", ")));
    }
    Ok(EmbedderRef(Arc::new(Helper { exe, dir })))
}

struct Helper {
    exe: PathBuf,
    dir: PathBuf,
}

impl Embed for Helper {
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let mut child = Command::new(&self.exe)
            .arg("--model-dir")
            .arg(&self.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("启动 {}", self.exe.display()))?;
        // stdin and stderr run on their own threads so no pipe can fill up and stall the others.
        let input = serde_json::to_vec(texts)?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let writer = std::thread::spawn(move || stdin.write_all(&input));
        let mut stderr = child.stderr.take().expect("piped stderr");
        let errors = std::thread::spawn(move || {
            let mut err = Vec::new();
            let _ = stderr.read_to_end(&mut err);
            String::from_utf8_lossy(&err).chars().take(2000).collect::<String>()
        });
        let mut out = Vec::new();
        child.stdout.take().expect("piped stdout").read_to_end(&mut out)?;
        let status = child.wait()?;
        let err = errors.join().unwrap_or_default();
        let wrote = writer.join().map_err(|_| anyhow!("写入 tbrain-embed 失败"))?;
        if !status.success() {
            bail!("tbrain-embed 失败：{}", err.trim());
        }
        wrote?;
        decode(&out, texts.len())
    }

    fn model(&self) -> &str {
        MODEL_NAME
    }
}

fn decode(out: &[u8], expected: usize) -> Result<Vec<Vec<f32>>> {
    let word = |i: usize| -> Result<u32> {
        Ok(u32::from_le_bytes(out.get(i..i + 4).ok_or_else(|| anyhow!("tbrain-embed 输出被截断"))?.try_into()?))
    };
    let (n, dim) = (word(0)? as usize, word(4)? as usize);
    if n != expected || (n > 0 && dim == 0) || out.len() != 8 + n * dim * 4 {
        bail!("tbrain-embed 输出与输入不符（{n} 条、{dim} 维，应为 {expected} 条）");
    }
    Ok(out[8..]
        .chunks_exact(dim.max(1) * 4)
        .map(|v| v.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().expect("4 bytes"))).collect())
        .collect())
}

/// Downloads the pinned model files into `dir`, checking size and SHA-256; files already present
/// and correct are kept. Uses the same HTTP stack (and proxy settings) as the rest of Tbrain.
pub fn install_model(dir: &Path, mut progress: impl FnMut(&str)) -> Result<()> {
    use sha2::{Digest, Sha256};
    std::fs::create_dir_all(dir)?;
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(1800))
        .user_agent(concat!("tbrain/", env!("CARGO_PKG_VERSION")))
        .build()?;
    for (name, sha, size) in MODEL_FILES {
        let path = dir.join(name);
        if std::fs::metadata(&path).is_ok_and(|m| m.len() == *size) && sha256_file(&path)? == *sha {
            progress(&format!("已有 {name}"));
            continue;
        }
        progress(&format!("下载 {name}（{:.1} MB）", *size as f64 / 1e6));
        let url = format!("https://huggingface.co/{MODEL_REPO}/resolve/{MODEL_REVISION}/{name}");
        let mut resp = client.get(&url).send()?.error_for_status().with_context(|| url.clone())?;
        // Per-process name: two installers never write the same temporary file.
        let tmp = path.with_extension(format!("part{}", std::process::id()));
        let mut file = std::fs::File::create(&tmp)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 1 << 16];
        let mut total = 0u64;
        loop {
            let n = resp.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n])?;
            total += n as u64;
        }
        drop(file);
        let got = hex(&hasher.finalize());
        if total != *size || got != *sha {
            let _ = std::fs::remove_file(&tmp);
            bail!("{name} 校验失败：大小 {total}（应为 {size}），SHA-256 {got}");
        }
        std::fs::rename(&tmp, &path)?;
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------------------------
// Sliding-window passage chunking (`T5` long-message support > 112 tokens, stride 80).

/// Default sliding-window chunk size in estimated model tokens (fits MiniLM 128-token ceiling).
pub const CHUNK_MAX_TOKENS: usize = 112;
/// Default sliding-window stride in estimated model tokens (32-token overlap).
pub const CHUNK_STRIDE_TOKENS: usize = 80;

/// One UTF-8-safe chunk of a message with its exact byte range inside the original message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextChunk {
    pub byte_start: usize,
    pub byte_end: usize,
    pub text: String,
}

/// Split `text` into overlapping token-bounded chunks (`max_tokens`, `stride`) so long messages
/// (e.g. 6 KB diffs with buried needles at the tail) are never truncated by 128-token embedders.
/// Short messages (`<= max_tokens` estimated tokens) return a single unmodified chunk `(0..len)`.
pub fn sliding_window_chunks(text: &str, max_tokens: usize, stride: usize) -> Vec<TextChunk> {
    let max_tokens = max_tokens.max(16);
    let stride = stride.clamp(1, max_tokens);
    if text.is_empty() {
        return vec![TextChunk {
            byte_start: 0,
            byte_end: 0,
            text: String::new(),
        }];
    }

    let mut tok_spans: Vec<(usize, usize)> = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((idx, c)) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        if crate::text::is_cjk(c) {
            tok_spans.push((idx, idx + c.len_utf8()));
            continue;
        }
        if c.is_ascii_alphanumeric() {
            let start = idx;
            let mut end = idx + c.len_utf8();
            while let Some(&(ni, nc)) = chars.peek() {
                if nc.is_ascii_alphanumeric() {
                    end = ni + nc.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            let mut seg_s = start;
            while seg_s < end {
                let seg_e = (seg_s + 5).min(end);
                tok_spans.push((seg_s, seg_e));
                seg_s = seg_e;
            }
            continue;
        }
        tok_spans.push((idx, idx + c.len_utf8()));
    }

    if tok_spans.len() <= max_tokens {
        return vec![TextChunk {
            byte_start: 0,
            byte_end: text.len(),
            text: text.to_string(),
        }];
    }

    let mut chunks = Vec::new();
    let mut pos = 0usize;
    while pos < tok_spans.len() {
        let end_tok = (pos + max_tokens).min(tok_spans.len());
        let bs = tok_spans[pos].0;
        let be = tok_spans[end_tok - 1].1;
        chunks.push(TextChunk {
            byte_start: bs,
            byte_end: be,
            text: text[bs..be].to_string(),
        });
        if end_tok == tok_spans.len() {
            break;
        }
        pos += stride;
    }
    chunks
}

// ---------------------------------------------------------------------------------------------
// Cache: derived, per project and model, outside the memory directory.

const MAGIC_V2: &[u8; 4] = b"TBV2";

/// Stable across builds and platforms (unlike `DefaultHasher`).
fn key(text: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^ (text.len() as u64).rotate_left(32)
}

pub struct VectorCache {
    path: PathBuf,
    model_id: String,
    dim: usize,
    vectors: HashMap<u64, Vec<f32>>,
    dirty: bool,
}

impl VectorCache {
    pub fn path_for(project_id: &str, model: &str) -> PathBuf {
        // Injective: other bytes become _xx hex, so 酒店 and 支付 never share a file.
        let safe = |s: &str| {
            s.bytes()
                .map(|b| if b.is_ascii_alphanumeric() || b"-.".contains(&b) { (b as char).to_string() } else { format!("_{b:02x}") })
                .collect::<String>()
        };
        app_home().join("cache").join("vectors").join(safe(project_id)).join(format!("{}.bin", safe(model)))
    }

    /// An unreadable or foreign file is treated as empty; it is only a cache.
    pub fn load(path: PathBuf) -> Self {
        Self::load_checked(path, None)
    }

    /// Load cache and strictly validate embedded `model` identity (prevents cross-model cache
    /// collisions if files are copied or renamed; legacy/mismatched caches cleanly rebuild).
    pub fn load_for_model(path: PathBuf, expected_model: &str) -> Self {
        Self::load_checked(path, Some(expected_model))
    }

    fn load_checked(path: PathBuf, expected_model: Option<&str>) -> Self {
        let mut cache = Self {
            path,
            model_id: expected_model.unwrap_or_default().to_string(),
            dim: 0,
            vectors: HashMap::new(),
            dirty: false,
        };
        let Ok(bytes) = std::fs::read(&cache.path) else { return cache };
        if bytes.len() < 10 || &bytes[..4] != MAGIC_V2 {
            // Reject legacy TBV1 or foreign headers so TBV2 caches always carry verified model identity.
            return cache;
        }
        let mlen = u16::from_le_bytes(bytes[4..6].try_into().expect("2 bytes")) as usize;
        let hdr_end = 6 + mlen + 4;
        if mlen == 0 || bytes.len() < hdr_end {
            return cache;
        }
        let Ok(stored_model) = std::str::from_utf8(&bytes[6..6 + mlen]) else {
            return cache;
        };
        if stored_model.trim().is_empty() {
            return cache;
        }
        if let Some(exp) = expected_model {
            if exp.trim().is_empty() || stored_model != exp {
                return cache;
            }
        }
        if cache.model_id.is_empty() {
            cache.model_id = stored_model.to_string();
        }
        let dim = u32::from_le_bytes(bytes[6 + mlen..hdr_end].try_into().expect("4 bytes")) as usize;
        let body = &bytes[hdr_end..];
        let record = 8 + dim * 4;
        if dim == 0 || body.len() % record != 0 {
            return cache;
        }
        cache.dim = dim;
        for chunk in body.chunks_exact(record) {
            let k = u64::from_le_bytes(chunk[..8].try_into().expect("8 bytes"));
            let v: Vec<f32> = chunk[8..].chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().expect("4 bytes"))).collect();
            // A damaged record is dropped and recomputed when next needed.
            if v.iter().all(|x| x.is_finite()) {
                cache.vectors.insert(k, v);
            }
        }
        cache
    }

    pub fn len(&self) -> usize {
        self.vectors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.vectors.is_empty()
    }

    /// Vectors for `texts`, embedding at most `max_new` that the cache lacks (earlier texts first);
    /// `None` for the rest. `query`, when given, is embedded in the same helper run and returned
    /// but never cached: a cache of one-off queries would only grow and force rewrites.
    pub fn vectors(
        &mut self,
        embedder: &dyn Embed,
        texts: &[&str],
        query: Option<&str>,
        max_new: usize,
    ) -> Result<Lookup> {
        let (query, skipped) = self.fill_entries(embedder, texts, query, max_new)?;
        Ok(Lookup {
            vectors: texts.iter().map(|t| self.vectors.get(&key(t)).cloned()).collect(),
            query,
            skipped,
        })
    }

    /// Populates the cache without gathering the resulting vectors.
    pub(crate) fn warm_entries(&mut self, embedder: &dyn Embed, texts: &[&str]) -> Result<()> {
        self.fill_entries(embedder, texts, None, usize::MAX)?;
        Ok(())
    }

    fn fill_entries(
        &mut self,
        embedder: &dyn Embed,
        texts: &[&str],
        query: Option<&str>,
        max_new: usize,
    ) -> Result<(Option<Vec<f32>>, usize)> {
        let mut missing: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut skipped = 0;
        for t in texts {
            let k = key(t);
            if !self.vectors.contains_key(&k) && seen.insert(k) {
                if missing.len() < max_new {
                    missing.push((*t).to_string());
                } else {
                    skipped += 1;
                }
            }
        }
        let mut query_vec = None;
        let mut pending: Vec<String> = query.map(str::to_string).into_iter().collect();
        let had_query = !pending.is_empty();
        let mut rest = missing.into_iter();
        loop {
            pending.extend(rest.by_ref().take(4096 - pending.len()));
            if pending.is_empty() {
                break;
            }
            let got = embedder.embed(&pending)?;
            if got.len() != pending.len() {
                bail!("向量数量不符（{} / {}）", got.len(), pending.len());
            }
            for (i, (text, v)) in pending.iter().zip(got).enumerate() {
                if self.dim == 0 {
                    self.dim = v.len();
                }
                if v.len() != self.dim || !v.iter().all(|x| x.is_finite()) {
                    bail!("向量维度或数值异常（{} 维，缓存为 {} 维），可删除缓存 {}", v.len(), self.dim, self.path.display());
                }
                if had_query && query_vec.is_none() && i == 0 {
                    query_vec = Some(v);
                } else {
                    self.vectors.insert(key(text), v);
                    self.dirty = true;
                }
            }
            pending.clear();
        }
        Ok((query_vec, skipped))
    }

    /// Atomic replace; a concurrent writer can only make the other's additions recomputed later.
    pub fn save(&mut self) -> Result<()> {
        if !self.dirty || self.model_id.trim().is_empty() {
            return Ok(());
        }
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mbytes = self.model_id.as_bytes();
        let mlen = mbytes.len().min(u16::MAX as usize);
        let mut bytes = Vec::with_capacity(10 + mlen + self.vectors.len() * (8 + self.dim * 4));
        bytes.extend_from_slice(MAGIC_V2);
        bytes.extend_from_slice(&(mlen as u16).to_le_bytes());
        bytes.extend_from_slice(&mbytes[..mlen]);
        bytes.extend_from_slice(&(self.dim as u32).to_le_bytes());
        let mut keys: Vec<_> = self.vectors.keys().copied().collect();
        keys.sort_unstable();
        for k in keys {
            bytes.extend_from_slice(&k.to_le_bytes());
            for x in &self.vectors[&k] {
                bytes.extend_from_slice(&x.to_le_bytes());
            }
        }
        let tmp = self.path.with_extension(format!("tmp{}", std::process::id()));
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, &self.path)?;
        self.dirty = false;
        Ok(())
    }
}

pub struct Lookup {
    pub vectors: Vec<Option<Vec<f32>>>,
    pub query: Option<Vec<f32>>,
    /// Uncached texts left out by `max_new`.
    pub skipped: usize,
}

pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_checks_counts() {
        let mut out = Vec::new();
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&0.6f32.to_le_bytes());
        out.extend_from_slice(&0.8f32.to_le_bytes());
        assert_eq!(decode(&out, 1).unwrap(), vec![vec![0.6, 0.8]]);
        assert!(decode(&out, 2).is_err());
        assert!(decode(&out[..10], 1).is_err());
        let mut zero_dim = 1u32.to_le_bytes().to_vec();
        zero_dim.extend_from_slice(&0u32.to_le_bytes());
        assert!(decode(&zero_dim, 1).is_err());
    }

    #[test]
    fn keys_are_stable() {
        assert_eq!(key("登录超时"), key("登录超时"));
        assert_ne!(key("a"), key("b"));
        assert_eq!(key(""), 0xcbf2_9ce4_8422_2325);
    }

    #[test]
    fn pinned_hashes_are_full_sha256() {
        for (name, sha, _) in MODEL_FILES {
            assert!(sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()), "{name}: {sha}");
        }
    }

    #[test]
    fn cache_paths_keep_chinese_projects_apart() {
        assert_ne!(VectorCache::path_for("酒店", "m"), VectorCache::path_for("支付", "m"));
        assert_ne!(VectorCache::path_for("a_b", "m"), VectorCache::path_for("a b", "m"));
    }

    #[test]
    fn sliding_window_chunks_preserve_short_and_cover_6kb_tails() {
        let short = "Short message under 112 tokens.";
        let sc = sliding_window_chunks(short, CHUNK_MAX_TOKENS, CHUNK_STRIDE_TOKENS);
        assert_eq!(sc.len(), 1);
        assert_eq!((sc[0].byte_start, sc[0].byte_end), (0, short.len()));

        let long = format!(
            "{}NEEDLE_AT_TAIL_9988",
            "ordinary repeated log sentence with padding tokens. ".repeat(140)
        );
        assert!(long.len() > 6_000);
        let chunks = sliding_window_chunks(&long, CHUNK_MAX_TOKENS, CHUNK_STRIDE_TOKENS);
        assert!(chunks.len() > 4);
        assert!(chunks.last().unwrap().text.contains("NEEDLE_AT_TAIL_9988"));
        for c in &chunks {
            assert_eq!(&long[c.byte_start..c.byte_end], c.text);
        }
    }

    #[test]
    fn tbv2_cache_rejects_mismatched_empty_and_legacy_tbv1() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("cache.bin");
        let mut c = VectorCache::load_for_model(path.clone(), "model-a");
        c.dim = 2;
        c.vectors.insert(key("hello"), vec![0.6, 0.8]);
        c.dirty = true;
        c.save().unwrap();

        let ok = VectorCache::load_for_model(path.clone(), "model-a");
        assert_eq!(ok.len(), 1);
        assert_eq!(VectorCache::load_for_model(path.clone(), "model-b").len(), 0);
        assert_eq!(VectorCache::load_for_model(path.clone(), "").len(), 0);

        // Empty stored model ID inside TBV2 header MUST be rejected
        let empty_model_path = tmp.path().join("empty_model.bin");
        let mut raw_empty = Vec::new();
        raw_empty.extend_from_slice(MAGIC_V2);
        raw_empty.extend_from_slice(&0u16.to_le_bytes());
        raw_empty.extend_from_slice(&2u32.to_le_bytes());
        raw_empty.extend_from_slice(&key("hello").to_le_bytes());
        raw_empty.extend_from_slice(&0.6f32.to_le_bytes());
        raw_empty.extend_from_slice(&0.8f32.to_le_bytes());
        std::fs::write(&empty_model_path, &raw_empty).unwrap();
        assert_eq!(VectorCache::load_for_model(empty_model_path.clone(), "model-a").len(), 0);
        assert_eq!(VectorCache::load(empty_model_path).len(), 0);

        // Legacy TBV1 cache MUST be rejected cleanly so it rebuilds as TBV2
        let v1_path = tmp.path().join("legacy_v1.bin");
        let mut raw_v1 = Vec::new();
        raw_v1.extend_from_slice(b"TBV1");
        raw_v1.extend_from_slice(&2u32.to_le_bytes());
        raw_v1.extend_from_slice(&key("hello").to_le_bytes());
        raw_v1.extend_from_slice(&0.6f32.to_le_bytes());
        raw_v1.extend_from_slice(&0.8f32.to_le_bytes());
        std::fs::write(&v1_path, &raw_v1).unwrap();
        assert_eq!(VectorCache::load_for_model(v1_path.clone(), "model-a").len(), 0);
        assert_eq!(VectorCache::load(v1_path).len(), 0);
    }
}
