//! Fact ledger + local answering over facts - the Query-1 contract,
//! HAVEN-side (ADR-10).
//!
//! xerj's Query-1 turns a question into an answer by handing the model a
//! NUMBERED LISTING of typed records ("facts") from the engine's store and
//! running the reply over them (xerj.org/blog/xerj-query-ai-model). Two
//! reasons keep us from riding that surface the way the sidecar adapter
//! rides `/search`: the model bundle is proprietary (and its state alone
//! costs ~674 MiB RSS), and the fact-store routes live behind the same
//! engine internals the PRD keeps out of scope (chapter 5.4). So HAVEN
//! implements the CONTRACT locally instead, still without touching xerj:
//!
//! - ingest derives one text fact per article-aware passage
//!   ([`crate::legal::passages`]) of the CLEAN text; the ledger persists
//!   as JSONL under `<root>/.haven/facts/`. Facts can therefore never
//!   carry originals - they are cut from the same pseudonymized text the
//!   search index embeds.
//! - `/v1/ask` retrieves the top-k facts with the configured reader
//!   (local Qwen index or sidecar - same hit shape), numbers them
//!   `[F1]..[Fn]` exactly like the blog's numbered record listing, and a
//!   local OpenAI-compatible chat endpoint (`answers_url`, e.g.
//!   llama-server on a Qwen3-Instruct GGUF) answers ONLY from them or
//!   replies UNKNOWN.
//! - every degenerate case (no reader configured, endpoint down, unusable
//!   reply, empty retrieval) degrades to the `UNKNOWN` status of the
//!   Query-1 envelope. The ask path never fabricates, never retries on
//!   its own and never leaves the machine; the audit stores only the
//!   question length, like `/v1/search`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::warn;

use haven_common::config::SearchConfig;
use haven_common::error::{HavenError, Result};

const FACTS_FILE: &str = "facts.jsonl";
const SYSTEM_PROMPT: &str = "You answer questions ONLY from the numbered facts provided. \
After each claim, cite the fact ids you used in square brackets, e.g. [F2]. \
If the facts do not contain the answer, reply with exactly: UNKNOWN\n\n\
/no_think"; // Qwen3 soft switch: no hidden reasoning budget wasted on short extractive answers

/// One typed record of the fact ledger (Query-1 fact format: subject,
/// kind, text, source). HAVEN facts are passage-derived, so `kind` is
/// always `"text"` today; the field stays part of the contract so richer
/// fact kinds (date/number/boolean) can land without a format break.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Fact {
    pub fact_id: String,
    pub subject_id: String,
    pub kind: String,
    pub text: String,
    pub source: String,
}

/// The fact ledger: in-memory view + JSONL persistence. Readers and the
/// ingest path share one mutex; a panic in one request must not wedge the
/// ledger (same poison-tolerant lock as the audit log).
pub struct FactStore {
    dir: PathBuf,
    passage_chars: usize,
    facts: Mutex<Vec<Fact>>,
}

impl FactStore {
    /// Open (or create) the ledger directory and load persisted facts.
    /// A corrupt line is dropped with a warning, never fatal: the ledger
    /// is a derived view, the next re-ingest rebuilds it.
    pub fn open(dir: PathBuf, passage_chars: usize) -> Result<Self> {
        fs::create_dir_all(&dir)
            .map_err(|e| HavenError::NotFound(format!("{}: {e}", dir.display())))?;
        let facts = load_jsonl(&dir.join(FACTS_FILE));
        Ok(Self {
            dir,
            passage_chars,
            facts: Mutex::new(facts),
        })
    }

    /// Replace every fact derived from `subject_id` (one document) with
    /// the passages of the fresh clean text. Deterministic ids
    /// (`{subject}#p{n}`) make re-ingests idempotent: the ledger never
    /// accumulates stale passages of an updated document.
    pub fn replace_source(&self, subject_id: &str, clean_text: &str) {
        let ps = crate::legal::passages(clean_text, self.passage_chars);
        let mut facts = crate::orchestrator::lock(&self.facts);
        facts.retain(|f| f.subject_id != subject_id);
        for (n, p) in ps.iter().enumerate() {
            facts.push(Fact {
                fact_id: format!("{subject_id}#p{}", n + 1),
                subject_id: subject_id.to_string(),
                kind: "text".to_string(),
                text: format!("{}\n{}", p.anchor, p.text),
                source: subject_id.to_string(),
            });
        }
        if let Err(e) = persist(&facts, &self.dir.join(FACTS_FILE)) {
            warn!(error = %e, subject = %subject_id, "fact ledger persist failed");
        }
    }

    /// Paged listing for the `/v1/facts` route: `(total, page)`. Only
    /// clean text is in the ledger, so a listing cannot leak originals.
    pub fn list(&self, offset: usize, limit: usize) -> (usize, Vec<Fact>) {
        let facts = crate::orchestrator::lock(&self.facts);
        let page = facts
            .iter()
            .skip(offset)
            .take(limit.max(1))
            .cloned()
            .collect();
        (facts.len(), page)
    }
}

fn load_jsonl(path: &Path) -> Vec<Fact> {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| match serde_json::from_str::<Fact>(l) {
            Ok(f) => Some(f),
            Err(e) => {
                warn!(error = %e, "dropping corrupt fact ledger line");
                None
            }
        })
        .collect()
}

/// Atomic rewrite: tmp file + rename, so a crash mid-write cannot leave a
/// truncated ledger behind (the file is also small - passages only).
fn persist(facts: &[Fact], path: &Path) -> Result<()> {
    let tmp = path.with_extension("jsonl.tmp");
    let mut out = String::new();
    for f in facts {
        out.push_str(&serde_json::to_string(f)?);
        out.push('\n');
    }
    fs::write(&tmp, out)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// The Query-1 envelope: final status is `ANSWER` or `UNKNOWN`, nothing
/// else. A failed reader is an UNKNOWN, not a guess.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum AnswerStatus {
    Answer,
    Unknown,
}

impl AnswerStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            AnswerStatus::Answer => "ANSWER",
            AnswerStatus::Unknown => "UNKNOWN",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Answer {
    pub status: AnswerStatus,
    pub answer: Option<String>,
    pub reason: Option<String>,
}

/// Numbered record listing exactly like the blog's prompt shape: the
/// question plus `[F1]..[Fn]` typed records - the model's reply runs over
/// them, evidence stays traceable to fact ids.
pub fn build_prompt(question: &str, facts: &[Fact]) -> String {
    let mut s = String::from("Facts:\n");
    for (i, f) in facts.iter().enumerate() {
        s.push_str(&format!("[F{}] (subject: {}) {}\n", i + 1, f.subject_id, f.text));
    }
    s.push_str("\nQuestion: ");
    s.push_str(question);
    s
}

/// Reasoning GGUFs (Qwen3, QwQ, R1 distills) emit a `<think>...</think>`
/// block before the visible answer. The answer contract starts at the
/// first character after it; the block itself is never quoted, cited or
/// interpreted. Returns the text trimmed when there is no block; an
/// unterminated block counts as no visible answer (empty, fail closed).
pub fn strip_think(text: &str) -> String {
    let lower = text.to_lowercase();
    match lower.find("<think>") {
        Some(start) => {
            match lower[start..].find("</think>") {
                Some(off) => text[start + off + "</think>".len()..].trim().to_string(),
                None => String::new(),
            }
        }
        None => text.trim().to_string(),
    }
}

/// Answer `question` from `facts` through the local reader
/// (`answers_url`, OpenAI-compatible `POST /v1/chat/completions`).
/// Never returns `Err`: every failure mode collapses to `UNKNOWN` with a
/// reason, which is the fail-closed contract of this route.
pub async fn answer(
    http: &reqwest::Client,
    cfg: &SearchConfig,
    question: &str,
    facts: &[Fact],
) -> Answer {
    let Some(base) = cfg
        .answers_url
        .as_deref()
        .map(|s| s.trim_end_matches('/'))
    else {
        return Answer {
            status: AnswerStatus::Unknown,
            answer: None,
            reason: Some("no local reader configured (search.answers_url)".to_string()),
        };
    };
    if facts.is_empty() {
        return Answer {
            status: AnswerStatus::Unknown,
            answer: None,
            reason: Some("no facts retrieved for this question".to_string()),
        };
    }
    let url = format!("{base}/v1/chat/completions");
    let body = json!({
        "model": cfg.answers_model.clone().unwrap_or_default(),
        "messages": [
            { "role": "system", "content": SYSTEM_PROMPT },
            { "role": "user", "content": build_prompt(question, facts) },
        ],
        "temperature": 0,
        "max_tokens": 768,
        "stream": false,
    });
    let resp = match http.post(&url).json(&body).send().await {
        Ok(r) => r,
        Err(e) => {
            return Answer {
                status: AnswerStatus::Unknown,
                answer: None,
                reason: Some(format!("local reader unreachable: {e}")),
            };
        }
    };
    if !resp.status().is_success() {
        return Answer {
            status: AnswerStatus::Unknown,
            answer: None,
            reason: Some(format!("local reader answered {}", resp.status())),
        };
    }
    let v: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            return Answer {
                status: AnswerStatus::Unknown,
                answer: None,
                reason: Some(format!("local reader reply unparsable: {e}")),
            };
        }
    };
    let text = strip_think(
        v["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or(""),
    );
    if text.is_empty() {
        return Answer {
            status: AnswerStatus::Unknown,
            answer: None,
            reason: Some("local reader returned an empty reply".to_string()),
        };
    }
    // Abstention: the model was told to reply exactly UNKNOWN when the
    // facts do not carry the answer. Anything that leads with UNKNOWN is
    // an abstention, never quoted as an answer.
    if text.to_uppercase().starts_with("UNKNOWN") {
        return Answer {
            status: AnswerStatus::Unknown,
            answer: None,
            reason: Some("reader abstained: the retrieved facts lack the answer".to_string()),
        };
    }
    Answer {
        status: AnswerStatus::Answer,
        answer: Some(text.to_string()),
        reason: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_replace_is_idempotent_and_persists() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");
        let dir = tmp.path().to_path_buf();
        let store = FactStore::open(dir.clone(), 1200).expect("open");
        let text = "TITRE I\nDispositions generales.\nArticle 1: Le delai est de trente jours.\nLe delai court de la notification.\nArticle 2: Recours devant la cour.\nLe recours est suspensif.";
        store.replace_source("docA", text);
        let (total, page) = store.list(0, 100);
        assert!(total >= 2, "article-aware facts expected, got {total}");
        assert!(page.iter().all(|f| f.subject_id == "docA" && f.kind == "text"));
        assert!(page.iter().any(|f| f.fact_id == "docA#p1"));
        // Re-ingest with shorter text: stale passages disappear.
        store.replace_source(
            "docA",
            "Article 1: Le delai est de trente jours.\nLe delai court de la notification.",
        );
        let (total2, page2) = store.list(0, 100);
        assert_eq!(total2, 1, "re-ingest replaces, never accumulates");
        assert_eq!(page2[0].fact_id, "docA#p1");
        // Reload from disk: the ledger persists.
        let reloaded = FactStore::open(dir, 1200).expect("reopen");
        assert_eq!(reloaded.list(0, 100).0, 1);
    }

    #[test]
    fn prompt_numbers_facts_like_the_blog_listing() {
        let f = Fact {
            fact_id: "docA#p1".into(),
            subject_id: "docA".into(),
            kind: "text".into(),
            text: "Article 1: Le delai est de trente jours.".into(),
            source: "docA".into(),
        };
        let p = build_prompt("Quel est le delai?", std::slice::from_ref(&f));
        assert!(p.contains("[F1] (subject: docA)"));
        assert!(p.contains("Quel est le delai?"));
    }

    #[tokio::test]
    async fn answer_fails_closed_without_reader() {
        let cfg = SearchConfig::default();
        let http = reqwest::Client::new();
        let a = answer(&http, &cfg, "q", &[]).await;
        assert_eq!(a.status, AnswerStatus::Unknown);
        assert!(a.reason.as_deref().unwrap_or("").contains("answers_url"));
    }

    #[tokio::test]
    async fn answer_fails_closed_on_unreachable_reader() {
        let cfg = SearchConfig {
            answers_url: Some("http://127.0.0.1:1".to_string()),
            ..SearchConfig::default()
        };
        let http = reqwest::Client::new();
        let f = Fact {
            fact_id: "d#p1".into(),
            subject_id: "d".into(),
            kind: "text".into(),
            text: "x".into(),
            source: "d".into(),
        };
        let a = answer(&http, &cfg, "q", std::slice::from_ref(&f)).await;
        assert_eq!(a.status, AnswerStatus::Unknown);
        assert!(a.reason.as_deref().unwrap_or("").contains("unreachable"));
    }

    #[test]
    fn strip_think_unwraps_reasoning_models() {
        assert_eq!(
            strip_think("<think>let me check F1...</think>Le delai est de trente jours [F1]."),
            "Le delai est de trente jours [F1]."
        );
        // No block: unchanged (trimmed).
        assert_eq!(strip_think("  UNKNOWN  "), "UNKNOWN");
        // Unterminated block: no visible answer at all.
        assert_eq!(strip_think("<think>rambling without a close"), "");
        // Abstention AFTER reasoning must still be detected by answer():
        assert_eq!(
            strip_think("<think>the facts say nothing</think>UNKNOWN"),
            "UNKNOWN"
        );
    }
}
