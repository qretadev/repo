//! Ranked code search (Phase 3).
//!
//! Inspired by [shebe](https://gitlab.com/shebe-oss/shebe) (BM25 ranking) and
//! [minni](https://codeberg.org/drangus/minni) (code-aware tokenization), built
//! natively on Tantivy. Public surface: [`index::build`] / [`index::is_stale`]
//! / [`index::search`].
//!
//! Pipeline: [`discovery::source_files`] (ignore-respecting walk) →
//! definition-aligned chunks ([`chunker::chunks_for`]) → expand identifiers
//! into sub-tokens ([`tokenizer`]) → Tantivy BM25 index → ranked query with
//! lang/path clauses baked into the query. Indexing is incremental: the
//! manifest's mtime map is diffed and only the delta is re-chunked.

pub mod chunker;
pub mod discovery;
pub mod index;
pub mod tokenizer;
pub mod trace;

use std::path::Path;

use anyhow::Result;

use crate::observe;
pub use trace::SearchTrace;

/// One executed query: hits plus its instrumentation trace.
pub struct QueryOutcome {
    pub hits: Vec<index::Hit>,
    pub trace: SearchTrace,
}

/// Everything a query needs beyond settings — who asked and with what filters.
pub struct QueryRequest<'a> {
    pub root: &'a Path,
    pub query: &'a str,
    pub limit: usize,
    pub lang: Option<&'a str>,
    pub path_filter: Option<&'a str>,
    /// Marker for the telemetry event: "cli", "mcp", or "eval".
    pub source: &'a str,
}

/// Run a BM25 query, record a telemetry event, and return hits + trace. The
/// single entry point shared by the CLI `search` command and `repo eval`.
pub fn run_query(req: QueryRequest<'_>) -> Result<QueryOutcome> {
    let QueryRequest {
        root,
        query,
        limit,
        lang,
        path_filter,
        source,
    } = req;
    let t0 = std::time::Instant::now();
    let result = index::search(root, query, limit, lang, path_filter);
    let bm25_ms = t0.elapsed().as_millis() as u64;

    match result {
        Ok(hits) => {
            let trace = SearchTrace {
                mode: "bm25",
                total_ms: Some(t0.elapsed().as_millis() as u64),
                bm25_ms: Some(bm25_ms),
                bm25_candidates: Some(hits.len()),
            };
            observe::append_event(
                root,
                "search",
                serde_json::json!({
                    "source": source,
                    "mode": trace.mode,
                    "query": query,
                    "limit": limit,
                    "lang": lang,
                    "path": path_filter,
                    "total_ms": trace.total_ms,
                    "bm25_ms": trace.bm25_ms,
                    "bm25_candidates": trace.bm25_candidates,
                    "results": hits.len(),
                    "top_score": hits.first().map(|h| h.score),
                }),
            );
            Ok(QueryOutcome { hits, trace })
        }
        Err(e) => {
            observe::append_event(
                root,
                "search",
                serde_json::json!({
                    "source": source,
                    "mode": "bm25",
                    "query": query,
                    "limit": limit,
                    "lang": lang,
                    "path": path_filter,
                    "error": format!("{e:#}"),
                }),
            );
            Err(e)
        }
    }
}
