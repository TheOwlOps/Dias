//! Combo system — 9Router-style model fallback chains.
//!
//! A **combo** is a named list of `provider/model` pairs tried in order.
//! When one fails (or returns empty content), the next is tried automatically.
//!
//! Example: combo `antigra` = `["custom/antigra", "antigravity/gemini-3.8-flash"]`
//!
//! Mechanisms copied from 9Router (`open-sse/services/combo.js`):
//! - **Sequential fallback**: try each model in order, return first success.
//! - **Zero-content detection**: HTTP 200 with empty/zero usable content
//!   triggers fallback (not treated as success).
//! - **Rotation**: optional round-robin across combo members.
//! - **Capability auto-switch**: models with required capabilities (vision,
//!   etc.) float to the front.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

/// One member of a combo.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComboMember {
    /// Provider id, e.g. `"custom"`, `"antigravity"`.
    pub provider_id: String,
    /// Model name, e.g. `"antigra"`, `"gemini-3.8-flash"`.
    pub model: String,
}

impl ComboMember {
    pub fn new(provider_id: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            model: model.into(),
        }
    }

    /// Parse `"provider/model"` format.
    pub fn parse(s: &str) -> Option<Self> {
        let (p, m) = s.split_once('/')?;
        if p.is_empty() || m.is_empty() {
            return None;
        }
        Some(Self::new(p, m))
    }
}

/// A named combo with fallback members.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Combo {
    pub name: String,
    pub members: Vec<ComboMember>,
    /// Rotation strategy: "none" | "round_robin".
    #[serde(default = "default_strategy")]
    pub strategy: String,
}

fn default_strategy() -> String {
    "none".to_string()
}

/// Rotation state (per-combo round-robin index).
static ROTATION: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();

fn rotation() -> &'static Mutex<HashMap<String, usize>> {
    ROTATION.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Get combo members in execution order (applies rotation strategy).
pub fn ordered_members(combo: &Combo) -> Vec<ComboMember> {
    if combo.strategy == "round_robin" && combo.members.len() > 1 {
        let mut rot = rotation().lock().unwrap();
        let idx = rot.entry(combo.name.clone()).or_insert(0);
        let start = *idx % combo.members.len();
        *idx = (*idx + 1) % combo.members.len();
        let mut ordered = combo.members.clone();
        ordered.rotate_left(start);
        ordered
    } else {
        combo.members.clone()
    }
}

/// Reset rotation for a combo.
pub fn reset_rotation(combo_name: &str) {
    if let Ok(mut rot) = rotation().lock() {
        rot.remove(combo_name);
    }
}

/// True if a response body has zero usable content (triggers fallback).
/// Mirrors 9Router's `isZeroContentResponse`.
pub fn is_zero_content(body: &serde_json::Value) -> bool {
    // OpenAI format
    if let Some(choices) = body.get("choices").and_then(|c| c.as_array()) {
        if choices.is_empty() {
            return true;
        }
        let empty = choices.iter().all(|ch| {
            let msg = &ch["message"];
            let content = msg.get("content");
            let tool_calls = msg.get("tool_calls");
            let text_empty = content
                .map(|c| {
                    if let Some(s) = c.as_str() {
                        s.trim().is_empty()
                    } else if let Some(arr) = c.as_array() {
                        arr.is_empty()
                    } else {
                        c.is_null()
                    }
                })
                .unwrap_or(true);
            let no_tools = tool_calls
                .map(|t| t.as_array().map(|a| a.is_empty()).unwrap_or(true))
                .unwrap_or(true);
            text_empty && no_tools
        });
        if empty {
            return true;
        }
    }
    // Anthropic format
    if let Some(content) = body.get("content").and_then(|c| c.as_array()) {
        if content.is_empty() {
            return true;
        }
    }
    false
}

/// Detect required capabilities from a request body.
/// Currently: vision (image content), pdf.
pub fn detect_capabilities(messages: &serde_json::Value) -> Vec<String> {
    let mut caps = Vec::new();
    let text = messages.to_string().to_lowercase();
    // Heuristic: image_url or base64 image data in the payload.
    if text.contains("image_url") || text.contains("data:image/") {
        caps.push("vision".to_string());
    }
    if text.contains("data:application/pdf") {
        caps.push("pdf".to_string());
    }
    caps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_member() {
        let m = ComboMember::parse("custom/antigra").unwrap();
        assert_eq!(m.provider_id, "custom");
        assert_eq!(m.model, "antigra");
        assert!(ComboMember::parse("no-slash").is_none());
    }

    #[test]
    fn zero_content_detection() {
        let empty = serde_json::json!({"choices": []});
        assert!(is_zero_content(&empty));
        let ok = serde_json::json!({
            "choices": [{"message": {"content": "hello"}}]
        });
        assert!(!is_zero_content(&ok));
    }

    #[test]
    fn round_robin_rotates() {
        let combo = Combo {
            name: "test-rr".to_string(),
            members: vec![
                ComboMember::new("a", "m1"),
                ComboMember::new("b", "m2"),
            ],
            strategy: "round_robin".to_string(),
        };
        reset_rotation("test-rr");
        let first = ordered_members(&combo);
        let second = ordered_members(&combo);
        assert_ne!(first[0].provider_id, second[0].provider_id);
    }
}

// ---------------------------------------------------------------------------
// Persistence — $BOOM_HOME/combos.json
//
// File/API shape uses string members ("provider/model") for humans:
//   { "combos": [ { "name": "antigra",
//                   "members": ["custom/antigra", "gemini-oauth/gemini-3.8-flash"],
//                   "strategy": "fallback" } ] }
// A combo is USED by naming it as the model (the provider's saved model
// or a bot's model) — same convention as 9Router.
// ---------------------------------------------------------------------------

/// Combo definition as stored in combos.json / exchanged over the API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComboDef {
    pub name: String,
    /// `"provider/model"` strings, in fallback order.
    pub members: Vec<String>,
    /// "fallback" (sequential) | "round_robin". Empty = fallback.
    #[serde(default)]
    pub strategy: String,
}

impl ComboDef {
    /// Convert to a runtime [`Combo`]; `None` when any member string is
    /// not `"provider/model"` or the list is empty.
    pub fn to_combo(&self) -> Option<Combo> {
        let members: Option<Vec<ComboMember>> =
            self.members.iter().map(|m| ComboMember::parse(m)).collect();
        let members = members?;
        if members.is_empty() || self.name.trim().is_empty() {
            return None;
        }
        Some(Combo {
            name: self.name.clone(),
            members,
            strategy: if self.strategy.trim().is_empty() {
                "fallback".to_string()
            } else {
                self.strategy.clone()
            },
        })
    }
}

/// Path of the combos file.
pub fn combos_path() -> std::path::PathBuf {
    crate::server::state::boom_home_dir().join("combos.json")
}

/// All combo definitions from combos.json (empty when missing/invalid).
pub fn load_combo_defs() -> Vec<ComboDef> {
    load_combo_defs_from(&combos_path())
}

/// Load combo definitions from an explicit path (tests).
pub fn load_combo_defs_from(path: &std::path::Path) -> Vec<ComboDef> {
    let raw = match std::fs::read_to_string(path) {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    let doc: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    doc.get("combos")
        .and_then(|c| serde_json::from_value(c.clone()).ok())
        .unwrap_or_default()
}

/// Persist combo definitions to combos.json (0600 on unix).
pub fn save_combo_defs(defs: &[ComboDef]) -> std::io::Result<()> {
    save_combo_defs_to(&combos_path(), defs)
}

/// Persist combo definitions to an explicit path (tests).
pub fn save_combo_defs_to(path: &std::path::Path, defs: &[ComboDef]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let doc = serde_json::json!({ "combos": defs });
    let data = serde_json::to_string_pretty(&doc).unwrap_or_default();
    std::fs::write(path, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Find a combo by name (the model string used for a turn).
pub fn find_combo(name: &str) -> Option<Combo> {
    load_combo_defs()
        .iter()
        .find(|d| d.name == name)
        .and_then(|d| d.to_combo())
}

#[cfg(test)]
mod combo_def_tests {
    use super::*;

    #[test]
    fn def_round_trips_through_json_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("combos.json");
        let defs = vec![ComboDef {
            name: "antigra".to_string(),
            members: vec![
                "custom/antigra".to_string(),
                "gemini-oauth/gemini-3.8-flash".to_string(),
            ],
            strategy: "fallback".to_string(),
        }];
        save_combo_defs_to(&path, &defs).unwrap();
        let loaded = load_combo_defs_from(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "antigra");
        let combo = loaded[0].to_combo().expect("valid def converts");
        assert_eq!(combo.members.len(), 2);
        assert_eq!(combo.members[1].provider_id, "gemini-oauth");
    }

    #[test]
    fn def_with_bad_member_is_rejected() {
        let def = ComboDef {
            name: "bad".to_string(),
            members: vec!["no-slash-here".to_string()],
            strategy: String::new(),
        };
        assert!(def.to_combo().is_none());
    }

    #[test]
    fn missing_file_loads_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_combo_defs_from(&dir.path().join("nope.json")).is_empty());
    }
}
