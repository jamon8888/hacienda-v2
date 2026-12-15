//! Real GLiNER backend: the [`SpanSource`] implementation over an
//! in-process ONNX Runtime session (PRD chapter 5.2, ADR-4). Feature-gated
//! behind `gliner` so the default build stays light.
//!
//! The input recipe was reverse-engineered from the official GLiNER
//! processor and validated against the live graph with an FP32 checkpoint
//! of gliner_multi_pii-v1 (see scripts/probe_gliner_run.py):
//! - prompt words: `<<ENT>> label` per label, then `<<SEP>>`;
//! - words_mask: 1-indexed text-word number at the FIRST subtoken of each
//!   text word (`subtoken_pooling = "first"`), 0 everywhere else;
//! - spans: start-major grid `(i, i+w)` for `w in 0..max_width`, masked
//!   beyond the text; the graph answers `[1, words, max_width, labels]`
//!   and a sigmoid per (span, label) yields the confidence.
//!
//! Notes from the validation runs: the FP32 checkpoint (~1.1 GiB) is the
//! supported runtime model (the int8 export lost roughly half of the
//! confidence range), and the checkpoint's label vocabulary is PII-centric
//! (person / organization / email / phone number / iban / date of birth /
//! address) - exactly the HAVEN use case. `ORT_DYLIB_PATH` must point at
//! libonnxruntime for load-dynamic builds.

use std::path::Path;
use std::sync::{Mutex, OnceLock};

use haven_common::error::{HavenError, Result};

use crate::gliner::{GlinerSpan, SpanSource};
use crate::orchestrator::lock;

const MODEL_FILE: &str = "model.onnx";

fn ort_err(e: impl std::fmt::Display) -> HavenError {
    HavenError::Config(format!("onnxruntime: {e}"))
}

/// ONNX Runtime allows exactly one environment per process (and refuses
/// further `build()` calls even after it is dropped), so the crate keeps a
/// process-wide environment and every session clones it.
fn global_env() -> Result<ort::environment::Environment> {
    static ENV: OnceLock<ort::environment::Environment> = OnceLock::new();
    if let Some(env) = ENV.get() {
        return Ok(env.clone());
    }
    let env = ort::init().build().map_err(ort_err)?;
    let _ = ENV.set(env.clone());
    Ok(env)
}

pub struct OnnxGliner {
    #[allow(dead_code)] // keeps the runtime environment alive with the session
    env: ort::environment::Environment,
    session: Mutex<ort::session::Session>,
    tokenizer: tokenizers::Tokenizer,
    ent_id: i64,
    sep_id: i64,
    cls_id: i64,
    tokenizer_sep_id: i64,
    max_width: usize,
    /// Token budget for the text of one chunk (prompt + specials live
    /// outside it, so a chunk always fits the model's max_len window).
    chunk_tokens: usize,
}

/// Per-call context for one text (shared by every chunk of that text).
struct Chunk<'a> {
    text: &'a str,
    words: &'a [(usize, usize)],
    encoded: &'a [Vec<i64>],
    label_ids: &'a [Vec<i64>],
    labels: &'a [&'a str],
}

impl OnnxGliner {
    /// Open a model directory containing `model.onnx`, `tokenizer.json`
    /// and `gliner_config.json` (as shipped by the onnx-community GLiNER
    /// exports).
    pub fn open(model_dir: &Path) -> Result<Self> {
        let cfg: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(model_dir.join("gliner_config.json"))
                .map_err(|e| HavenError::Config(format!("gliner_config.json: {e}")))?,
        )
        .map_err(|e| HavenError::Config(format!("gliner_config.json: {e}")))?;
        let max_width = cfg["max_width"].as_u64().unwrap_or(12) as usize;
        let max_len = cfg["max_len"].as_u64().unwrap_or(384) as usize;
        let ent_token = cfg["ent_token"].as_str().unwrap_or("<<ENT>>").to_string();
        let sep_token = cfg["sep_token"].as_str().unwrap_or("<<SEP>>").to_string();

        let tokenizer = tokenizers::Tokenizer::from_file(model_dir.join("tokenizer.json"))
            .map_err(|e| HavenError::Config(format!("tokenizer.json: {e}")))?;
        let id = |t: &str| -> Result<i64> {
            tokenizer
                .token_to_id(t)
                .map(i64::from)
                .ok_or_else(|| HavenError::Config(format!("tokenizer missing special token {t}")))
        };
        let ent_id = id(&ent_token)?;
        let sep_id = id(&sep_token)?;
        let cls_id = id("[CLS]")?;
        let tokenizer_sep_id = id("[SEP]")?;

        let env = global_env()?;
        let session = ort::session::Session::builder(&env)
            .map_err(ort_err)?
            .commit_from_file(model_dir.join(MODEL_FILE))
            .map_err(ort_err)?;

        Ok(OnnxGliner {
            env,
            session: Mutex::new(session),
            tokenizer,
            ent_id,
            sep_id,
            cls_id,
            tokenizer_sep_id,
            max_width,
            chunk_tokens: max_len.saturating_sub(64).max(64),
        })
    }

    /// Whitespace word boundaries as byte-offset pairs.
    fn words(text: &str) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut start: Option<usize> = None;
        for (idx, ch) in text.char_indices() {
            if ch.is_whitespace() {
                if let Some(s) = start.take() {
                    out.push((s, idx));
                }
            } else if start.is_none() {
                start = Some(idx);
            }
        }
        if let Some(s) = start {
            out.push((s, text.len()));
        }
        out
    }

    fn encode_word(&self, word: &str) -> Vec<i64> {
        match self.tokenizer.encode(word.to_lowercase().as_str(), false) {
            Ok(enc) => enc.get_ids().iter().map(|&t| i64::from(t)).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// Strip trailing punctuation/whitespace from a word-level span so a
    /// detected `1990-12-31.` or `FR76 ... 189,` does not carry the joiner.
    fn trim_end(text: &str, start: usize, mut end: usize) -> usize {
        while end > start {
            let last = match text[..end].chars().next_back() {
                Some(c) => c,
                None => break,
            };
            if last.is_whitespace() || ".,;:!?)»\"'".contains(last) {
                end -= last.len_utf8();
            } else {
                break;
            }
        }
        end
    }

    /// One forward pass over a word window; returns decoded spans.
    fn run_chunk(
        &self,
        chunk: &Chunk<'_>,
        range: std::ops::Range<usize>,
        threshold: f32,
    ) -> Result<Vec<GlinerSpan>> {
        let text = chunk.text;
        let words = chunk.words;
        let n_text = range.len();
        if n_text == 0 || chunk.labels.is_empty() {
            return Ok(Vec::new());
        }
        let k = self.max_width;
        let c = chunk.labels.len();

        // [CLS] + (ENT label)* + SEP + text words + [SEP]
        let mut ids: Vec<i64> = vec![self.cls_id];
        let mut words_mask: Vec<i64> = vec![0];
        for lab_ids in chunk.label_ids {
            ids.push(self.ent_id);
            words_mask.push(0);
            ids.extend_from_slice(lab_ids);
            words_mask.extend(std::iter::repeat_n(0, lab_ids.len()));
        }
        ids.push(self.sep_id);
        words_mask.push(0);
        for (offset, wi) in range.clone().enumerate() {
            let first = true;
            for (t, tok) in chunk.encoded[wi].iter().enumerate() {
                ids.push(*tok);
                // first subtoken of the word carries its 1-based index,
                // continuations are 0 (subtoken_pooling = "first")
                words_mask.push(if t == 0 && first {
                    i64::try_from(offset + 1).unwrap_or(0)
                } else {
                    0
                });
            }
        }
        ids.push(self.tokenizer_sep_id);
        words_mask.push(0);
        let seq = ids.len();

        // span grid: start-major (i, i+w), w in 0..max_width, end masked
        let n_spans = n_text * k;
        let mut span_idx = Vec::with_capacity(n_spans * 2);
        let mut span_mask = Vec::with_capacity(n_spans);
        for i in 0..n_text {
            for w in 0..k {
                let j = i + w;
                span_idx.push(i64::try_from(i).unwrap_or(0));
                span_idx.push(i64::try_from(j.min(n_text - 1)).unwrap_or(0));
                span_mask.push(j < n_text);
            }
        }

        let logits: Vec<f32> = {
            let mut session = lock(&self.session);
            let outputs = session
                .run(ort::inputs![
                    "input_ids" => ort::value::Tensor::from_array((vec![1_i64, seq as i64], ids.clone())).map_err(ort_err)?,
                    "attention_mask" => ort::value::Tensor::from_array((vec![1_i64, seq as i64], vec![1_i64; seq])).map_err(ort_err)?,
                    "words_mask" => ort::value::Tensor::from_array((vec![1_i64, seq as i64], words_mask.clone())).map_err(ort_err)?,
                    "text_lengths" => ort::value::Tensor::from_array((vec![1_i64, 1_i64], vec![n_text as i64])).map_err(ort_err)?,
                    "span_idx" => ort::value::Tensor::from_array((vec![1_i64, n_spans as i64, 2_i64], span_idx.clone())).map_err(ort_err)?,
                    "span_mask" => ort::value::Tensor::from_array((vec![1_i64, n_spans as i64], span_mask.clone())).map_err(ort_err)?,
                ])
                .map_err(ort_err)?;
            let (shape, data) = outputs["logits"]
                .try_extract_tensor::<f32>()
                .map_err(|e| HavenError::Config(format!("gliner logits: {e}")))?;
            let expect = n_text * k * c;
            if data.len() != expect {
                return Err(HavenError::Config(format!(
                    "gliner logits shape mismatch: got {} values, expected {expect} (dims {:?})",
                    data.len(),
                    shape
                )));
            }
            data.to_vec()
        };

        // decode per label: sigmoid, threshold, flat-NER suppression
        let mut out = Vec::new();
        for ci in 0..c {
            let mut cands: Vec<(f32, usize, usize)> = Vec::new();
            for i in 0..n_text {
                for w in 0..k {
                    let j = i + w;
                    if j >= n_text {
                        break;
                    }
                    let score = sigmoid(logits[i * k * c + w * c + ci]);
                    if score >= threshold {
                        cands.push((score, i, j));
                    }
                }
            }
            cands.sort_by(|a, b| b.0.total_cmp(&a.0));
            let mut kept: Vec<(f32, usize, usize)> = Vec::new();
            for cand in cands {
                let (_, s, e) = cand;
                // flat NER: no overlapping entities of the same label
                if kept.iter().any(|(_, ks, ke)| s < *ke && *ks < e) {
                    continue;
                }
                kept.push(cand);
            }
            for (score, i, j) in kept {
                let cs = words[range.start + i].0;
                let ce = Self::trim_end(text, cs, words[range.start + j].1);
                if ce > cs {
                    out.push(GlinerSpan {
                        label: chunk.labels[ci].to_string(),
                        start: cs,
                        end: ce,
                        score,
                    });
                }
            }
        }
        Ok(out)
    }
}

fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

impl SpanSource for OnnxGliner {
    fn name(&self) -> &str {
        "gliner-onnx"
    }

    fn spans(&self, text: &str, labels: &[&str], threshold: f32) -> Result<Vec<GlinerSpan>> {
        if labels.is_empty() || text.trim().is_empty() {
            return Ok(Vec::new());
        }
        let words = Self::words(text);
        let encoded: Vec<Vec<i64>> = words
            .iter()
            .map(|(s, e)| self.encode_word(&text[*s..*e]))
            .collect();
        let label_ids: Vec<Vec<i64>> = labels.iter().map(|l| self.encode_word(l)).collect();
        let chunk = Chunk {
            text,
            words: &words,
            encoded: &encoded,
            label_ids: &label_ids,
            labels,
        };

        let mut out = Vec::new();
        let mut i = 0;
        while i < words.len() {
            // greedy chunking by token budget (spans never cross chunks)
            let mut tokens = 0usize;
            let mut j = i;
            while j < words.len() && tokens < self.chunk_tokens {
                tokens += encoded[j].len().max(1);
                j += 1;
            }
            out.extend(self.run_chunk(&chunk, i..j, threshold)?);
            i = j;
        }
        Ok(out)
    }
}
