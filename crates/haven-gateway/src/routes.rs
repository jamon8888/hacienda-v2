//! REST surface (:8090) - PRD chapter 11 endpoint table, v1 skeleton.

use std::collections::HashMap;

use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use haven_common::config::RestoreMode;
use haven_common::error::HavenError;
use haven_common::model::EntityKind;
use haven_pipeline::orchestrator::lock;
use haven_vault::audit::AuditRecord;
use haven_vault::{LexiconEntry, LexiconSnapshot, LexiconStatus};

use crate::state::Shared;

pub struct ApiError(pub HavenError);

impl From<HavenError> for ApiError {
    fn from(e: HavenError) -> Self {
        ApiError(e)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, msg) = match &self.0 {
            HavenError::NotFound(_) => (StatusCode::NOT_FOUND, self.0.to_string()),
            HavenError::RestoreRefused { .. } | HavenError::AuditChainBroken { .. } => {
                (StatusCode::CONFLICT, self.0.to_string())
            }
            HavenError::PolicyDenied(_) => (StatusCode::FORBIDDEN, self.0.to_string()),
            HavenError::Upstream(_) => (StatusCode::SERVICE_UNAVAILABLE, self.0.to_string()),
            HavenError::Json(_) => (StatusCode::BAD_REQUEST, self.0.to_string()),
            _ => (StatusCode::INTERNAL_SERVER_ERROR, self.0.to_string()),
        };
        (status, Json(json!({ "error": msg }))).into_response()
    }
}

async fn auth(State(state): State<Shared>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    // /v1/health carries no data; /ui is the static review shell (no data
    // inside, every API call it makes still needs the bearer token).
    if path == "/v1/health" || path == "/ui" {
        return next.run(req).await;
    }
    let expected = format!("Bearer {}", state.token);
    let ok = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(|v| v == expected)
        .unwrap_or(false);
    if !ok {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    next.run(req).await
}

pub fn router(state: Shared) -> Router {
    Router::new()
        .route("/v1/health", get(health))
        .route("/ui", get(ui_page))
        .route("/v1/scan", post(scan))
        .route("/v1/documents", get(documents))
        .route("/v1/documents/{doc_id}/clean", get(clean))
        .route("/v1/documents/{doc_id}/review", get(review))
        .route("/v1/annotations", post(annotate))
        .route("/v1/restore", post(restore))
        .route("/v1/search", post(search))
        .route("/v1/ask", post(ask))
        .route("/v1/facts", get(list_facts))
        .route("/v1/audit", get(audit_tail))
        .route("/v1/lexicon", get(lexicon_list).post(lexicon_create))
        .route(
            "/v1/lexicon/{id}",
            put(lexicon_update).delete(lexicon_delete),
        )
        .route("/v1/lexicon/{id}/confirm", post(lexicon_confirm))
        .layer(middleware::from_fn_with_state(state.clone(), auth))
        .with_state(state)
}

#[derive(Deserialize)]
struct LexiconReq {
    kind: String,
    role: String,
    canonical: String,
    #[serde(default)]
    aliases: Vec<String>,
}

async fn lexicon_list(State(st): State<Shared>) -> Result<Json<LexiconSnapshot>, ApiError> {
    Ok(Json(st.lexicon.snapshot()?))
}

async fn lexicon_create(
    State(st): State<Shared>,
    Json(req): Json<LexiconReq>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let kind = parse_lexicon_kind(&req.kind)?;
    let entry = st
        .lexicon
        .create_candidate(kind, req.role, req.canonical, req.aliases)?;
    audit_lexicon(&st, "lexicon_candidate_created", &entry)?;
    Ok((StatusCode::CREATED, Json(json!({"entry": entry}))))
}

async fn lexicon_update(
    State(st): State<Shared>,
    Path(id): Path<String>,
    Json(req): Json<LexiconReq>,
) -> Result<Json<Value>, ApiError> {
    let kind = parse_lexicon_kind(&req.kind)?;
    let entry = st
        .lexicon
        .update_candidate(&id, kind, req.role, req.canonical, req.aliases)?;
    audit_lexicon(&st, "lexicon_candidate_updated", &entry)?;
    Ok(Json(json!({"entry": entry})))
}

async fn lexicon_confirm(
    State(st): State<Shared>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let entry = st.lexicon.confirm(&id)?;
    audit_lexicon(&st, "lexicon_entry_confirmed", &entry)?;
    Ok(Json(json!({"entry": entry})))
}

async fn lexicon_delete(
    State(st): State<Shared>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    st.lexicon.remove(&id)?;
    let mut audit = st
        .pipeline
        .audit
        .lock()
        .map_err(|_| HavenError::Config("audit lock poisoned".into()))?;
    audit.append(
        "steward",
        "lexicon_entry_removed",
        None,
        &json!({"entry_id": id}),
    )?;
    Ok(StatusCode::NO_CONTENT)
}

fn parse_lexicon_kind(value: &str) -> Result<EntityKind, HavenError> {
    EntityKind::parse(value)
        .ok_or_else(|| HavenError::Config(format!("unknown entity kind '{value}'")))
}

fn audit_lexicon(st: &Shared, action: &str, entry: &LexiconEntry) -> Result<(), HavenError> {
    let mut audit = st
        .pipeline
        .audit
        .lock()
        .map_err(|_| HavenError::Config("audit lock poisoned".into()))?;
    let status = match entry.status {
        LexiconStatus::Candidate => "candidate",
        LexiconStatus::Confirmed => "confirmed",
    };
    audit.append(
        "steward",
        action,
        None,
        &json!({
            "entry_id": entry.id,
            "status": status,
            "alias_count": entry.aliases.len(),
        }),
    )?;
    Ok(())
}

/// The review UI shell: a single self-contained HTML file (inline CSS/JS,
/// no CDN, no build step) embedded into the binary at compile time - PRD
/// chapter 13 keeps binaries self-contained. The Tiptap/ProseMirror editor
/// swap is M3 polish; the selection -> annotation flow is live today.
async fn ui_page() -> Html<&'static str> {
    Html(include_str!("../assets/ui.html"))
}

fn restore_mode_name(m: RestoreMode) -> &'static str {
    match m {
        RestoreMode::Full => "full",
        RestoreMode::Redacted => "redacted",
        RestoreMode::Deny => "deny",
    }
}

async fn health(State(st): State<Shared>) -> Json<Value> {
    Json(json!({
        "status": "ok",
        "detector": st.pipeline.detector.name(),
        "session": st.pipeline.session,
        "upstream": {
            "anthropic": st.config.upstream.anthropic_base_url.is_some(),
            "openai": st.config.upstream.openai_base_url.is_some(),
        },
        "search": st.search.name(),
        "policy": {
            "agent_restore": restore_mode_name(st.config.policy.agent_restore),
            "ui_restore": restore_mode_name(st.config.policy.ui_restore),
        },
    }))
}

#[derive(Deserialize, Default)]
struct ScanReq {
    #[serde(default)]
    path: Option<String>,
}

async fn scan(State(st): State<Shared>, Json(req): Json<ScanReq>) -> Result<Json<Value>, ApiError> {
    let dir = req.path.as_ref().map(std::path::PathBuf::from);
    let mut documents = st.pipeline.ingest_dir(dir.as_deref())?;
    for document in &mut documents {
        document.path = st.lexicon.sanitize_path(&document.path);
    }
    Ok(Json(
        json!({ "scanned": documents.len(), "documents": documents }),
    ))
}

async fn documents(State(st): State<Shared>) -> Result<Json<Value>, ApiError> {
    let mut documents = st.pipeline.store.list()?;
    for document in &mut documents {
        document.path = st.lexicon.sanitize_path(&document.path);
    }
    Ok(Json(json!({ "documents": documents })))
}

async fn clean(
    State(st): State<Shared>,
    Path(doc_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let text = st.pipeline.store.clean_text(&doc_id)?;
    Ok(Json(json!({ "doc_id": doc_id, "clean_markdown": text })))
}

/// The review view the UI pane is built on: source text + manifest
/// offsets, so the reviewer sees exactly what is pseudonymized and marks
/// the gaps. Trust level mirrors a full restore on the `ui` surface (the
/// loopback bind plus the bearer token; PRD ch. 6.3/7 - the human is the
/// authorized party). Entries deliberately never carry `original`: the
/// offsets point into the returned text and nothing else is duplicated.
async fn review(
    State(st): State<Shared>,
    Path(doc_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let record = st.pipeline.store.status(&doc_id)?;
    let raw = st
        .pipeline
        .store
        .read_raw(std::path::Path::new(&record.path))?;
    let version = st
        .pipeline
        .manifests
        .latest_version(&st.pipeline.session, &doc_id)?
        .ok_or_else(|| HavenError::NotFound(doc_id.clone()))?;
    let manifest = st
        .pipeline
        .manifests
        .load(&st.pipeline.session, &doc_id, version)?;
    let entries: Vec<Value> = manifest
        .entries
        .iter()
        .map(|e| {
            json!({
                "placeholder": e.placeholder,
                "kind": e.kind.label(),
                "start": e.start,
                "end": e.end,
                "recognizer": e.recognizer,
            })
        })
        .collect();
    Ok(Json(json!({
        "doc_id": doc_id,
        "version": version,
        "engine": raw.engine,
        "raw_text": raw.text,
        "entries": entries,
    })))
}

#[derive(Deserialize)]
struct AnnotateReq {
    doc_id: String,
    /// The literal PII text the reviewer marked in the editor.
    text: String,
    kind: String,
}

async fn annotate(
    State(st): State<Shared>,
    Json(req): Json<AnnotateReq>,
) -> Result<Json<Value>, ApiError> {
    let kind = EntityKind::parse(&req.kind)
        .ok_or_else(|| HavenError::Config(format!("unknown entity kind '{}'", req.kind)))?;
    let document = st.pipeline.annotate(&req.doc_id, &req.text, kind)?;
    Ok(Json(json!({ "document": document })))
}

#[derive(Deserialize)]
struct RestoreReq {
    doc_id: String,
    #[serde(default)]
    version: Option<u32>,
    placeholders: Vec<String>,
}

async fn restore(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<RestoreReq>,
) -> Result<Json<Value>, ApiError> {
    let surface = headers
        .get("x-haven-surface")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("agent");
    let mode = if surface == "ui" {
        st.config.policy.ui_restore
    } else {
        st.config.policy.agent_restore
    };
    match mode {
        RestoreMode::Deny => Err(HavenError::PolicyDenied(format!(
            "restore is denied for surface '{surface}' by policy"
        ))
        .into()),
        RestoreMode::Redacted => {
            // Return kinds only - enough for UI chips, no original values.
            let v = match req.version {
                Some(v) => v,
                None => st
                    .pipeline
                    .manifests
                    .latest_version(&st.pipeline.session, &req.doc_id)?
                    .ok_or_else(|| HavenError::NotFound(req.doc_id.clone()))?,
            };
            let manifest = st
                .pipeline
                .manifests
                .load(&st.pipeline.session, &req.doc_id, v)?;
            let kinds: HashMap<&str, String> = manifest
                .entries
                .iter()
                .filter(|e| req.placeholders.contains(&e.placeholder))
                .map(|e| (e.placeholder.as_str(), e.kind.label().to_string()))
                .collect();
            lock(&st.pipeline.audit).append(
                surface,
                "restore_redacted",
                Some(&req.doc_id),
                &json!({ "version": v, "count": kinds.len() }),
            )?;
            Ok(Json(json!({ "kinds": kinds })))
        }
        RestoreMode::Full => {
            let map = st
                .pipeline
                .restore(surface, &req.doc_id, req.version, &req.placeholders)?;
            Ok(Json(json!({ "restored": map })))
        }
    }
}

#[derive(Deserialize)]
struct AuditQuery {
    limit: Option<usize>,
}

async fn audit_tail(
    State(st): State<Shared>,
    Query(q): Query<AuditQuery>,
) -> Result<Json<Value>, ApiError> {
    let mut records: Vec<AuditRecord> = lock(&st.pipeline.audit).records()?;
    let limit = q.limit.unwrap_or(50).min(1000);
    let tail: Vec<AuditRecord> = if records.len() > limit {
        records.split_off(records.len() - limit)
    } else {
        records
    };
    Ok(Json(json!({ "records": tail })))
}

#[derive(Deserialize)]
struct SearchReq {
    query: String,
    #[serde(default = "default_search_k")]
    k: usize,
}

fn default_search_k() -> usize {
    5
}

/// Search the corpus through the configured reader (local Qwen GGUF index
/// by default, legacy xerj sidecar opt-in - PRD chapter 5.4). Queries stay
/// local (the gateway only logs their length, never their content); hits
/// carry placeholder-bearing snippets, so this route can never leak
/// originals to an agent.
async fn search(
    State(st): State<Shared>,
    Json(req): Json<SearchReq>,
) -> Result<Json<Value>, ApiError> {
    let results = st
        .search
        .search(&st.http, &st.config.search, &req.query, req.k)
        .await?;
    lock(&st.pipeline.audit).append(
        "user",
        "search",
        None,
        &json!({ "query_len": req.query.len(), "k": req.k }),
    )?;
    Ok(Json(results))
}

#[derive(Deserialize)]
struct AskReq {
    question: String,
    #[serde(default = "default_ask_k")]
    k: usize,
}

fn default_ask_k() -> usize {
    8
}

/// Ask the corpus a question - the Query-1 contract, HAVEN-side (ADR-10).
/// Top-k clean facts come from the configured reader (numbered `[F1]..[Fn]`
/// like the blog's record listing); a local Qwen GGUF chat endpoint
/// (`search.answers_url`) answers ONLY from them or abstains. Every
/// failure degrades to `UNKNOWN` - never an error page, never a guess,
/// never an egress. Audit stores the question length only.
async fn ask(State(st): State<Shared>, Json(req): Json<AskReq>) -> Result<Json<Value>, ApiError> {
    let (facts, retrieval_note) = match st
        .search
        .search(&st.http, &st.config.search, &req.question, req.k)
        .await
    {
        Ok(v) => (facts_from_hits(&v, req.k), None),
        Err(e) => (Vec::new(), Some(format!("retrieval unavailable: {e}"))),
    };
    let answer =
        haven_pipeline::facts::answer(&st.http, &st.config.search, &req.question, &facts).await;
    let reason = answer.reason.or(retrieval_note);
    lock(&st.pipeline.audit).append(
        "user",
        "ask",
        None,
        &json!({
            "question_len": req.question.len(),
            "k": req.k,
            "facts": facts.len(),
            "status": answer.status.as_str(),
        }),
    )?;
    Ok(Json(json!({
        "question": req.question,
        "status": answer.status,
        "answer": answer.answer,
        "reason": reason,
        "reader": if st.config.search.answers_url.is_some() { "local-qwen-gguf" } else { "none" },
        "evidence": facts,
    })))
}

/// Turns reader hits (backend-agnostic `{"hits": [{doc_id, score,
/// snippet}]}`) into ledger-shaped facts: fact ids stay traceable to the
/// indexed passage (`{doc}__p{n}`), text is the clean snippet.
fn facts_from_hits(v: &Value, k: usize) -> Vec<haven_pipeline::facts::Fact> {
    let hits = v
        .get("hits")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    hits.into_iter()
        .take(k)
        .filter_map(|h| {
            let id = h.get("doc_id").and_then(Value::as_str)?.to_string();
            let text = h.get("snippet").and_then(Value::as_str)?.to_string();
            Some(haven_pipeline::facts::Fact {
                fact_id: id.clone(),
                subject_id: id.clone(),
                kind: "text".to_string(),
                text,
                source: id,
            })
        })
        .collect()
}

#[derive(Deserialize)]
struct FactsQuery {
    offset: Option<usize>,
    limit: Option<usize>,
}

/// Paged listing of the fact ledger (clean text only). Lets an agent
/// inspect exactly what the ask path may quote - the `_facts` visibility
/// the Query-1 blog describes, minus the proprietary model.
async fn list_facts(
    State(st): State<Shared>,
    Query(q): Query<FactsQuery>,
) -> Result<Json<Value>, ApiError> {
    let (total, facts) = st
        .pipeline
        .facts
        .list(q.offset.unwrap_or(0), q.limit.unwrap_or(100));
    lock(&st.pipeline.audit).append(
        "user",
        "facts_list",
        None,
        &json!({ "total": total, "offset": q.offset.unwrap_or(0), "limit": q.limit.unwrap_or(100) }),
    )?;
    Ok(Json(json!({ "total": total, "facts": facts })))
}
