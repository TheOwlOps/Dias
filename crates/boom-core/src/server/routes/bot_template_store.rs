//! Local persistence for user-published bot templates + install counts.
//!
//! STARTING POINT — provided by the coordinator from the agreed contract.
//! You (be-model worker) own this file: extend it (locking + tests) and
//! commit your version on your branch.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::server::state::boom_home_dir;

/// Process-wide lock guarding load-modify-save cycles on the index
/// file (`add_user_template`, `bump_install`). Without it, two
/// concurrent requests could both load the same index, apply their
/// own change, and save — the second save silently losing the first
/// update. Read-only loads and plain saves do not need the lock.
static STORE_LOCK: Mutex<()> = Mutex::new(());

fn store_lock() -> std::sync::MutexGuard<'static, ()> {
    STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A bot template published by the user from one of their bots.
/// Carries ONLY the recipe: name, description, instructions, avatar,
/// tools and skill names. Never secrets, memory facts, files or
/// chat history — the publish handler builds it from a whitelist.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UserBotTemplate {
    pub key: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub avatar_variant: String,
    #[serde(default)]
    pub avatar_color: String,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    /// Tools the source bot was explicitly denied. Carried through
    /// publish → use (A2-W1-10) so a copy of a restricted bot stays
    /// restricted. `#[serde(default)]`: templates published before
    /// this field existed load with an empty list.
    #[serde(default)]
    pub denied_tools: Vec<String>,
    #[serde(default)]
    pub skill_names: Vec<String>,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub created_at: String,
    /// The bot this template was snapshotted from (DESIGN §6
    /// step 2): the community exporter reads the SOURCE bot's
    /// custom skills and routines, which the template record
    /// itself does not carry. `None` for templates published
    /// before the field existed; the exporter then exports the
    /// template alone and says so in its report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_bot_id: Option<String>,
}

/// On-disk index: user templates + install counts for ALL templates
/// (builtin keys and user keys share the one counter map).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BotTemplateIndex {
    #[serde(default)]
    pub templates: Vec<UserBotTemplate>,
    #[serde(default)]
    pub install_counts: HashMap<String, u64>,
}

pub fn default_index_path() -> PathBuf {
    boom_home_dir().join("bot-template-index.json")
}

pub fn load_index_at(path: &Path) -> BotTemplateIndex {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return BotTemplateIndex::default(),
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn save_index_at(path: &Path, index: &BotTemplateIndex) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(index)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn load_index() -> BotTemplateIndex {
    load_index_at(&default_index_path())
}

pub fn save_index(index: &BotTemplateIndex) -> std::io::Result<()> {
    save_index_at(&default_index_path(), index)
}

pub fn list_user_templates() -> Vec<UserBotTemplate> {
    load_index().templates
}

pub fn find_user_template(key: &str) -> Option<UserBotTemplate> {
    load_index().templates.into_iter().find(|t| t.key == key)
}

fn list_user_templates_at(path: &Path) -> Vec<UserBotTemplate> {
    load_index_at(path).templates
}

fn find_user_template_at(path: &Path, key: &str) -> Option<UserBotTemplate> {
    load_index_at(path)
        .templates
        .into_iter()
        .find(|t| t.key == key)
}

/// Load-modify-save core for `add_user_template`; caller must hold
/// `store_lock()` (or be a test using an isolated temp path).
fn add_user_template_at(path: &Path, template: UserBotTemplate) -> std::io::Result<()> {
    let mut index = load_index_at(path);
    index.templates.retain(|t| t.key != template.key);
    index.templates.push(template);
    save_index_at(path, &index)
}

pub fn add_user_template(template: UserBotTemplate) -> std::io::Result<()> {
    let _guard = store_lock();
    add_user_template_at(&default_index_path(), template)
}

pub fn install_count(key: &str) -> u64 {
    load_index().install_counts.get(key).copied().unwrap_or(0)
}

/// Load-modify-save core for `bump_install`; caller must hold
/// `store_lock()` (or be a test using an isolated temp path).
fn bump_install_at(path: &Path, key: &str) -> u64 {
    let mut index = load_index_at(path);
    let entry = index.install_counts.entry(key.to_string()).or_insert(0);
    *entry += 1;
    let value = *entry;
    let _ = save_index_at(path, &index);
    value
}

pub fn bump_install(key: &str) -> u64 {
    let _guard = store_lock();
    bump_install_at(&default_index_path(), key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(test_name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "boom-bot-template-store-test-{}-{}",
            std::process::id(),
            test_name
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("bot-template-index.json")
    }

    fn cleanup(path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }

    fn sample_template(key: &str) -> UserBotTemplate {
        UserBotTemplate {
            key: key.to_string(),
            name: format!("Template {key}"),
            description: "A test template".to_string(),
            instructions: "Do test things.".to_string(),
            avatar_variant: "blob".to_string(),
            avatar_color: "#6b7280".to_string(),
            allowed_tools: vec!["file_read".to_string()],
            denied_tools: vec!["shell_run".to_string()],
            skill_names: vec![],
            author: "Tester".to_string(),
            category: "Engineering".to_string(),
            created_at: "2026-10-23T00:00:00Z".to_string(),
            source_bot_id: None,
        }
    }

    #[test]
    fn save_load_roundtrip() {
        let path = temp_path("roundtrip");
        let mut index = BotTemplateIndex::default();
        index.templates.push(sample_template("alpha"));
        index.install_counts.insert("alpha".to_string(), 3);
        index.install_counts.insert("coder".to_string(), 7);

        save_index_at(&path, &index).expect("save should succeed");
        let loaded = load_index_at(&path);
        assert_eq!(loaded.templates.len(), 1);
        assert_eq!(loaded.templates[0].key, "alpha");
        assert_eq!(loaded.templates[0].name, "Template alpha");
        assert_eq!(loaded.templates[0].instructions, "Do test things.");
        assert_eq!(
            loaded.templates[0].allowed_tools,
            vec!["file_read".to_string()]
        );
        assert_eq!(
            loaded.templates[0].denied_tools,
            vec!["shell_run".to_string()]
        );
        assert_eq!(loaded.install_counts.get("alpha"), Some(&3));
        assert_eq!(loaded.install_counts.get("coder"), Some(&7));
        cleanup(&path);
    }

    #[test]
    fn add_find_and_list_via_temp_path() {
        let path = temp_path("add_find_list");
        // Start from a missing file: empty.
        assert!(list_user_templates_at(&path).is_empty());
        assert!(find_user_template_at(&path, "alpha").is_none());

        add_user_template_at(&path, sample_template("alpha")).expect("add alpha");
        add_user_template_at(&path, sample_template("beta")).expect("add beta");

        let listed = list_user_templates_at(&path);
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].key, "alpha");
        assert_eq!(listed[1].key, "beta");

        let found = find_user_template_at(&path, "beta").expect("beta should be found");
        assert_eq!(found.name, "Template beta");
        assert!(find_user_template_at(&path, "missing").is_none());

        // Re-adding the same key replaces it instead of duplicating.
        let mut replacement = sample_template("alpha");
        replacement.name = "Alpha v2".to_string();
        add_user_template_at(&path, replacement).expect("re-add alpha");
        let listed = list_user_templates_at(&path);
        assert_eq!(listed.len(), 2);
        assert_eq!(
            find_user_template_at(&path, "alpha").unwrap().name,
            "Alpha v2"
        );
        cleanup(&path);
    }

    #[test]
    fn bump_install_increments_and_persists() {
        let path = temp_path("bump_install");
        assert_eq!(bump_install_at(&path, "coder"), 1);
        assert_eq!(bump_install_at(&path, "coder"), 2);
        assert_eq!(bump_install_at(&path, "alpha"), 1);

        // A fresh load from disk sees the persisted counts.
        let loaded = load_index_at(&path);
        assert_eq!(loaded.install_counts.get("coder"), Some(&2));
        assert_eq!(loaded.install_counts.get("alpha"), Some(&1));
        cleanup(&path);
    }

    #[test]
    fn missing_and_corrupt_file_yield_default() {
        let path = temp_path("missing_corrupt");
        // Missing file -> default.
        let loaded = load_index_at(&path);
        assert!(loaded.templates.is_empty());
        assert!(loaded.install_counts.is_empty());

        // Corrupt file -> default.
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create temp dir");
        }
        std::fs::write(&path, "{ this is not json").expect("write corrupt file");
        let loaded = load_index_at(&path);
        assert!(loaded.templates.is_empty());
        assert!(loaded.install_counts.is_empty());
        cleanup(&path);
    }
}
