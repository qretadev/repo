//! Per-query instrumentation: stage timings and candidate counts.
//!
//! Surfaced three ways: `repo search -v` prints it, every query appends it to
//! the metrics log (see [`crate::observe`]), and eval reports aggregate it.

use serde::Serialize;

#[derive(Debug, Clone, Default, Serialize)]
pub struct SearchTrace {
    /// Which pipeline produced the hits. Always `"bm25"`; kept so telemetry
    /// stays groupable against logs written before the pipeline was reduced.
    pub mode: &'static str,
    /// Whole query, end to end.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_ms: Option<u64>,
    /// The Tantivy query itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bm25_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bm25_candidates: Option<usize>,
}

impl SearchTrace {
    /// One-line human summary (`repo search -v`, debugging).
    pub fn summary(&self) -> String {
        let mut s = format!(
            "{} in {}ms: bm25 {}ms",
            self.mode,
            self.total_ms.unwrap_or(0),
            self.bm25_ms.unwrap_or(0)
        );
        if let Some(n) = self.bm25_candidates {
            s.push_str(&format!("; {n} candidates"));
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_reports_stage_and_candidates() {
        let t = SearchTrace {
            mode: "bm25",
            total_ms: Some(12),
            bm25_ms: Some(9),
            bm25_candidates: Some(7),
        };
        assert_eq!(t.summary(), "bm25 in 12ms: bm25 9ms; 7 candidates");
    }
}
