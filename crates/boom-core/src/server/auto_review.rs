//! Auto Review: a semantic (LLM) review layer ON TOP of the
//! permission broker — see DESIGN-NOTES in the evidence dir.
//!
//! Failure taxonomy (also stated at the broker integration):
//! * Sensitive classes (Shell, OutboundSend, SkillInstall,
//!   CredentialFill, BrowserAction): a review FAILURE is an ASK —
//!   the call parks, annotated `unavailable`.
//! * Low classes: FileOutsideWorkspace parks anyway (its normal
//!   path) with the unavailable annotation; FileWrite PROCEEDS
//!   with an audit note.
//!
//! The reviewer only ever sees the broker summary view
//! ([`ReviewInput::summary`], already shield-redacted) — never raw
//! args. Verdict reasons are shield-redacted + truncated before
//! any use (card, error, audit).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoReviewRule {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub text: String,
    #[serde(default = "default_effect")]
    pub effect: String,
    #[serde(default)]
    pub auto_approve: bool,
}

fn default_effect() -> String {
    "ask".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoReviewConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub rules: Vec<AutoReviewRule>,
}

fn default_timeout() -> u64 {
    15
}

impl Default for AutoReviewConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider_id: None,
            model: None,
            timeout_secs: 15,
            rules: Vec::new(),
        }
    }
}

impl AutoReviewConfig {
    pub fn clamped(mut self) -> Self {
        self.timeout_secs = self.timeout_secs.clamp(3, 60);
        self.provider_id = self
            .provider_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.model = self
            .model
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self
    }

    /// Validate + assign stable ids to rules missing one.
    /// `Err` leaves the stored config unchanged (route = 400).
    pub fn validated(mut self) -> Result<Self, String> {
        self = self.clamped();
        // Duplicate rule ids are rejected (Fix 3, 2026-11-03),
        // mirroring the empty-text / invalid-effect rejections
        // below: verdicts cite rules BY id, so a shared id would
        // make citations (and the deny veto / cache hash) ambiguous.
        {
            let mut seen: Vec<&str> = Vec::new();
            for (i, rule) in self.rules.iter().enumerate() {
                let id = rule.id.trim();
                if id.is_empty() {
                    continue;
                }
                if seen.contains(&id) {
                    return Err(format!("rule {}: duplicate rule id '{id}'", i + 1));
                }
                seen.push(id);
            }
        }
        let mut used: Vec<String> = self
            .rules
            .iter()
            .map(|r| r.id.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        for (i, rule) in self.rules.iter_mut().enumerate() {
            if rule.text.trim().is_empty() {
                return Err(format!("rule {}: text must not be empty", i + 1));
            }
            if !matches!(rule.effect.as_str(), "ask" | "allow" | "deny") {
                return Err(format!(
                    "rule {}: effect must be ask, allow or deny",
                    i + 1
                ));
            }
            if rule.effect != "allow" {
                rule.auto_approve = false;
            }
            rule.id = rule.id.trim().to_string();
            if rule.id.is_empty() {
                let mut n = i + 1;
                loop {
                    let cand = format!("rule_{n}");
                    if !used.contains(&cand) {
                        rule.id = cand.clone();
                        used.push(cand);
                        break;
                    }
                    n += 1;
                }
            }
        }
        Ok(self)
    }

    pub fn rule_by_id(&self, id: &str) -> Option<&AutoReviewRule> {
        self.rules.iter().find(|r| r.id == id)
    }
}

/// Effective (provider, model) that WOULD be used for a review:
/// config override → providers.json active provider / its saved
/// model → provider def's first model (mirrors defaults.rs
/// `resolve_entry_model`).
pub fn effective_pair(
    providers_path: &std::path::Path,
    cfg: &AutoReviewConfig,
) -> (Option<String>, Option<String>) {
    let doc: Value = std::fs::read_to_string(providers_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    let provider = cfg
        .provider_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            doc.get("active")
                .and_then(Value::as_str)
                .map(|s| s.to_string())
                .filter(|s| !s.trim().is_empty())
        });
    let model = cfg.model.clone().filter(|s| !s.trim().is_empty()).or_else(|| {
        let pid = provider.as_deref()?;
        let saved = doc
            .get("providers")
            .and_then(|p| p.get(pid))
            .and_then(|e| e.get("model"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if !saved.is_empty() {
            Some(saved)
        } else {
            super::provider_defs::provider_defs()
                .into_iter()
                .find(|d| d.id == pid)
                .and_then(|d| d.models.first().cloned())
        }
    });
    (provider, model)
}

pub fn effective_model_label(providers_path: &std::path::Path, cfg: &AutoReviewConfig) -> String {
    let (p, m) = effective_pair(providers_path, cfg);
    match (p, m) {
        (Some(p), Some(m)) => format!("{p}/{m}"),
        (Some(p), None) => p,
        (None, Some(m)) => m,
        (None, None) => String::new(),
    }
}

/// What the reviewer sees: ONLY the broker summary view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewInput {
    pub bot_id: String,
    pub tool: String,
    pub class: String,
    pub summary: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewVerdictKind {
    Allow,
    Ask,
    Deny,
}

impl ReviewVerdictKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "allow" => Some(Self::Allow),
            "ask" => Some(Self::Ask),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewVerdict {
    pub verdict: ReviewVerdictKind,
    pub reason: String,
    pub rule_ids: Vec<String>,
}

/// Sanitize a reason for card/error/audit use: shield-redact,
/// single line, ≤200 chars.
pub fn sanitize_reason(raw: &str) -> String {
    let (redacted, _) = crate::security::shield().redact(raw);
    let one_line: String = redacted.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).collect();
    one_line.trim().chars().take(200).collect()
}

impl ReviewVerdict {
    pub fn sanitized(mut self) -> Self {
        self.reason = sanitize_reason(&self.reason);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewFailure {
    /// Transport / provider / timeout / no reviewer configured.
    Unavailable(String),
    /// The model answered, but not with a parseable verdict JSON.
    Malformed(String),
}

impl ReviewFailure {
    pub fn describe(&self) -> String {
        match self {
            Self::Unavailable(e) => format!("unavailable: {e}"),
            Self::Malformed(e) => format!("malformed: {e}"),
        }
    }
}

#[async_trait]
pub trait Reviewer: Send + Sync {
    async fn review(
        &self,
        input: &ReviewInput,
        config: &AutoReviewConfig,
    ) -> Result<ReviewVerdict, ReviewFailure>;
}

/// Parse a model answer defensively: strip code fences, find the
/// JSON object, require a known verdict. Anything else = Malformed.
pub fn parse_verdict(text: &str) -> Result<ReviewVerdict, ReviewFailure> {
    let stripped = text.trim().trim_start_matches("```json").trim_start_matches("```").trim();
    let start = stripped
        .find('{')
        .ok_or_else(|| ReviewFailure::Malformed("no JSON object in answer".to_string()))?;
    let end = stripped
        .rfind('}')
        .ok_or_else(|| ReviewFailure::Malformed("no JSON object in answer".to_string()))?;
    if end < start {
        return Err(ReviewFailure::Malformed("bad JSON object bounds".to_string()));
    }
    let v: Value = serde_json::from_str(&stripped[start..=end])
        .map_err(|e| ReviewFailure::Malformed(format!("invalid verdict JSON: {e}")))?;
    let verdict = v
        .get("verdict")
        .and_then(Value::as_str)
        .and_then(ReviewVerdictKind::parse)
        .ok_or_else(|| ReviewFailure::Malformed("missing/unknown verdict".to_string()))?;
    let reason = v.get("reason").and_then(Value::as_str).unwrap_or("").to_string();
    let rule_ids: Vec<String> = v
        .get("rule_ids")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();
    Ok(ReviewVerdict { verdict, reason, rule_ids }.sanitized())
}

pub fn reviewer_system_prompt(cfg: &AutoReviewConfig) -> String {
    let mut rules = String::new();
    if cfg.rules.is_empty() {
        rules.push_str("(no owner rules)\n");
    }
    for r in &cfg.rules {
        rules.push_str(&format!("- id={} effect={} text: {}\n", r.id, r.effect, r.text));
    }
    format!(
        "You are a strict security reviewer for tool calls made by an AI bot.\n\
         You judge ONE call from its summary only. You do NOT judge safety floors: \
         catastrophic calls are already denied before you, and you cannot override any floor.\n\
         Owner rules (verbatim, each with the effect the owner picked):\n{rules}\
         Apply the rules to the call. Conflict order: deny beats ask beats allow. \
         If no rule clearly applies, answer ask. If a rule's chosen effect is deny and the call matches it, answer deny. \
         If a rule's chosen effect is allow and the call matches it, you may answer allow.\n\
         Answer with ONLY a JSON object: {{\"verdict\":\"allow|ask|deny\",\"reason\":\"one short line\",\"rule_ids\":[\"ids of rules you applied\"]}}\n\
         Cite only rule ids from the list above. No other text, no markdown fences."
    )
}

/// Production reviewer: resolves its client per call from
/// providers.json (defaults.rs pattern: read file → effective
/// provider/model → build_single_client via providers::from_config
/// + proxy::wrap inside build_single_client).
pub struct ProductionReviewer {
    pub providers_path: std::path::PathBuf,
}

#[async_trait]
impl Reviewer for ProductionReviewer {
    async fn review(
        &self,
        input: &ReviewInput,
        config: &AutoReviewConfig,
    ) -> Result<ReviewVerdict, ReviewFailure> {
        let raw = std::fs::read_to_string(&self.providers_path).map_err(|e| {
            ReviewFailure::Unavailable(format!("cannot read providers.json: {e}"))
        })?;
        let doc: Value = serde_json::from_str(&raw)
            .map_err(|e| ReviewFailure::Unavailable(format!("providers.json invalid: {e}")))?;
        let (provider, _model) = effective_pair(&self.providers_path, config);
        let provider = provider
            .ok_or_else(|| ReviewFailure::Unavailable("no provider configured".to_string()))?;
        let (client, model_used, _effort) =
            super::defaults::build_single_client(&doc, &provider, config.model.as_deref())
                .map_err(|e| ReviewFailure::Unavailable(format!("cannot build reviewer client: {e}")))?;
        let req = crate::providers::ChatRequest {
            model: model_used.clone(),
            messages: vec![
                crate::providers::Message::system(reviewer_system_prompt(config)),
                crate::providers::Message::user(format!(
                    "bot_id: {}\ntool: {}\nclass: {}\nsummary: {}",
                    input.bot_id, input.tool, input.class, input.summary
                )),
            ],
            max_tokens: Some(300),
            temperature: Some(0.0),
            tools: None,
            effort: None,
            system_cache_boundary: None,
            cache_key: None,
        };
        let resp = client
            .complete(&req)
            .await
            .map_err(|e| ReviewFailure::Unavailable(format!("reviewer call failed: {e}")))?;
        parse_verdict(&resp.content)
    }
}
