//! Community bot catalog (Marketplace Đường A, DESIGN
//! `boom-ts-bridges/marketplace-open/DESIGN.md` §8): the app-side
//! consumer for the `bots.json` index + `packages/` files served
//! from the first-party `TheOwlOps/BoomMarketplace` repo — the same
//! raw-GitHub, last-good-cache pattern the MCP catalog and the
//! skills marketplace already run.
//!
//! Layers in this module:
//! - **Parse** (pure): strict per-entry validation of the index,
//!   the `bots` blocklist section, and package files. A bad entry
//!   is dropped, never served; a package that violates the format
//!   (including the §5.3 cannot-carry list, enforced by
//!   `deny_unknown_fields`) is refused whole.
//! - **Cache**: last-good raw payloads under `$BOOM_HOME`
//!   (`bot-catalog-cache.json`, 0600), so a listing once seen is
//!   listable/installable offline and a failed refresh changes
//!   nothing.
//! - **Install / export / update / withdrawal** (later sections):
//!   the hardened `use-community` path, the publish exporter, the
//!   per-part update rule, and the blocklist sweep.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::server::state::boom_home_dir;
use crate::tools::cron::CronSchedule;

/// The closed category set the Share dialog suggests (§5.2). A
/// package or index entry outside it is not a listing.
pub const BOT_CATEGORIES: [&str; 8] = [
    "Engineering",
    "Research",
    "Writing",
    "Communication",
    "Operations",
    "Media",
    "Personal",
    "Productivity",
];

/// Whole-package byte cap (§7.3 check 4), enforced again locally.
pub const MAX_PACKAGE_BYTES: usize = 512 * 1024;
/// Per-file fetch cap, mirroring the MCP catalog's bound.
const MAX_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;
/// Refresh cadence (§8.1): at boot, and again when the Marketplace
/// is opened with a cache older than a day.
const REFRESH_MAX_AGE_SECS: i64 = 24 * 3600;

const CACHE_FILE_NAME: &str = "bot-catalog-cache.json";
const INSTALLS_FILE_NAME: &str = "marketplace-installs.json";

// ---------------------------------------------------------------------------
// Shared small helpers
// ---------------------------------------------------------------------------

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Rough token estimate, same chars/4 house rule the skill
/// validator's ceiling is expressed in.
fn est_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// GitHub-login shape: 1–39 chars, lowercase alnum + single
/// hyphens, never leading/trailing hyphen. Handles in the catalog
/// are stored lowercase (CI enforces the same).
pub fn valid_handle(handle: &str) -> bool {
    let len = handle.chars().count();
    if len == 0 || len > 39 {
        return false;
    }
    if handle.starts_with('-') || handle.ends_with('-') || handle.contains("--") {
        return false;
    }
    handle
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Slug grammar = the skill-name grammar (1–64 lowercase/hyphen).
pub fn valid_slug(slug: &str) -> bool {
    crate::tools::bot_skills::is_valid_skill_name(slug)
}

/// The full listing key for a handle/slug pair.
pub fn listing_key(handle: &str, slug: &str) -> String {
    format!("gh-{handle}/{slug}")
}

/// Split a listing key into (handle, slug); `None` for any other
/// key shape (builtins, local user templates).
pub fn split_listing_key(key: &str) -> Option<(&str, &str)> {
    let rest = key.strip_prefix("gh-")?;
    let (handle, slug) = rest.split_once('/')?;
    if valid_handle(handle) && valid_slug(slug) {
        Some((handle, slug))
    } else {
        None
    }
}

/// Minimal semver: three numeric components, optional `-pre` /
/// `+build` suffix ignored for comparison. Returns the numeric
/// triple; `None` when the string is not semver-shaped.
pub fn parse_semver(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.trim().split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

// ---------------------------------------------------------------------------
// Index + blocklist parsing (pure)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CatalogAuthor {
    pub handle: String,
    pub name: String,
}

/// One validated `bots.json` entry (metadata + pin; the package
/// file is the content).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BotIndexEntry {
    pub key: String,
    pub name: String,
    pub author: CatalogAuthor,
    pub description: String,
    pub category: String,
    pub version: String,
    pub license: String,
    pub price_amount: u64,
    pub price_currency: String,
    /// Repo-relative package path — always the derived
    /// `packages/<handle>/<slug>.json`, never a URL.
    pub package: String,
    pub sha256: String,
    pub featured: bool,
}

/// One entry of `blocklist.json`'s `bots` section (§10).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WithdrawalEntry {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub versions: Option<Vec<String>>,
    pub reason: String,
}

impl WithdrawalEntry {
    /// Stable identity of one withdrawal *event*: a new or edited
    /// entry hashes differently, which is what makes a later entry
    /// for the same key apply again (§10 "once per event").
    pub fn event_hash(&self) -> String {
        sha256_hex(
            serde_json::to_string(&json!({
                "key": self.key,
                "versions": self.versions,
                "reason": self.reason,
            }))
            .unwrap_or_default()
            .as_bytes(),
        )
    }

    pub fn covers(&self, key: &str, version: &str) -> bool {
        if self.key != key {
            return false;
        }
        match &self.versions {
            None => true,
            Some(vs) => vs.iter().any(|v| v == version),
        }
    }
}

/// Parse the raw `bots` section of a blocklist payload. Lenient
/// per entry (a malformed rule is skipped), because the blocklist
/// also serves other sections this parser doesn't own.
pub fn parse_bots_blocklist(raw: &str) -> Vec<WithdrawalEntry> {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(items) = value.get("bots").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let key = item.get("key").and_then(Value::as_str).unwrap_or("");
        if split_listing_key(key).is_none() {
            continue;
        }
        let reason = item
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let versions = item.get("versions").and_then(Value::as_array).map(|vs| {
            vs.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        });
        out.push(WithdrawalEntry {
            key: key.to_string(),
            versions,
            reason,
        });
    }
    out
}

/// Parse + validate a raw `bots.json` payload against the current
/// bots blocklist. Strict per entry: any failed rule drops that
/// entry with a reason; a malformed payload yields no entries.
/// Returns (entries, drop notes) — the notes are for logs, never
/// shown verbatim to users.
pub fn parse_bots_index(
    raw: &str,
    blocklist: &[WithdrawalEntry],
) -> (Vec<BotIndexEntry>, Vec<String>) {
    let mut notes = Vec::new();
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return (Vec::new(), vec!["bots.json is not valid JSON".to_string()]);
    };
    let Some(items) = value.get("bots").and_then(Value::as_array) else {
        return (Vec::new(), vec!["bots.json has no 'bots' array".to_string()]);
    };
    let mut out: Vec<BotIndexEntry> = Vec::new();
    for item in items {
        match parse_index_entry(item) {
            Ok(entry) => {
                if blocklist.iter().any(|w| w.covers(&entry.key, &entry.version)) {
                    notes.push(format!("{}: dropped (withdrawn via blocklist)", entry.key));
                    continue;
                }
                if out.iter().any(|e: &BotIndexEntry| e.key == entry.key) {
                    notes.push(format!("{}: dropped (duplicate key)", entry.key));
                    continue;
                }
                out.push(entry);
            }
            Err(reason) => notes.push(reason),
        }
    }
    (out, notes)
}

fn parse_index_entry(item: &Value) -> Result<BotIndexEntry, String> {
    let obj = item
        .as_object()
        .ok_or_else(|| "index entry is not an object".to_string())?;
    let get_str = |k: &str| -> Result<String, String> {
        obj.get(k)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("index entry missing string field '{k}'"))
    };
    let key = get_str("key")?;
    let (handle, slug) = split_listing_key(&key)
        .ok_or_else(|| format!("index entry '{key}': key is not gh-<handle>/<slug>"))?;
    let author_obj = obj
        .get("author")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("index entry '{key}': author is not an object"))?;
    let author_handle = author_obj
        .get("handle")
        .and_then(Value::as_str)
        .unwrap_or("");
    if author_handle != handle {
        return Err(format!(
            "index entry '{key}': author.handle '{author_handle}' != key handle"
        ));
    }
    let author_name = author_obj
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if author_name.trim().is_empty() {
        return Err(format!("index entry '{key}': author.name is empty"));
    }
    let name = get_str("name")?;
    if name.trim().is_empty() {
        return Err(format!("index entry '{key}': name is empty"));
    }
    let category = get_str("category")?;
    if !BOT_CATEGORIES.contains(&category.as_str()) {
        return Err(format!(
            "index entry '{key}': category '{category}' is not in the closed set"
        ));
    }
    let version = get_str("version")?;
    if parse_semver(&version).is_none() {
        return Err(format!("index entry '{key}': version '{version}' is not semver"));
    }
    let license = get_str("license")?;
    if license.trim().is_empty() {
        return Err(format!("index entry '{key}': license is empty (declaration is mandatory)"));
    }
    let price = obj
        .get("price")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("index entry '{key}': price is not an object"))?;
    let amount = price
        .get("amount")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("index entry '{key}': price.amount is not a non-negative integer"))?;
    if amount != 0 {
        return Err(format!(
            "index entry '{key}': price.amount is {amount}, not 0 — the free contract is enforced"
        ));
    }
    let currency = price
        .get("currency")
        .and_then(Value::as_str)
        .unwrap_or("USD")
        .to_string();
    let package = get_str("package")?;
    let expected_package = format!("packages/{handle}/{slug}.json");
    if package != expected_package {
        return Err(format!(
            "index entry '{key}': package path '{package}' != derived '{expected_package}'"
        ));
    }
    let sha256 = get_str("sha256")?;
    if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) {
        return Err(format!("index entry '{key}': sha256 is not 64 lowercase hex chars"));
    }
    let featured = obj.get("featured").and_then(Value::as_bool).unwrap_or(false);
    Ok(BotIndexEntry {
        key,
        name,
        author: CatalogAuthor {
            handle: handle.to_string(),
            name: author_name,
        },
        description: get_str("description").unwrap_or_default(),
        category,
        version,
        license,
        price_amount: amount,
        price_currency: currency,
        package,
        sha256,
        featured,
    })
}

// ---------------------------------------------------------------------------
// Package parsing (pure, strict)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PackageAuthor {
    pub handle: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PackagePrice {
    pub amount: u64,
    pub currency: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BundledSkill {
    pub name: String,
    pub skill_md: String,
}

/// An event trigger as a package may carry it (§5.6): kind +
/// channel name only — never a chat id, never a webhook secret.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PackageTrigger {
    pub trigger: String,
    pub channel: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PackageRoutine {
    pub name: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<CronSchedule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<PackageTrigger>,
}

/// One community bot package (§5.2). `deny_unknown_fields` at
/// every level is the structural half of the cannot-carry list
/// (§5.3): a field the format doesn't know — `channel_bindings`,
/// `provider_id`, a credential — fails the whole parse.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BotPackage {
    pub format: String,
    pub format_version: u32,
    /// Slug only; the full listing key derives from the path.
    pub key: String,
    pub version: String,
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub avatar_variant: String,
    pub avatar_color: String,
    #[serde(default)]
    pub denied_tools: Vec<String>,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub skill_names: Vec<String>,
    #[serde(default)]
    pub skills: Vec<BundledSkill>,
    #[serde(default)]
    pub routines: Vec<PackageRoutine>,
    #[serde(default)]
    pub requires: Vec<String>,
    pub author: PackageAuthor,
    pub category: String,
    pub license: String,
    pub price: PackagePrice,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub example: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub does: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub does_not: Option<String>,
}

/// Parse + fully validate a package file's text. Every §5 rule
/// that is machine-checkable runs here; install additionally
/// re-runs the skill validator and the bundle scanner.
pub fn parse_bot_package(raw: &str) -> Result<BotPackage, String> {
    if raw.len() > MAX_PACKAGE_BYTES {
        return Err(format!(
            "package is {} bytes — over the {MAX_PACKAGE_BYTES}-byte cap",
            raw.len()
        ));
    }
    let pkg: BotPackage = serde_json::from_str(raw)
        .map_err(|e| format!("package does not match the format: {e}"))?;
    validate_package(&pkg)?;
    Ok(pkg)
}

/// All content rules of §5 over an already-parsed package.
pub fn validate_package(pkg: &BotPackage) -> Result<(), String> {
    if pkg.format != "boom.bot-package" {
        return Err(format!("format is '{}', not 'boom.bot-package'", pkg.format));
    }
    if pkg.format_version != 1 {
        return Err(format!("format_version {} is not supported (want 1)", pkg.format_version));
    }
    if !valid_slug(&pkg.key) {
        return Err(format!("key '{}' is not a valid slug", pkg.key));
    }
    if parse_semver(&pkg.version).is_none() {
        return Err(format!("version '{}' is not semver", pkg.version));
    }
    if pkg.name.trim().is_empty() {
        return Err("name is empty".to_string());
    }
    if pkg.description.chars().count() > 1024 {
        return Err("description is over 1024 chars".to_string());
    }
    if est_tokens(&pkg.instructions) > 20_000 {
        return Err("instructions are over the ~20,000-token cap".to_string());
    }
    if !BOT_CATEGORIES.contains(&pkg.category.as_str()) {
        return Err(format!("category '{}' is not in the closed set", pkg.category));
    }
    if pkg.license.trim().is_empty() {
        return Err("license is empty (declaration is mandatory)".to_string());
    }
    if pkg.price.amount != 0 {
        return Err(format!(
            "price.amount is {}, not 0 — paid listings are not supported yet",
            pkg.price.amount
        ));
    }
    if !pkg.allowed_tools.is_empty() {
        return Err("allowed_tools must be absent or [] (the field is inert)".to_string());
    }
    if !valid_handle(&pkg.author.handle) {
        return Err(format!("author.handle '{}' is not a GitHub login shape", pkg.author.handle));
    }
    if let Some(url) = &pkg.author.url {
        let expected = format!("https://github.com/{}", pkg.author.handle);
        if url != &expected {
            return Err(format!("author.url '{url}' is not the author's GitHub profile"));
        }
    }
    crate::server::state::normalize_avatar_variant(Some(&pkg.avatar_variant))
        .map_err(|e| format!("avatar_variant: {e}"))?;
    crate::server::state::normalize_avatar_color(Some(&pkg.avatar_color))
        .map_err(|e| format!("avatar_color: {e}"))?;
    if pkg.skills.len() > 10 {
        return Err(format!("{} bundled skills — over the cap of 10", pkg.skills.len()));
    }
    if pkg.routines.len() > 10 {
        return Err(format!("{} routines — over the cap of 10", pkg.routines.len()));
    }
    let mut seen_skills = std::collections::HashSet::new();
    for skill in &pkg.skills {
        if !seen_skills.insert(skill.name.clone()) {
            return Err(format!("duplicate bundled skill '{}'", skill.name));
        }
        let validated = crate::tools::bot_skills::validate_skill_md(
            &skill.skill_md,
            Some(&skill.name),
        )
        .map_err(|errs| format!("bundled skill '{}': {}", skill.name, errs.join("; ")))?;
        if validated.name != skill.name {
            return Err(format!(
                "bundled skill array name '{}' != its SKILL.md name '{}'",
                skill.name, validated.name
            ));
        }
    }
    for name in &pkg.skill_names {
        if !crate::tools::bot_skills::is_valid_skill_name(name) {
            return Err(format!("skill_names entry '{name}' is not a valid skill name"));
        }
    }
    let mut seen_routines = std::collections::HashSet::new();
    for routine in &pkg.routines {
        if routine.name.trim().is_empty() {
            return Err("a routine has an empty name".to_string());
        }
        if !seen_routines.insert(routine.name.clone()) {
            return Err(format!("duplicate routine name '{}'", routine.name));
        }
        if routine.prompt.trim().is_empty() {
            return Err(format!("routine '{}' has an empty prompt", routine.name));
        }
        match (&routine.schedule, &routine.trigger) {
            (Some(_), None) | (None, Some(_)) => {}
            _ => {
                return Err(format!(
                    "routine '{}' must carry exactly one of schedule / trigger",
                    routine.name
                ))
            }
        }
        if let Some(trigger) = &routine.trigger {
            if trigger.trigger != "channel_message" {
                return Err(format!(
                    "routine '{}': trigger kind '{}' cannot travel in a package (only channel_message)",
                    routine.name, trigger.trigger
                ));
            }
            if trigger.channel.trim().is_empty() {
                return Err(format!("routine '{}': trigger channel is empty", routine.name));
            }
        }
        if let Some(CronSchedule::EveryMinutes { minutes }) = &routine.schedule {
            if *minutes < crate::tools::cron::MIN_INTERVAL_MINUTES {
                return Err(format!(
                    "routine '{}': schedule.minutes must be at least {}",
                    routine.name,
                    crate::tools::cron::MIN_INTERVAL_MINUTES
                ));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Last-good cache
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BotCatalogCache {
    #[serde(default)]
    pub fetched_at: i64,
    #[serde(default)]
    pub bots_json: String,
    #[serde(default)]
    pub blocklist_json: String,
    /// Raw package payloads by listing key (hash-verified at
    /// write time and again at read time).
    #[serde(default)]
    pub packages: HashMap<String, String>,
    /// Local export records (§6 step 2): template key → last
    /// exported slug/handle/version, so a re-export bumps instead
    /// of restarting at 1.0.0.
    #[serde(default)]
    pub exports: HashMap<String, ExportRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportRecord {
    pub slug: String,
    pub handle: String,
    pub version: String,
}

static CACHE_LOCK: Mutex<()> = Mutex::new(());

fn cache_lock() -> std::sync::MutexGuard<'static, ()> {
    CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn cache_path() -> PathBuf {
    boom_home_dir().join(CACHE_FILE_NAME)
}

pub fn load_cache_at(path: &std::path::Path) -> BotCatalogCache {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return BotCatalogCache::default(),
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn load_cache() -> BotCatalogCache {
    load_cache_at(&cache_path())
}

pub fn save_cache_at(path: &std::path::Path, cache: &BotCatalogCache) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(cache)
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

pub fn save_cache(cache: &BotCatalogCache) -> std::io::Result<()> {
    save_cache_at(&cache_path(), cache)
}

/// The validated catalog as currently cached: (entries, bots
/// blocklist). Empty when nothing has ever been fetched — the
/// offline floor (§3): builtins + local templates keep serving.
pub fn cached_entries() -> (Vec<BotIndexEntry>, Vec<WithdrawalEntry>) {
    let cache = load_cache();
    let blocklist = parse_bots_blocklist(&cache.blocklist_json);
    let (entries, _notes) = parse_bots_index(&cache.bots_json, &blocklist);
    (entries, blocklist)
}

pub fn cached_entry(key: &str) -> Option<BotIndexEntry> {
    cached_entries().0.into_iter().find(|e| e.key == key)
}

// ---------------------------------------------------------------------------
// Fetch + refresh
// ---------------------------------------------------------------------------

async fn http_get_text(url: &str) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("fetch failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("catalog returned HTTP {}", resp.status()));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("read failed: {e}"))?;
    if bytes.len() > MAX_PAYLOAD_BYTES {
        return Err(format!("payload is {} bytes — over the cap", bytes.len()));
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| "payload is not UTF-8".to_string())
}

#[derive(Debug, Default)]
pub struct RefreshReport {
    pub ok: bool,
    pub entries: usize,
    pub errors: Vec<String>,
}

/// Fetch `bots.json` + `blocklist.json` from the catalog base and
/// replace the last-good cache — per file: a payload that fails
/// to fetch or parse never replaces the previous good one.
/// Afterwards the withdrawal sweep runs (§10): a refresh is the
/// moment the app "learns" a withdrawal.
pub async fn refresh_bot_catalog() -> RefreshReport {
    refresh_bot_catalog_with_sweep(None).await
}

/// [`refresh_bot_catalog`] with the storage handle the withdrawal
/// sweep needs to prune provenance records of deleted bots.
pub async fn refresh_bot_catalog_with_sweep(
    storage: Option<std::sync::Arc<dyn crate::server::state::Storage>>,
) -> RefreshReport {
    let base = boom_mcp::catalog_remote::catalog_base_url();
    let mut report = RefreshReport::default();
    let _guard = cache_lock();
    let mut cache = load_cache();
    match http_get_text(&format!("{base}/bots.json")).await {
        Ok(text) => {
            // Only replace last-good when the payload parses as an
            // index at all (per-entry strictness happens at read).
            let parses = serde_json::from_str::<Value>(&text)
                .map(|v| v.get("bots").and_then(Value::as_array).is_some())
                .unwrap_or(false);
            if parses {
                cache.bots_json = text;
                report.ok = true;
            } else {
                report.errors.push("bots.json payload is not an index; keeping last-good".to_string());
            }
        }
        Err(e) => report.errors.push(format!("bots.json: {e}")),
    }
    match http_get_text(&format!("{base}/blocklist.json")).await {
        Ok(text) => {
            if serde_json::from_str::<Value>(&text).is_ok() {
                cache.blocklist_json = text;
            }
        }
        Err(e) => report.errors.push(format!("blocklist.json: {e}")),
    }
    cache.fetched_at = now_secs();
    if let Err(e) = save_cache(&cache) {
        report.errors.push(format!("cache save: {e}"));
    }
    let (entries, _blocklist) = parse_bots_index(&cache.bots_json, &parse_bots_blocklist(&cache.blocklist_json));
    report.entries = entries.len();
    drop(_guard);
    // The sweep is W5's section; the call lives here so every
    // refresh path (boot, Marketplace open, drill) applies it.
    apply_withdrawal_sweep(storage.as_deref());
    report
}

/// Spawn a detached refresh when the cache is missing or older
/// than a day (§8.1 cadence). Cheap to call on every Marketplace
/// open: fresh caches return immediately.
pub fn ensure_fresh(storage: Option<std::sync::Arc<dyn crate::server::state::Storage>>) {
    let cache = load_cache();
    let stale = cache.bots_json.is_empty() || now_secs() - cache.fetched_at > REFRESH_MAX_AGE_SECS;
    if stale {
        tokio::spawn(async move {
            let report = refresh_bot_catalog_with_sweep(storage).await;
            if !report.errors.is_empty() {
                eprintln!(
                    "[boom-core] bot catalog refresh: {} entries, errors: {}",
                    report.entries,
                    report.errors.join("; ")
                );
            }
        });
    }
}

/// Boot path (§8.1): kick the first refresh in the background —
/// startup never blocks on the network.
pub fn spawn_initial_refresh(storage: std::sync::Arc<dyn crate::server::state::Storage>) {
    tokio::spawn(async move {
        let report = refresh_bot_catalog_with_sweep(Some(storage)).await;
        if report.ok {
            eprintln!("[boom-core] bot catalog refreshed: {} community listings", report.entries);
        } else if !report.errors.is_empty() {
            eprintln!(
                "[boom-core] bot catalog refresh failed, keeping cache: {}",
                report.errors.join("; ")
            );
        }
    });
}

// ---------------------------------------------------------------------------
// Views + package retrieval (W2)
// ---------------------------------------------------------------------------

/// Merged-view shape for a community entry — identical keys to
/// the builtin/user views, plus the community-only fields of
/// §8.2. The package (instructions, avatar, skills) is NOT in the
/// index, so list-level content fields stay empty; the detail
/// view fetches the package (see `package_detail`).
pub fn community_view(entry: &BotIndexEntry, install_count: u64) -> Value {
    json!({
        "key": entry.key,
        "name": entry.name,
        "description": entry.description,
        "example": "",
        "does": "",
        "does_not": "",
        "system_prompt": "",
        "instructions": "",
        "avatar_variant": "",
        "avatar_color": "",
        "allowed_tools": [],
        "denied_tools": [],
        "skill_names": [],
        "author": entry.author.name,
        "author_handle": entry.author.handle,
        "author_url": format!("https://github.com/{}", entry.author.handle),
        "category": entry.category,
        "featured": entry.featured,
        "install_count": install_count,
        "source": "community",
        "version": entry.version,
        "license": entry.license,
        "price": { "amount": entry.price_amount, "currency": entry.price_currency },
    })
}

/// Community views in index order, for the merged template list.
pub fn community_views(counts: &HashMap<String, u64>) -> Vec<Value> {
    let (entries, _blocklist) = cached_entries();
    entries
        .iter()
        .map(|e| community_view(e, counts.get(&e.key).copied().unwrap_or(0)))
        .collect()
}

/// Get a package's raw text for an index entry: last-good cache
/// first (hash re-verified), else a live fetch that is verified
/// against the index pin before it is cached (§5.4, §8.1).
pub async fn get_package_raw(entry: &BotIndexEntry) -> Result<String, String> {
    {
        let cache = load_cache();
        if let Some(raw) = cache.packages.get(&entry.key) {
            if sha256_hex(raw.as_bytes()) == entry.sha256 {
                return Ok(raw.clone());
            }
        }
    }
    let base = boom_mcp::catalog_remote::catalog_base_url();
    let raw = http_get_text(&format!("{base}/{}", entry.package)).await?;
    let digest = sha256_hex(raw.as_bytes());
    if digest != entry.sha256 {
        return Err(format!(
            "package for {} failed its SHA-256 pin (index {}, downloaded {})",
            entry.key, entry.sha256, digest
        ));
    }
    let _guard = cache_lock();
    let mut cache = load_cache();
    cache.packages.insert(entry.key.clone(), raw.clone());
    let _ = save_cache(&cache);
    Ok(raw)
}

/// Fetch (or read from cache) + verify + parse the package behind
/// an index entry.
pub async fn get_package(entry: &BotIndexEntry) -> Result<BotPackage, String> {
    let raw = get_package_raw(entry).await?;
    let pkg = parse_bot_package(&raw)?;
    // The package must agree with the index entry that pinned it.
    let (handle, slug) = split_listing_key(&entry.key)
        .ok_or_else(|| format!("bad listing key {}", entry.key))?;
    if pkg.key != slug || pkg.author.handle != handle {
        return Err("package identity does not match its index entry".to_string());
    }
    if pkg.version != entry.version {
        return Err(format!(
            "package version {} != index version {}",
            pkg.version, entry.version
        ));
    }
    Ok(pkg)
}

/// The detail-page payload for one community listing (§8.2):
/// everything the index doesn't carry, from the verified package.
pub fn package_detail_view(entry: &BotIndexEntry, pkg: &BotPackage) -> Value {
    let skills: Vec<Value> = pkg
        .skills
        .iter()
        .map(|s| {
            let description = crate::tools::bot_skills::parse_skill_md(&s.skill_md)
                .ok()
                .and_then(|p| p.frontmatter.description)
                .unwrap_or_default();
            json!({ "name": s.name, "description": description })
        })
        .collect();
    let routines: Vec<Value> = pkg
        .routines
        .iter()
        .map(|r| {
            json!({
                "name": r.name,
                "kind": if r.schedule.is_some() { "schedule" } else { "channel_message" },
            })
        })
        .collect();
    json!({
        "key": entry.key,
        "name": pkg.name,
        "description": pkg.description,
        "instructions": pkg.instructions,
        "example": pkg.example.clone().unwrap_or_default(),
        "does": pkg.does.clone().unwrap_or_default(),
        "does_not": pkg.does_not.clone().unwrap_or_default(),
        "avatar_variant": pkg.avatar_variant,
        "avatar_color": pkg.avatar_color,
        "denied_tools": pkg.denied_tools,
        "skill_names": pkg.skill_names,
        "skills": skills,
        "routines": routines,
        "requires": pkg.requires,
        "author": entry.author.name,
        "author_handle": entry.author.handle,
        "author_url": format!("https://github.com/{}", entry.author.handle),
        "category": pkg.category,
        "version": pkg.version,
        "license": pkg.license,
        "price": { "amount": pkg.price.amount, "currency": pkg.price.currency },
        "source": "community",
    })
}

use axum::extract::{Query, State};
use axum::Json as AxumJson;

use crate::server::state::AppState;
use crate::server::ApiError;

/// `GET /api/bot-templates/package?key=gh-<handle>/<slug>` — the
/// verified package behind a community listing, for the detail
/// and install-review views.
pub async fn get_bot_template_package(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<AxumJson<Value>, ApiError> {
    let key = params
        .get("key")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("key is required"))?;
    ensure_fresh(Some(state.storage.clone()));
    let entry = cached_entry(&key)
        .ok_or_else(|| ApiError::not_found(format!("community listing not found: '{key}'")))?;
    let pkg = get_package(&entry)
        .await
        .map_err(|e| ApiError::bad_request(format!("package unavailable: {e}")))?;
    Ok(AxumJson(package_detail_view(&entry, &pkg)))
}


// ---------------------------------------------------------------------------
// Withdrawal sweep (§10) — filled in by W5; W2 ships the call site
// so every refresh path is wired from the start.
// ---------------------------------------------------------------------------

pub fn apply_withdrawal_sweep(_storage: Option<&dyn crate::server::state::Storage>) {
    // Implemented with the provenance store in W5.
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scout_index(sha: &str) -> String {
        json!({
            "version": 1,
            "bots": [{
                "key": "gh-ryanowlops/scout",
                "name": "Scout",
                "author": { "handle": "ryanowlops", "name": "Son" },
                "description": "Watches competitor prices daily and reports changes.",
                "category": "Research",
                "version": "1.0.0",
                "license": "MIT",
                "price": { "amount": 0, "currency": "USD" },
                "package": "packages/ryanowlops/scout.json",
                "sha256": sha,
                "featured": false
            }]
        })
        .to_string()
    }

    const HEX64: &str = "dcb36cb6d92538263144536ddd70e3d00d734941a93d5c8da9effc53bfdebbe9";

    #[test]
    fn index_parses_a_valid_entry() {
        let (entries, notes) = parse_bots_index(&scout_index(HEX64), &[]);
        assert!(notes.is_empty(), "notes: {notes:?}");
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        assert_eq!(e.key, "gh-ryanowlops/scout");
        assert_eq!(e.author.handle, "ryanowlops");
        assert_eq!(e.license, "MIT");
        assert_eq!(e.price_amount, 0);
    }

    #[test]
    fn index_drops_bad_entries_with_reasons() {
        let mut cases: Vec<(serde_json::Value, &str)> = Vec::new();
        let base = serde_json::from_str::<Value>(&scout_index(HEX64)).unwrap();
        let mut entry = base["bots"][0].clone();
        // Paid listing.
        let mut paid = entry.clone();
        paid["price"]["amount"] = json!(5);
        cases.push((paid, "price.amount is 5"));
        // Unknown category.
        let mut cat = entry.clone();
        cat["category"] = json!("Astrology");
        cases.push((cat, "not in the closed set"));
        // Key grammar.
        let mut key = entry.clone();
        key["key"] = json!("scout");
        cases.push((key, "not gh-<handle>/<slug>"));
        // Package path not derived.
        let mut path = entry.clone();
        path["package"] = json!("https://evil.example/scout.json");
        cases.push((path, "!= derived"));
        // sha not lowercase hex.
        let mut sha = entry.clone();
        sha["sha256"] = json!("DCB36CB6");
        cases.push((sha, "not 64 lowercase hex"));
        // Handle mismatch between key and author.
        let mut handle = entry.clone();
        handle["author"]["handle"] = json!("someoneelse");
        cases.push((handle, "!= key handle"));
        // Missing license.
        entry.as_object_mut().unwrap().remove("license");
        cases.push((entry, "license"));
        for (bad, needle) in cases {
            let raw = json!({ "version": 1, "bots": [bad] }).to_string();
            let (entries, notes) = parse_bots_index(&raw, &[]);
            assert!(entries.is_empty(), "entry should be dropped: {notes:?}");
            assert!(
                notes.iter().any(|n| n.contains(needle)),
                "expected note containing '{needle}', got {notes:?}"
            );
        }
    }

    #[test]
    fn index_drops_blocklisted_entries() {
        let blocklist = vec![WithdrawalEntry {
            key: "gh-ryanowlops/scout".to_string(),
            versions: None,
            reason: "test withdrawal".to_string(),
        }];
        let (entries, notes) = parse_bots_index(&scout_index(HEX64), &blocklist);
        assert!(entries.is_empty());
        assert!(notes.iter().any(|n| n.contains("withdrawn")));
        // Version-scoped withdrawal for a *different* version leaves it listed.
        let blocklist_v2 = vec![WithdrawalEntry {
            key: "gh-ryanowlops/scout".to_string(),
            versions: Some(vec!["2.0.0".to_string()]),
            reason: "only v2".to_string(),
        }];
        let (entries, _) = parse_bots_index(&scout_index(HEX64), &blocklist_v2);
        assert_eq!(entries.len(), 1);
    }

    fn scout_package() -> BotPackage {
        BotPackage {
            format: "boom.bot-package".to_string(),
            format_version: 1,
            key: "scout".to_string(),
            version: "1.0.0".to_string(),
            name: "Scout".to_string(),
            description: "Watches competitor prices.".to_string(),
            instructions: "You are Scout.".to_string(),
            avatar_variant: "gem".to_string(),
            avatar_color: "#3b82f6".to_string(),
            denied_tools: vec![],
            allowed_tools: vec![],
            skill_names: vec![],
            skills: vec![],
            routines: vec![],
            requires: vec![],
            author: PackageAuthor {
                handle: "ryanowlops".to_string(),
                name: "Son".to_string(),
                url: Some("https://github.com/ryanowlops".to_string()),
            },
            category: "Research".to_string(),
            license: "MIT".to_string(),
            price: PackagePrice { amount: 0, currency: "USD".to_string() },
            example: None,
            does: None,
            does_not: None,
        }
    }

    #[test]
    fn package_round_trips_and_validates() {
        let pkg = scout_package();
        let raw = serde_json::to_string(&pkg).unwrap();
        let parsed = parse_bot_package(&raw).unwrap();
        assert_eq!(parsed, pkg);
    }

    #[test]
    fn package_rejects_cannot_carry_fields() {
        // channel_bindings / provider_id / model are NOT in the
        // format: deny_unknown_fields must refuse the whole file.
        let raw = serde_json::to_string(&scout_package()).unwrap();
        let mut v: Value = serde_json::from_str(&raw).unwrap();
        for forbidden in ["channel_bindings", "provider_id", "model", "ssh_host_ids"] {
            let mut bad = v.clone();
            bad[forbidden] = json!([]);
            let err = parse_bot_package(&serde_json::to_string(&bad).unwrap())
                .expect_err("cannot-carry field must fail the parse");
            assert!(err.contains("does not match the format"), "{forbidden}: {err}");
        }
        // And a webhook routine cannot travel either.
        v["routines"] = json!([{
            "name": "Hook",
            "prompt": "x",
            "trigger": { "trigger": "webhook", "channel": "" }
        }]);
        let err = parse_bot_package(&serde_json::to_string(&v).unwrap()).unwrap_err();
        assert!(err.contains("cannot travel"), "{err}");
    }

    #[test]
    fn package_rejects_paid_and_bad_avatar() {
        let mut pkg = scout_package();
        pkg.price.amount = 3;
        assert!(validate_package(&pkg).unwrap_err().contains("not 0"));
        pkg.price.amount = 0;
        pkg.avatar_variant = "not-a-variant".to_string();
        assert!(validate_package(&pkg).is_err());
    }

    #[test]
    fn semver_compare_orders_versions() {
        assert!(parse_semver("1.0.0") < parse_semver("1.0.1"));
        // Numeric, not lexicographic: 1.10.0 > 1.2.0.
        assert!(parse_semver("1.10.0") > parse_semver("1.2.0"));
        assert!(parse_semver("2.0.0") > parse_semver("1.9.9"));
        assert_eq!(parse_semver("1.0"), None);
        assert_eq!(parse_semver("v1.0.0"), None);
    }

    #[test]
    fn split_key_and_handle_grammar() {
        assert_eq!(split_listing_key("gh-ryanowlops/scout"), Some(("ryanowlops", "scout")));
        assert_eq!(split_listing_key("user-scout-123"), None);
        assert_eq!(split_listing_key("gh-Ryan/scout"), None);
        assert!(valid_handle("a-b"));
        assert!(!valid_handle("-ab"));
        assert!(!valid_handle("a--b"));
        assert!(!valid_handle(""));
    }

    // -- Refresh + cache integration (W2 acceptance) ----------------

    struct CatalogTestHome {
        _guard: tokio::sync::MutexGuard<'static, ()>,
        _dir: tempfile::TempDir,
        prev_home: Option<String>,
        prev_base: Option<String>,
    }

    impl CatalogTestHome {
        async fn set(base_url: &str) -> Self {
            let guard = crate::connectors::TEST_ENV_LOCK.lock().await;
            let dir = tempfile::tempdir().unwrap();
            let prev_home = std::env::var("BOOM_HOME").ok();
            let prev_base = std::env::var("BOOM_CATALOG_BASE_URL").ok();
            std::env::set_var("BOOM_HOME", dir.path());
            std::env::set_var("BOOM_CATALOG_BASE_URL", base_url);
            Self { _guard: guard, _dir: dir, prev_home, prev_base }
        }
    }

    impl Drop for CatalogTestHome {
        fn drop(&mut self) {
            match &self.prev_home {
                Some(v) => std::env::set_var("BOOM_HOME", v),
                None => std::env::remove_var("BOOM_HOME"),
            }
            match &self.prev_base {
                Some(v) => std::env::set_var("BOOM_CATALOG_BASE_URL", v),
                None => std::env::remove_var("BOOM_CATALOG_BASE_URL"),
            }
        }
    }

    /// One-shot fixture HTTP server on an ephemeral port: serves
    /// the given path → body routes, 404 otherwise.
    fn fixture_server(
        routes: std::sync::Arc<std::sync::Mutex<HashMap<String, String>>>,
    ) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let routes = routes.clone();
                std::thread::spawn(move || {
                    use std::io::{Read, Write};
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .split('?')
                        .next()
                        .unwrap_or("/")
                        .to_string();
                    let body = routes.lock().unwrap().get(&path).cloned();
                    let (status, payload) = match body {
                        Some(b) => ("200 OK", b),
                        None => ("404 Not Found", String::new()),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        payload.len(),
                        payload
                    );
                    let _ = stream.write_all(resp.as_bytes());
                });
            }
        });
        port
    }

    #[tokio::test]
    async fn refresh_caches_index_and_package_then_serves_offline() {
        let pkg = scout_package();
        let pkg_raw = serde_json::to_string_pretty(&pkg).unwrap();
        let sha = sha256_hex(pkg_raw.as_bytes());
        let routes = std::sync::Arc::new(std::sync::Mutex::new(HashMap::from([
            ("/bots.json".to_string(), scout_index(&sha)),
            (
                "/blocklist.json".to_string(),
                "{\"version\": 1, \"packages\": [], \"url_patterns\": [], \"bots\": []}".to_string(),
            ),
            ("/packages/ryanowlops/scout.json".to_string(), pkg_raw.clone()),
        ])));
        let port = fixture_server(routes.clone());
        let _home = CatalogTestHome::set(&format!("http://127.0.0.1:{port}")).await;

        // Refresh pulls the index into the last-good cache.
        let report = refresh_bot_catalog().await;
        assert!(report.ok, "errors: {:?}", report.errors);
        assert_eq!(report.entries, 1);

        // The merged-view helper serves the community listing with
        // the §8.2 fields.
        let views = community_views(&HashMap::new());
        assert_eq!(views.len(), 1);
        assert_eq!(views[0]["source"], "community");
        assert_eq!(views[0]["version"], "1.0.0");
        assert_eq!(views[0]["license"], "MIT");
        assert_eq!(views[0]["author_handle"], "ryanowlops");

        // Package fetch verifies against the pin and caches.
        let entry = cached_entry("gh-ryanowlops/scout").unwrap();
        let fetched = get_package(&entry).await.unwrap();
        assert_eq!(fetched.instructions, "You are Scout.");

        // Offline: the origin goes away — the last-good cache
        // still serves the package (hash re-verified at read).
        routes.lock().unwrap().clear();
        let offline = get_package_raw(&entry).await.unwrap();
        assert_eq!(offline, pkg_raw);

        // A tampered payload behind the same pin is refused: clear
        // the cached copy, serve different bytes, expect the
        // SHA-256 refusal.
        {
            let _g = cache_lock();
            let mut cache = load_cache();
            cache.packages.remove("gh-ryanowlops/scout");
            save_cache(&cache).unwrap();
        }
        routes.lock().unwrap().insert(
            "/packages/ryanowlops/scout.json".to_string(),
            "{\"tampered\":true}".to_string(),
        );
        let err = get_package_raw(&entry).await.unwrap_err();
        assert!(err.contains("SHA-256"), "{err}");
    }
}
