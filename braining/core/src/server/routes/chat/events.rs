use super::*;

/// Turn a raw harness failure into a user-friendly message.
///
/// The raw `TurnError::Failed` string is technical (e.g. "LLM API error
/// (HTTP 401): ...") — this maps common cases to actionable guidance while
/// keeping the technical detail as a suffix for debugging. Never includes
/// secrets: provider error messages are already sanitized at construction
/// (see `ProviderError` docs).
pub(crate) fn friendly_turn_error(raw: &str) -> String {
    let lower = raw.to_lowercase();
    // Truncate the raw technical detail so the response stays readable.
    let detail: String = raw.chars().take(300).collect();
    if lower.contains("valid license") || lower.contains("license of this product") {
        // Google Code Assist (gemini-oauth) refuses accounts without a
        // paid license — a licensing wall, not a Dias bug. Say so
        // plainly and point at the providers that do work.
        "Tài khoản Google này không có license Gemini Code Assist — Google đã ngừng gói miễn phí cho cá nhân nên provider Gemini (Google OAuth) không chat được. Đổi Active provider sang Antigravity hoặc Custom trong Settings → Providers.".to_string()
    } else if lower.contains("401") || lower.contains("unauthorized") || lower.contains("invalid api key") || lower.contains("incorrect api key") {
        format!("LLM API key không đúng hoặc hết hạn. Kiểm tra lại trong Settings → Providers. Chi tiết: {detail}")
    } else if lower.contains("404") || lower.contains("model_not_found") || lower.contains("does not exist") {
        format!("Model không tồn tại. Kiểm tra tên model trong Settings → Providers. Chi tiết: {detail}")
    } else if lower.contains("429") || lower.contains("rate limit") || lower.contains("too many requests") {
        format!("Bị giới hạn tốc độ (rate limit). Đợi một lúc rồi thử lại. Chi tiết: {detail}")
    } else if lower.contains("timed out") || lower.contains("timeout") {
        format!("LLM quá lâu không trả lời (timeout). Thử lại. Chi tiết: {detail}")
    } else if lower.contains("connection") || lower.contains("dns") || lower.contains("network") {
        format!("Lỗi kết nối tới LLM provider. Kiểm tra mạng. Chi tiết: {detail}")
    } else if lower.contains("missing api key") {
        format!("Thiếu API key. Cấu hình trong Settings → Providers. Chi tiết: {detail}")
    } else if lower.contains("llm provider unavailable") {
        format!("Không gọi được LLM provider — kiểm tra cấu hình trong Settings → Providers. Chi tiết: {detail}")
    } else {
        format!("Chat thất bại. Chi tiết: {detail}")
    }
}

/// User-facing message for a turn that failed with a STRUCTURED
/// provider error. The kind was classified once at the wiring seam;
/// kinds with precise guidance render it here, everything else
/// delegates to the string-based [`friendly_turn_error`].
pub(crate) fn friendly_llm_turn_error(
    raw: &str,
    err: &crate::harness::types::LlmError,
) -> String {
    use crate::harness::types::LlmErrorKind;
    let detail: String = raw.chars().take(300).collect();
    let provider = err.provider.as_deref().unwrap_or("provider");
    match err.kind {
        LlmErrorKind::AuthDead => format!(
            "Tài khoản {provider} này đã bị nhà cung cấp vô hiệu hoá dịch vụ (HTTP 403) — \
             gọi lại bao nhiêu lần cũng không được. Đổi provider hoặc đăng nhập tài khoản \
             khác trong Settings → Providers. Chi tiết: {detail}"
        ),
        LlmErrorKind::QuotaExhausted | LlmErrorKind::RateLimited => {
            let reset_note = match err.quota_reset_at {
                Some(ts) => match chrono::DateTime::from_timestamp(ts, 0)
                    .map(|d| d.with_timezone(&chrono::Local))
                {
                    Some(dt) if dt.date_naive() == chrono::Local::now().date_naive() => {
                        format!(" Quota reset lúc {}.", dt.format("%H:%M"))
                    }
                    Some(dt) => format!(
                        " Quota reset lúc {}.",
                        dt.format("%H:%M ngày %d/%m")
                    ),
                    None => String::new(),
                },
                None => match err.retry_after {
                    Some(d) => format!(
                        " Thử lại sau khoảng {} giây.",
                        d.as_secs().max(1)
                    ),
                    None => String::new(),
                },
            };
            let what = if err.kind == LlmErrorKind::QuotaExhausted {
                "đã hết quota"
            } else {
                "đang bị giới hạn tốc độ (rate limit)"
            };
            format!("Provider {provider} {what}.{reset_note} Chi tiết: {detail}")
        }
        LlmErrorKind::ContextOverflow => format!(
            "Hội thoại đã quá dài so với ngữ cảnh của model — Dias đã tự nén một lần \
             mà vẫn tràn. Mở chat mới hoặc rút gọn yêu cầu rồi thử lại. Chi tiết: {detail}"
        ),
        _ => friendly_turn_error(raw),
    }
}

pub(super) fn sse_event(name: &str, payload: &Value) -> Event {
    Event::default()
        .event(name)
        .data(serde_json::to_string(payload).unwrap_or_default())
}

/// Build the `status` event payload for one turn phase: the raw
/// `phase`/`detail` (unchanged) plus a structured, SAFE summary —
/// `kind` (what sort of step this is) and, narrowly, `object` (the
/// host a search/fetch/browse step is aimed at). Safety rules:
/// `object` appears ONLY for search/fetch/browse kinds, ONLY when
/// the detail's argument summary is itself an http(s) URL, and is
/// ONLY the host — no port, path, query, userinfo, raw args, file
/// paths, prompts, or query text ever ride along.
pub(super) fn phase_payload(phase: &crate::harness::TurnPhase) -> Value {
    let mut payload = serde_json::Map::new();
    payload.insert("phase".to_string(), json!(phase.phase));
    if let Some(detail) = &phase.detail {
        payload.insert("detail".to_string(), json!(detail));
    }
    let kind = phase_kind(&phase.phase, phase.detail.as_deref());
    payload.insert("kind".to_string(), json!(kind));
    if let Some(object) = phase_object(kind, phase.detail.as_deref()) {
        payload.insert("object".to_string(), json!(object));
    }
    Value::Object(payload)
}

/// Phases that report a tool execution: the ReAct loop emits the
/// tool name at the head of the detail for these (`tool_call` and
/// its search-flavoured twin `searching` before execution,
/// `tool_result` after).
fn is_tool_phase(phase: &str) -> bool {
    matches!(phase, "tool_call" | "searching" | "tool_result")
}

/// The tool name at the head of a tool phase's detail: details are
/// `"{tool} · {arg summary}"`, `"{tool}"`, or `"{tool}:error"`
/// (`tool_result` failures).
fn phase_tool_name(detail: &str) -> &str {
    let head = detail.split(" \u{b7} ").next().unwrap_or(detail);
    head.split(':').next().unwrap_or(head).trim()
}

/// Classify a phase for the UI: web search-shaped tools are
/// `search`, `web_fetch` is `fetch`, `browser_*` tools are
/// `browse`, any other tool is `compute`, and non-tool phases are
/// `other`.
fn phase_kind(phase: &str, detail: Option<&str>) -> &'static str {
    if !is_tool_phase(phase) {
        return "other";
    }
    match detail.map(phase_tool_name).unwrap_or("") {
        "web_search" | "deep_research" | "github_trending" | "web_scrape" | "web_map"
        | "web_crawl" => "search",
        "web_fetch" => "fetch",
        tool if tool.starts_with("browser_") => "browse",
        _ => "compute",
    }
}

/// The detail's argument summary (the part after `"{tool} · "`),
/// when the detail carries one.
fn phase_arg_summary(detail: &str) -> Option<&str> {
    detail
        .split_once(" \u{b7} ")
        .map(|(_, s)| s.trim())
        .filter(|s| !s.is_empty())
}

/// Extract ONLY the host from a summary that is itself an http(s)
/// URL: scheme required; the authority is cut at path/query/
/// fragment; userinfo and port are stripped; IPv6 brackets are
/// unwrapped. Anything else (query text, a filesystem path, prose)
/// yields `None`.
fn url_host(summary: &str) -> Option<String> {
    let rest = summary
        .strip_prefix("http://")
        .or_else(|| summary.strip_prefix("https://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next()?,
        None => authority.split(':').next()?,
    };
    let host = host.trim().trim_end_matches('\u{2026}');
    if host.is_empty() || host.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    Some(host.to_lowercase())
}

/// The `object` for a status payload, under the safety rules on
/// [`phase_payload`]: search/fetch/browse kinds only, and only a
/// URL summary's host.
fn phase_object(kind: &str, detail: Option<&str>) -> Option<String> {
    if !matches!(kind, "search" | "fetch" | "browse") {
        return None;
    }
    url_host(phase_arg_summary(detail?)?)
}
