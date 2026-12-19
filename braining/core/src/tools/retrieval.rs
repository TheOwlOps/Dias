//! Per-turn retrieval collector — the sources a chat turn actually
//! retrieved, for the `sources` / `retrieval` fields on
//! `POST /api/chat` responses.
//!
//! Same pattern as [`super::plan::PLAN_CONTEXT`]: the chat route
//! installs a fresh [`RetrievalCollector`] as the
//! [`RETRIEVAL_CONTEXT`] task-local around `run_turn`, and the web
//! tools (`web_search`, `web_fetch`, `deep_research`) record into it
//! ONLY when it is present. Outside a chat turn (tests, MCP, channel
//! or group turns — none of which set the collector) the tools
//! behave exactly as before and nothing is recorded.
//!
//! Honesty rules: entries come exclusively from the tools' actual
//! result values (search hits' title+url, a fetched page's final URL
//! + title, deep_research's digested sources). Nothing is ever
//! parsed out of the model's reply text. Counts are executions the
//! tools actually performed: one `web_search` execution = 1 searched
//! (however many hits), one `web_fetch` execution = 1 fetched,
//! `deep_research` contributes the sub-queries it reports searching
//! and the sources it reports reading. An execution served from a
//! tool's own result cache still counts — it is the execution that
//! produced the sources shown — so consumers must not label these
//! counts as live network requests.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

/// Hard cap on the sources list handed to the client.
pub const MAX_SOURCES: usize = 20;

/// One retrieved source: a search hit or a fetched/read page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub title: String,
    pub url: String,
}

/// The collected state of one turn's retrieval, ready to serialize
/// into the chat response (`sources` + `retrieval` fields).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetrievalSnapshot {
    pub sources: Vec<Source>,
    pub searched: usize,
    pub fetched: usize,
}

impl RetrievalSnapshot {
    /// `{title, url}` array in first-seen order.
    pub fn sources_json(&self) -> Value {
        Value::Array(
            self.sources
                .iter()
                .map(|s| json!({ "title": s.title, "url": s.url }))
                .collect(),
        )
    }

    /// `{"searched": N, "fetched": M}` execution counts.
    pub fn retrieval_json(&self) -> Value {
        json!({ "searched": self.searched, "fetched": self.fetched })
    }
}

#[derive(Default)]
struct CollectorState {
    sources: Vec<Source>,
    seen_urls: HashSet<String>,
    searched: usize,
    fetched: usize,
}

/// Shared per-turn collector. Behind an `Arc` + `Mutex` because tool
/// execution fans out across spawned tasks (parallel tool calls,
/// subagents) that all record into the SAME turn's collector — the
/// chat route re-scopes clones of this `Arc` across those spawn
/// boundaries (see `CapturedContexts` in the ReAct loop).
#[derive(Default)]
pub struct RetrievalCollector {
    state: Mutex<CollectorState>,
}

impl RetrievalCollector {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Add one source, deduped by exact URL, first-seen order, capped
    /// at [`MAX_SOURCES`]. Empty URLs are ignored.
    pub fn add_source(&self, title: &str, url: &str) {
        let url = url.trim();
        if url.is_empty() {
            return;
        }
        let Ok(mut st) = self.state.lock() else { return };
        if st.sources.len() >= MAX_SOURCES || !st.seen_urls.insert(url.to_string()) {
            return;
        }
        st.sources.push(Source {
            title: title.trim().to_string(),
            url: url.to_string(),
        });
    }

    /// Record `n` search executions (counts only; sources ride along
    /// separately via [`Self::add_source`]).
    pub fn add_searched(&self, n: usize) {
        if let Ok(mut st) = self.state.lock() {
            st.searched += n;
        }
    }

    /// Record `n` fetch executions.
    pub fn add_fetched(&self, n: usize) {
        if let Ok(mut st) = self.state.lock() {
            st.fetched += n;
        }
    }

    pub fn snapshot(&self) -> RetrievalSnapshot {
        let Ok(st) = self.state.lock() else {
            return RetrievalSnapshot::default();
        };
        RetrievalSnapshot {
            sources: st.sources.clone(),
            searched: st.searched,
            fetched: st.fetched,
        }
    }
}

tokio::task_local! {
    pub(crate) static OWNER_INPUT: String;
    /// Installed by the chat route for the duration of one turn.
    pub static RETRIEVAL_CONTEXT: Arc<RetrievalCollector>;
}

/// The current turn's collector, when one is installed.
pub fn current_collector() -> Option<Arc<RetrievalCollector>> {
    RETRIEVAL_CONTEXT.try_with(|c| c.clone()).ok()
}

/// Record one `web_search` execution from its actual result value:
/// searched += 1 and every hit in `results[]` becomes a source.
/// No-op outside a chat turn.
pub fn record_search_result(result: &Value) {
    let Some(collector) = current_collector() else {
        return;
    };
    collector.add_searched(1);
    if let Some(hits) = result.get("results").and_then(Value::as_array) {
        for hit in hits {
            let (Some(title), Some(url)) = (
                hit.get("title").and_then(Value::as_str),
                hit.get("url").and_then(Value::as_str),
            ) else {
                continue;
            };
            collector.add_source(title, url);
        }
    }
}

/// Record one `web_fetch` execution from its actual result value:
/// fetched += 1 and the fetched page becomes a source (final URL
/// when the fetch followed redirects / the browser fallback,
/// otherwise the requested URL; the page title when present, else
/// the URL itself so the entry is never title-less). No-op outside
/// a chat turn.
pub fn record_fetch_result(result: &Value) {
    let Some(collector) = current_collector() else {
        return;
    };
    collector.add_fetched(1);
    let url = result
        .get("final_url")
        .and_then(Value::as_str)
        .filter(|u| !u.trim().is_empty())
        .or_else(|| result.get("url").and_then(Value::as_str))
        .unwrap_or("");
    if url.trim().is_empty() {
        return;
    }
    let title = result
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or(url);
    collector.add_source(title, url);
}

/// Record one `deep_research` execution from what it actually
/// reports: `searched` searches (its sub-queries, gap round
/// included) and `sources.len()` fetches (the sources it read and
/// digested), each of which also becomes a source entry. No-op
/// outside a chat turn.
pub fn record_research(searched: usize, sources: &[(String, String)]) {
    let Some(collector) = current_collector() else {
        return;
    };
    collector.add_searched(searched);
    collector.add_fetched(sources.len());
    for (title, url) in sources {
        collector.add_source(title, url);
    }
}

/// No extra model call. A matching number is not proof of its meaning; flag gaps,
/// never add a "verified" badge. Only this turn's data counts.
pub(crate) fn flag_gaps(
    reply: &mut String,
    query: &str,
    local: &str,
    steps: &[crate::harness::types::ReactStep],
    live: bool,
) {
    use crate::harness::react::{answer_labels_unverified, is_source_read_tool};
    if reply.is_empty() || (!live && !reply.contains("```mermaid")) {
        return;
    }
    let mut missing = std::collections::HashSet::new();
    for block in reply.split("```").skip(1).step_by(2) {
        let Some(diagram) = block.strip_prefix("mermaid") else { continue };
        let chart = diagram.trim_start();
        for line in chart.lines().map(str::trim) {
            if chart.starts_with("xychart") && (line.starts_with("bar") || line.starts_with("line")) {
                if let Some((_, values)) = line.split_once('[') {
                    missing.extend(values.trim_end_matches(']').split(',').map(str::trim));
                }
            } else if chart.starts_with("pie") && line.starts_with('"') {
                if let Some((_, value)) = line.rsplit_once(':') {
                    missing.insert(value.trim());
                }
            }
        }
    }
    let mut read = local.starts_with("Local excerpts");
    fn numbers(text: &str) -> impl Iterator<Item = &str> {
        text.split(|c: char| !c.is_ascii_digit() && c != '.' && c != '-')
            .map(|s| s.trim_end_matches('.')).filter(|s| !s.is_empty())
    }
    if !missing.is_empty() {
        for value in numbers(query).chain(numbers(local)) { missing.remove(value); }
    }
    for step in steps {
        let (Some(call), Some(data)) = (&step.action, &step.observation) else { continue };
        if (is_source_read_tool(&call.name) || call.name == "search_knowledge")
            && !data.is_empty() && !data.starts_with("Error") && !data.contains("\"ok\":false") {
            read = true;
            if !missing.is_empty() {
                for value in numbers(data) { missing.remove(value); }
            }
        }
    }
    if (!missing.is_empty() || (live && !read)) && !answer_labels_unverified(reply) {
        reply.push_str(if crate::server::language::detect_language(query).as_deref() == Some("vi") {
            "\n\n> Chưa kiểm chứng: chưa đủ nguồn để đối chiếu toàn bộ dữ liệu."
        } else {
            "\n\n> Unverified: insufficient source data to cross-check the full answer."
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charts_check_series_not_axis_ticks_or_substrings() {
        let mut reply = "```mermaid\nxychart-beta\ny-axis 0 --> 50\nbar [20,32,45]\n```".to_string();
        flag_gaps(&mut reply, "20 32", "45", &[], false);
        assert!(!reply.contains("Unverified"));
        flag_gaps(&mut reply, "20 32", "145", &[], false);
        assert!(reply.contains("Unverified"));
        let mut pie = "```mermaid\npie\n\"A\": 40\n```".to_string();
        flag_gaps(&mut pie, "chart", "", &[], false);
        assert!(pie.contains("Unverified"));
    }

    #[test]
    fn dedupes_by_url_first_seen_order() {
        let c = RetrievalCollector::new();
        c.add_source("First", "https://a.example/1");
        c.add_source("Other title, same URL", "https://a.example/1");
        c.add_source("Second", "https://b.example/2");
        let snap = c.snapshot();
        assert_eq!(snap.sources.len(), 2);
        assert_eq!(snap.sources[0].title, "First");
        assert_eq!(snap.sources[1].url, "https://b.example/2");
    }

    #[test]
    fn caps_at_max_sources() {
        let c = RetrievalCollector::new();
        for i in 0..(MAX_SOURCES + 5) {
            c.add_source(&format!("t{i}"), &format!("https://e.example/{i}"));
        }
        assert_eq!(c.snapshot().sources.len(), MAX_SOURCES);
    }

    #[test]
    fn empty_urls_ignored_and_counts_accumulate() {
        let c = RetrievalCollector::new();
        c.add_source("no url", "  ");
        c.add_searched(2);
        c.add_fetched(3);
        let snap = c.snapshot();
        assert!(snap.sources.is_empty());
        assert_eq!(snap.searched, 2);
        assert_eq!(snap.fetched, 3);
        assert_eq!(snap.retrieval_json(), json!({"searched": 2, "fetched": 3}));
    }

    #[tokio::test]
    async fn record_helpers_noop_without_context() {
        // Outside a turn nothing is recorded and nothing panics.
        record_search_result(&json!({"results": [{"title": "T", "url": "https://x.example/"}]}));
        record_fetch_result(&json!({"title": "T", "url": "https://x.example/"}));
        record_research(3, &[("T".to_string(), "https://x.example/".to_string())]);
        assert!(current_collector().is_none());
    }

    #[tokio::test]
    async fn record_helpers_feed_the_scoped_collector() {
        let c = RetrievalCollector::new();
        let snap = RETRIEVAL_CONTEXT
            .scope(c.clone(), async {
                record_search_result(&json!({
                    "results": [
                        {"title": "Hit A", "url": "https://a.example/"},
                        {"title": "Hit B", "url": "https://b.example/"},
                        {"title": "missing url"},
                    ]
                }));
                record_fetch_result(&json!({
                    "title": "Page",
                    "url": "https://a.example/",
                    "final_url": "https://a.example/landing",
                }));
                record_research(4, &[("Doc".to_string(), "https://doc.example/".to_string())]);
                c.snapshot()
            })
            .await;
        assert_eq!(snap.searched, 1 + 4);
        assert_eq!(snap.fetched, 1 + 1);
        // Search hits first, then the fetch's FINAL url, then research.
        let urls: Vec<&str> = snap.sources.iter().map(|s| s.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://a.example/",
                "https://b.example/",
                "https://a.example/landing",
                "https://doc.example/",
            ]
        );
        assert_eq!(snap.sources[2].title, "Page");
    }
}
