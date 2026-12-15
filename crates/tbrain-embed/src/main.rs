//! Optional helper for Tbrain's vector fallback (docs/VECTOR.md).
//!
//! `tbrain-embed --model-dir <dir>` reads a JSON array of strings on stdin and writes, on stdout,
//! u32 count, u32 dimension, then count x dimension little-endian f32, each vector unit length.
//! Kept out of `tbrain.exe` so the hooks and plain keyword search never load an inference runtime.

use anyhow::{bail, Context, Result};
use fastembed::{
    InitOptionsUserDefined, Pooling, QuantizationMode, TextEmbedding, TokenizerFiles, UserDefinedEmbeddingModel,
};
use std::io::{Read, Write};
use std::path::Path;

fn main() {
    if let Err(err) = run() {
        eprintln!("tbrain-embed: {err:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let Some(dir) = args.iter().position(|a| a == "--model-dir").and_then(|i| args.get(i + 1)) else {
        bail!("usage: tbrain-embed --model-dir <dir> < texts.json");
    };
    let dir = Path::new(dir);
    let read = |name: &str| std::fs::read(dir.join(name)).with_context(|| format!("读取模型文件 {}", dir.join(name).display()));
    let model = UserDefinedEmbeddingModel::new(
        read("model_optimized.onnx")?,
        TokenizerFiles {
            tokenizer_file: read("tokenizer.json")?,
            config_file: read("config.json")?,
            special_tokens_map_file: read("special_tokens_map.json")?,
            tokenizer_config_file: read("tokenizer_config.json")?,
        },
    )
    .with_pooling(Pooling::Mean)
    .with_quantization(QuantizationMode::Static);
    // The model was trained on 128 tokens (sentence-transformers max_seq_length); longer input
    // drifts away from what it learned, and the Python reference truncates there too.
    let mut options = InitOptionsUserDefined::default();
    options.max_length = 128;
    let mut embedder = TextEmbedding::try_new_from_user_defined(model, options)?;

    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let texts: Vec<String> = serde_json::from_str(&input).context("stdin 须为 JSON 字符串数组")?;
    let vectors = if texts.is_empty() { Vec::new() } else { embedder.embed(&texts, Some(32))? };
    let dim = vectors.first().map_or(0, Vec::len);
    let mut out = Vec::with_capacity(8 + vectors.len() * dim * 4);
    out.extend_from_slice(&(vectors.len() as u32).to_le_bytes());
    out.extend_from_slice(&(dim as u32).to_le_bytes());
    for v in &vectors {
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(f32::MIN_POSITIVE);
        for x in v {
            out.extend_from_slice(&(x / norm).to_le_bytes());
        }
    }
    std::io::stdout().write_all(&out)?;
    Ok(())
}
