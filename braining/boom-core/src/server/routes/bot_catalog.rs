//! Community bot catalog (Marketplace): the app-side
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
    /// Discovery metadata (optional in the file): terms that
    /// should find this listing in Marketplace search. Display /
    /// search data only — never an install input.
    #[serde(default)]
    pub keywords: Vec<String>,
    /// Hosts that suggest this listing when a user pastes a link
    /// into the Marketplace. Same trust level as `keywords`.
    #[serde(default)]
    pub domains: Vec<String>,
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
        .map(|(h, s)| (h.to_string(), s.to_string()))
        .ok_or_else(|| format!("index entry '{key}': key is not gh-<handle>/<slug>"))?;
    let (handle, slug) = (handle.as_str(), slug.as_str());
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
    // Discovery metadata is parsed leniently — it steers search
    // and suggestions, never installs — so a malformed value drops
    // the value, not the listing. (The catalog gate validates the
    // shape strictly; this is the receiving end's defence.)
    let get_str_list = |k: &str, lowercase: bool| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if let Some(items) = obj.get(k).and_then(Value::as_array) {
            for item in items {
                if let Some(s) = item.as_str() {
                    let s = s.trim();
                    if s.is_empty() || s.len() > 128 {
                        continue;
                    }
                    let s = if lowercase { s.to_lowercase() } else { s.to_string() };
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
                if out.len() >= 16 {
                    break;
                }
            }
        }
        out
    };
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
        keywords: get_str_list("keywords", false),
        domains: get_str_list("domains", true),
    })
}

// ---------------------------------------------------------------------------
// Component index parsing (pure, lenient)
// ---------------------------------------------------------------------------

/// One bundled skill as the generated component index describes
/// it: name + the SKILL.md frontmatter description snippet.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ComponentSkill {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

/// What one listing contains, per the generated component index
/// (`bot-index.json` in the catalog repo): the bundled skills, the
/// routine names, and the connector/channel requirements — enough
/// to render a card's includes line and to match component names
/// in search without downloading the package.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BotComponents {
    pub skills: Vec<ComponentSkill>,
    pub routines: Vec<String>,
    pub requires: Vec<String>,
}

/// One listing's component-index record: the components plus the
/// `bots.json` pin they were generated from. A record is only
/// ever applied to a listing whose current pin equals `sha256` —
/// a stale index describes nothing (the generator records the pin
/// for exactly this check).
#[derive(Debug, Clone, PartialEq)]
pub struct ComponentRecord {
    pub sha256: String,
    pub components: BotComponents,
}

/// Parse a raw `bot-index.json` payload into per-listing records.
/// Lenient throughout — the index is descriptive data layered over
/// the authoritative `bots.json` + packages, so a malformed record
/// drops itself, never the catalog.
pub fn parse_bot_component_index(raw: &str) -> HashMap<String, ComponentRecord> {
    let mut out = HashMap::new();
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return out;
    };
    let Some(bots) = value.get("bots").and_then(Value::as_object) else {
        return out;
    };
    for (key, record) in bots {
        if split_listing_key(key).is_none() {
            continue;
        }
        let Some(sha256) = record.get("sha256").and_then(Value::as_str) else {
            continue;
        };
        let Some(comps) = record.get("components") else {
            continue;
        };
        let skills = comps
            .get("skills")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|s| {
                        let name = s.get("name").and_then(Value::as_str)?.trim().to_string();
                        if name.is_empty() {
                            return None;
                        }
                        let description = s
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        Some(ComponentSkill { name, description })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let name_list = |k: &str| -> Vec<String> {
            comps
                .get(k)
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| {
                            // Routines are {name} objects in the
                            // index; requires are plain strings.
                            let s = v
                                .as_str()
                                .map(str::to_string)
                                .or_else(|| {
                                    v.get("name").and_then(Value::as_str).map(str::to_string)
                                })?;
                            let s = s.trim().to_string();
                            if s.is_empty() {
                                None
                            } else {
                                Some(s)
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        out.insert(
            key.clone(),
            ComponentRecord {
                sha256: sha256.to_string(),
                components: BotComponents {
                    skills,
                    routines: name_list("routines"),
                    requires: name_list("requires"),
                },
            },
        );
    }
    out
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
    /// Raw `bot-index.json` payload (the generated component
    /// index). Descriptive only — see `parse_bot_component_index`.
    #[serde(default)]
    pub bot_index_json: String,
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

/// The component-index records as currently cached (empty when no
/// index has ever been fetched — listings then render exactly as
/// they did before the index existed).
pub fn cached_components() -> HashMap<String, ComponentRecord> {
    let cache = load_cache();
    parse_bot_component_index(&cache.bot_index_json)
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

/// Fetch `bots.json` + `blocklist.json` + `bot-index.json` from
/// the catalog base and replace the last-good cache — per file:
/// a payload that fails to fetch or parse never replaces the
/// previous good one.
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
    // Fetch FIRST, lock only for the cache swap: a std MutexGuard
    // held across an await makes the future non-Send (and would
    // stall every other catalog reader for the whole fetch).
    let bots_fetch = http_get_text(&format!("{base}/bots.json")).await;
    let blocklist_fetch = http_get_text(&format!("{base}/blocklist.json")).await;
    let bot_index_fetch = http_get_text(&format!("{base}/bot-index.json")).await;
    let _guard = cache_lock();
    let mut cache = load_cache();
    match bots_fetch {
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
    match blocklist_fetch {
        Ok(text) => {
            if serde_json::from_str::<Value>(&text).is_ok() {
                cache.blocklist_json = text;
            }
        }
        Err(e) => report.errors.push(format!("blocklist.json: {e}")),
    }
    // The component index is descriptive data layered over the
    // index + packages: a catalog that predates it (or a failed
    // fetch) is not an error — the last-good copy stays, and
    // listings render without component data.
    if let Ok(text) = bot_index_fetch {
        let parses = serde_json::from_str::<Value>(&text)
            .map(|v| v.get("bots").and_then(Value::as_object).is_some())
            .unwrap_or(false);
        if parses {
            cache.bot_index_json = text;
        }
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
/// view fetches the package (see `package_detail`). Component
/// data from the generated index is layered on by
/// [`community_views`] when the index's pin matches the listing's.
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
        "keywords": entry.keywords,
        "domains": entry.domains,
    })
}

/// Layer one listing's component-index record onto its view —
/// but only when the record was generated from the listing's
/// current pin. The bundled skill names fill `skill_names` (so
/// list cards can show their includes line) and the full record
/// rides along as `components` for search + detail. A record
/// generated from any other pin is stale and ignored whole.
fn apply_components(view: &mut Value, entry: &BotIndexEntry, record: Option<&ComponentRecord>) {
    let Some(record) = record else { return };
    if record.sha256 != entry.sha256 {
        return;
    }
    let comps = &record.components;
    view["skill_names"] =
        json!(comps.skills.iter().map(|s| s.name.clone()).collect::<Vec<_>>());
    view["components"] = json!({
        "skills": comps
            .skills
            .iter()
            .map(|s| json!({ "name": s.name, "description": s.description }))
            .collect::<Vec<_>>(),
        "routines": comps.routines,
        "requires": comps.requires,
    });
}

/// Community views in index order, for the merged template list.
pub fn community_views(counts: &HashMap<String, u64>) -> Vec<Value> {
    let (entries, _blocklist) = cached_entries();
    let components = cached_components();
    entries
        .iter()
        .map(|e| {
            let mut view = community_view(e, counts.get(&e.key).copied().unwrap_or(0));
            apply_components(&mut view, e, components.get(&e.key));
            view
        })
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
use crate::server::{ApiError, JsonBody};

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
// Provenance store (§8.5): marketplace-installs.json
// ---------------------------------------------------------------------------

/// One content part of an installed package, with the hash pair
/// the updater lives by: `r` = the hash of the part in the
/// release the record describes, `w` = the hash of the local
/// part as last written by an install/update. `w` vs the CURRENT
/// local hash tells "the user edited this" — the Bot schema is
/// never touched for marketplace bookkeeping (§8.5).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PartStamp {
    pub r: String,
    pub w: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WithdrawalApplied {
    /// `WithdrawalEntry::event_hash` of the entry that was applied.
    pub hash: String,
    pub reason: String,
    pub at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InstallRecord {
    pub bot_id: String,
    pub key: String,
    pub version: String,
    pub installed_at: i64,
    pub package_sha256: String,
    pub author_handle: String,
    /// Part name → stamps. Parts: `instructions`, `display`,
    /// `denied_tools`, `skill:<name>`, `routine:<name>`. A part
    /// ABSENT from a newly fetched release was removed upstream.
    pub parts: std::collections::BTreeMap<String, PartStamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_update_check: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawal_applied: Option<WithdrawalApplied>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InstallsFile {
    #[serde(default)]
    pub installs: Vec<InstallRecord>,
}

static INSTALLS_LOCK: Mutex<()> = Mutex::new(());

fn installs_lock() -> std::sync::MutexGuard<'static, ()> {
    INSTALLS_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn installs_path() -> PathBuf {
    boom_home_dir().join(INSTALLS_FILE_NAME)
}

pub fn load_installs_at(path: &std::path::Path) -> InstallsFile {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return InstallsFile::default(),
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn load_installs() -> InstallsFile {
    load_installs_at(&installs_path())
}

pub fn save_installs_at(path: &std::path::Path, file: &InstallsFile) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(file)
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

pub fn save_installs(file: &InstallsFile) -> std::io::Result<()> {
    save_installs_at(&installs_path(), file)
}

/// Insert or replace the record for a bot id.
pub fn upsert_install_record(record: InstallRecord) {
    let _guard = installs_lock();
    let mut file = load_installs();
    file.installs.retain(|r| r.bot_id != record.bot_id);
    file.installs.push(record);
    if let Err(e) = save_installs(&file) {
        eprintln!("[boom-core] marketplace installs save failed: {e}");
    }
}

pub fn install_record_for_bot(bot_id: &str) -> Option<InstallRecord> {
    load_installs()
        .installs
        .into_iter()
        .find(|r| r.bot_id == bot_id)
}

fn hash_text(text: &str) -> String {
    sha256_hex(text.as_bytes())
}

/// Canonical hash of the "display" part (name/description/avatar)
/// — one builder for package and bot so r == w at install.
fn display_part_hash(name: &str, description: &str, variant: &str, color: &str) -> String {
    hash_text(
        &serde_json::to_string(&json!({
            "name": name,
            "description": description,
            "avatar_variant": variant,
            "avatar_color": color,
        }))
        .unwrap_or_default(),
    )
}

fn denied_part_hash(denied: &[String]) -> String {
    hash_text(&serde_json::to_string(&denied).unwrap_or_default())
}

/// Canonical form of a routine definition, shared by the package
/// side (r) and the installed-job side (w / current): name,
/// prompt, schedule, and — for event routines — only the trigger
/// KIND and channel name (a package can carry nothing else).
fn routine_canonical(
    name: &str,
    prompt: &str,
    schedule: &Option<CronSchedule>,
    trigger_channel: &Option<String>,
) -> Value {
    json!({
        "name": name,
        "prompt": prompt,
        "schedule": schedule,
        "trigger_channel": trigger_channel,
    })
}

fn routine_part_hash(
    name: &str,
    prompt: &str,
    schedule: &Option<CronSchedule>,
    trigger_channel: &Option<String>,
) -> String {
    hash_text(
        &serde_json::to_string(&routine_canonical(name, prompt, schedule, trigger_channel))
            .unwrap_or_default(),
    )
}

fn package_routine_hash(routine: &PackageRoutine) -> String {
    routine_part_hash(
        &routine.name,
        &routine.prompt,
        &routine.schedule,
        &routine.trigger.as_ref().map(|t| t.channel.clone()),
    )
}

fn job_routine_hash(job: &crate::tools::cron::CronJob) -> String {
    let channel = match &job.trigger {
        Some(crate::tools::cron::CronTrigger::ChannelMessage { channel, .. }) => {
            Some(channel.clone())
        }
        _ => None,
    };
    routine_part_hash(
        job.name.as_deref().unwrap_or(""),
        &job.prompt,
        &job.schedule,
        &channel,
    )
}

/// The part's CURRENT local hash for a live bot — the third value
/// of the update rule (§9): compared against the record's `w` it
/// tells whether the user edited the part since install/update.
/// `None` when the part no longer exists locally (bot gone,
/// skill removed, job deleted).
fn current_part_hash(
    storage: &dyn crate::server::state::Storage,
    home: &std::path::Path,
    bot_id: &str,
    part: &str,
) -> Option<String> {
    if part == "instructions" {
        let bot = storage.get_bot(bot_id)?;
        return Some(hash_text(&bot.system_prompt));
    }
    if part == "display" {
        let bot = storage.get_bot(bot_id)?;
        return Some(display_part_hash(
            &bot.name,
            &bot.description,
            bot.avatar_variant.as_deref().unwrap_or(""),
            bot.avatar_color.as_deref().unwrap_or(""),
        ));
    }
    if part == "denied_tools" {
        let bot = storage.get_bot(bot_id)?;
        return Some(denied_part_hash(&bot.denied_tools));
    }
    if let Some(name) = part.strip_prefix("skill:") {
        let path = crate::tools::bot_skills::bot_skills_root(bot_id)
            .join(name)
            .join("SKILL.md");
        let text = std::fs::read_to_string(path).ok()?;
        return Some(hash_text(&text));
    }
    if let Some(name) = part.strip_prefix("routine:") {
        let jobs = crate::tools::cron::list_jobs_at(home, Some(bot_id));
        let job = jobs
            .iter()
            .find(|j| j.name.as_deref() == Some(name))?;
        return Some(job_routine_hash(job));
    }
    None
}

// ---------------------------------------------------------------------------
// Install (§8.3–8.5)
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct InstallOutcome {
    pub bot: crate::server::state::Bot,
    pub record: InstallRecord,
}

/// Scan the package's text surfaces with the RECEIVER's shield
/// and the skill-import bundle scanner (§8.3 step 3b). Returns
/// the findings; the caller refuses on any Block-tier finding —
/// labels only, values never (§7's findings contract).
fn scan_package(
    pkg: &BotPackage,
    raw: &str,
) -> Vec<crate::tools::bot_skills::ReviewFinding> {
    let mut files = vec![crate::tools::bot_skills::BundleFile {
        path: "package.json".to_string(),
        content: raw.as_bytes().to_vec(),
    }];
    for skill in &pkg.skills {
        files.push(crate::tools::bot_skills::BundleFile {
            path: format!("skills/{}/SKILL.md", skill.name),
            content: skill.skill_md.as_bytes().to_vec(),
        });
    }
    crate::tools::bot_skills::scan_bundle(
        &files,
        &crate::security::secret_shield::shield(),
    )
}

/// Install a community package end to end (§8.3). Every step
/// that can fail runs before the bot exists where possible; any
/// failure after creation rolls the whole install back — no
/// partial bot, skills, or routines (§8.3 step 6).
pub async fn install_community_package(
    storage: &dyn crate::server::state::Storage,
    key: &str,
) -> Result<InstallOutcome, String> {
    let entry = cached_entry(key)
        .ok_or_else(|| format!("community listing not found: '{key}'"))?;
    let raw = get_package_raw(&entry).await?;
    let pkg = parse_bot_package(&raw)?;
    let (handle, slug) = split_listing_key(&entry.key)
        .ok_or_else(|| format!("bad listing key {}", entry.key))?;
    if pkg.key != slug || pkg.author.handle != handle || pkg.version != entry.version {
        return Err("package identity does not match its index entry".to_string());
    }

    // §8.3 step 3a: name resolution. `skill_names` point at the
    // shipped library and must resolve there; bundled skill names
    // must not shadow a shipped skill.
    for name in &pkg.skill_names {
        if crate::tools::skills::find_skill_dir(name).is_none() {
            return Err(format!(
                "skill_names entry '{name}' does not resolve to a shipped skill"
            ));
        }
    }
    for skill in &pkg.skills {
        if crate::tools::skills::find_skill_dir(&skill.name).is_some() {
            return Err(format!(
                "bundled skill '{}' shadows a shipped skill of the same name",
                skill.name
            ));
        }
    }

    // §8.3 step 3b: rescan with the receiver's own shield.
    let findings = scan_package(&pkg, &raw);
    let blocks: Vec<String> = findings
        .iter()
        .filter(|f| f.severity == crate::tools::bot_skills::FindingSeverity::Block)
        .map(|f| f.label.clone())
        .collect();
    if !blocks.is_empty() {
        return Err(format!(
            "install refused by the safety scan: {}",
            blocks.join("; ")
        ));
    }

    // §8.3 step 4: the bot itself — empty bindings, no provider
    // or model pin, no SSH hosts (NewBot has no such fields),
    // the package's refusals carried as the bot's own.
    let bot = storage
        .create_bot(crate::server::state::NewBot {
            name: pkg.name.clone(),
            description: pkg.description.clone(),
            system_prompt: pkg.instructions.clone(),
            avatar_emoji: "🤖".to_string(),
            avatar_variant: Some(pkg.avatar_variant.clone()),
            avatar_color: Some(pkg.avatar_color.clone()),
            allowed_tools: Some(vec![]),
            denied_tools: Some(pkg.denied_tools.clone()),
            channel_bindings: Some(vec![]),
            skill_names: pkg.skill_names.clone(),
            provider_id: None,
            model: None,
            template_key: Some(key.to_string()),
        })
        .map_err(|e| format!("create bot: {e:?}"))?;

    // From here on, failures roll back.
    let installed = install_parts(&bot, &pkg, key);
    match installed {
        Ok(parts) => {
            let record = InstallRecord {
                bot_id: bot.id.clone(),
                key: key.to_string(),
                version: pkg.version.clone(),
                installed_at: now_secs(),
                package_sha256: entry.sha256.clone(),
                author_handle: handle.to_string(),
                parts,
                last_update_check: None,
                withdrawal_applied: None,
            };
            upsert_install_record(record.clone());
            let install_count = super::bot_template_store::bump_install(key);
            let _ = install_count;
            // Born Super, like every creation path: apply the
            // package best-effort (this fn holds only the storage
            // handle, so it goes through the explicit-home core of
            // the Super Agent module) — a failure is logged, never
            // fails the install.
            let home = boom_home_dir();
            let agent_ids = crate::server::super_agent::registered_agent_ids_at(&home);
            let bot = match crate::server::super_agent::apply_super_agent_at(
                storage,
                &home,
                &bot.id,
                true,
                &agent_ids,
            ) {
                Ok((bot, _view)) => bot,
                Err(e) => {
                    eprintln!(
                        "[boom-core] super-agent apply for new bot '{}' failed: {e:?}",
                        bot.id
                    );
                    bot
                }
            };
            Ok(InstallOutcome { bot, record })
        }
        Err(e) => {
            rollback_install(storage, &bot.id);
            Err(e)
        }
    }
}

/// Steps 5 (skills + routines) of the install, after the bot
/// exists. On error the caller rolls back the whole install.
fn install_parts(
    bot: &crate::server::state::Bot,
    pkg: &BotPackage,
    key: &str,
) -> Result<std::collections::BTreeMap<String, PartStamp>, String> {
    let home = boom_home_dir();
    let mut parts: std::collections::BTreeMap<String, PartStamp> = Default::default();
    parts.insert(
        "instructions".to_string(),
        PartStamp {
            r: hash_text(&pkg.instructions),
            w: hash_text(&bot.system_prompt),
        },
    );
    parts.insert(
        "display".to_string(),
        PartStamp {
            r: display_part_hash(&pkg.name, &pkg.description, &pkg.avatar_variant, &pkg.avatar_color),
            w: display_part_hash(&bot.name, &bot.description, &pkg.avatar_variant, &pkg.avatar_color),
        },
    );
    parts.insert(
        "denied_tools".to_string(),
        PartStamp {
            r: denied_part_hash(&pkg.denied_tools),
            w: denied_part_hash(&bot.denied_tools),
        },
    );

    // Skills: through the SAME staged pipeline as interactive
    // imports, so marketplace skills are ordinary custom skills
    // with a provenance stamp in their meta — nothing second-class
    // (§8.3 step 5). install_staged lands them disabled.
    let source_label = format!("marketplace:{key}@{}", pkg.version);
    for skill in &pkg.skills {
        install_one_skill(&bot.id, skill, &source_label)?;
        let installed_text = std::fs::read_to_string(
            crate::tools::bot_skills::bot_skills_root(&bot.id)
                .join(&skill.name)
                .join("SKILL.md"),
        )
        .map_err(|e| format!("read back skill '{}': {e}", skill.name))?;
        parts.insert(
            format!("skill:{}", skill.name),
            PartStamp {
                r: hash_text(&skill.skill_md),
                w: hash_text(&installed_text),
            },
        );
    }

    // Routines: created switched off (§5.6) — enabled + paused,
    // the state the Routines panel's switch controls (see
    // cron::add_job_paused_at). Event-triggered ones additionally
    // land in Observe, the conservative accept mode.
    let now_ms = now_secs() * 1000;
    for routine in &pkg.routines {
        let job = create_package_routine(&home, &bot.id, routine, now_ms)?;
        parts.insert(
            format!("routine:{}", routine.name),
            PartStamp {
                r: package_routine_hash(routine),
                w: job_routine_hash(&job),
            },
        );
    }
    Ok(parts)
}

/// Undo a failed (or being-replaced) install: routines first,
/// then skills, then the bot, then the provenance record.
fn rollback_install(storage: &dyn crate::server::state::Storage, bot_id: &str) {
    let home = boom_home_dir();
    for job in crate::tools::cron::list_jobs_at(&home, Some(bot_id)) {
        let _ = crate::tools::cron::remove_job_at(&home, &job.id);
    }
    for skill in crate::tools::bot_skills::list_custom_skills(bot_id) {
        let _ = crate::tools::bot_skills::remove_custom_skill(bot_id, &skill.name);
    }
    let _ = storage.delete_bot(bot_id);
    let _guard = installs_lock();
    let mut file = load_installs();
    file.installs.retain(|r| r.bot_id != bot_id);
    let _ = save_installs(&file);
}

/// `POST /api/bot-templates/use-community` `{key}` — the full
/// community install (§8.3). A body route (not `/{key}/use`)
/// because the listing key contains a slash.
pub async fn use_community_bot_template(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<(axum::http::StatusCode, AxumJson<Value>), ApiError> {
    let key = body
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("key is required"))?
        .to_string();
    let outcome = install_community_package(state.storage.as_ref(), &key)
        .await
        .map_err(ApiError::bad_request)?;
    let install_count = super::bot_template_store::load_index()
        .install_counts
        .get(&key)
        .copied()
        .unwrap_or(0);
    Ok((
        axum::http::StatusCode::CREATED,
        AxumJson(json!({
            "ok": true,
            "bot": outcome.bot,
            "template_key": key,
            "install_count": install_count,
        })),
    ))
}

// ---------------------------------------------------------------------------
// Export / publish (§6 steps 2–5)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
pub struct ExportOptions {
    pub handle: String,
    pub author_name: Option<String>,
    pub slug: Option<String>,
    pub version: Option<String>,
    pub license: Option<String>,
    pub category: Option<String>,
}

/// What the Share dialog renders after a successful export —
/// everything precomputed server-side (package text, the index
/// entry with its SHA-256 pin, the stripped-items report), so the
/// desktop copies/downloads rather than derives (§6 step 5).
#[derive(Debug, Serialize)]
pub struct ExportOutcome {
    pub package: BotPackage,
    pub package_text: String,
    pub package_path: String,
    pub bots_json_entry: Value,
    pub bots_json_entry_text: String,
    pub sha256: String,
    /// Scan findings of Warn tier, labels only.
    pub warnings: Vec<String>,
    pub report: ExportReport,
}

#[derive(Debug, Serialize)]
pub struct ExportReport {
    pub skills_included: usize,
    pub routines_included: usize,
    /// What was stripped, with counts — the dialog prints these
    /// as the "what did NOT travel" checklist (§6 step 5).
    pub memory_facts_stripped: usize,
    pub channel_bindings_stripped: usize,
    pub provider_model_stripped: bool,
    pub ssh_hosts_stripped: usize,
    pub external_agents_stripped: usize,
    /// Webhook routines cannot travel (§5.6); they are left
    /// behind and named here.
    pub webhook_routines_skipped: Vec<String>,
    /// Email routines cannot travel either (they point at the
    /// author's own mailbox account); left behind and named here.
    pub email_routines_skipped: Vec<String>,
    /// Web-change routines cannot travel either (they would make
    /// the installer's machine poll the author's watch targets);
    /// left behind and named here.
    pub web_change_routines_skipped: Vec<String>,
    /// Location routines cannot travel either (their places are
    /// the author's own places); left behind and named here.
    pub location_routines_skipped: Vec<String>,
    /// Jobs whose delivery target was dropped (§5.6: a delivery
    /// target names the author's chats).
    pub routine_delivery_dropped: usize,
    /// The source bot was deleted (or never recorded): the
    /// package carries the template alone.
    pub source_bot_missing: bool,
}

fn slugify_for_package(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true; // suppresses a leading dash
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out.chars().take(64).collect()
}

/// Assemble + scan + pin a community package for one locally
/// published template (§6 steps 2–5). A Block finding in the
/// seller-side scan stops the export before anything leaves the
/// machine. The result is not published anywhere by this call —
/// the doors (guided/manual) are the user's hands (§3).
pub fn export_bot_package(
    storage: &dyn crate::server::state::Storage,
    template_key: &str,
    opts: &ExportOptions,
) -> Result<ExportOutcome, String> {
    let template = super::bot_template_store::find_user_template(template_key)
        .ok_or_else(|| format!("local template not found: '{template_key}'"))?;
    let handle = opts.handle.trim().to_string();
    if !valid_handle(&handle) {
        return Err(format!(
            "'{handle}' is not a GitHub username shape — the listing key is gh-<handle>/<slug>"
        ));
    }
    let slug = opts
        .slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| slugify_for_package(&template.name));
    if !valid_slug(&slug) {
        return Err(format!(
            "slug '{slug}' is not a valid listing slug (lowercase letters, digits, single hyphens)"
        ));
    }
    let category = opts
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&template.category)
        .to_string();
    if !BOT_CATEGORIES.contains(&category.as_str()) {
        return Err(format!(
            "category '{category}' is not one of the catalog categories"
        ));
    }
    let license = opts
        .license
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("MIT")
        .to_string();
    let author_name = opts
        .author_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let a = template.author.trim();
            if a.is_empty() || a == "You" {
                None
            } else {
                Some(a.to_string())
            }
        })
        .unwrap_or_else(|| handle.clone());

    let home = boom_home_dir();
    let source_bot = template
        .source_bot_id
        .as_deref()
        .and_then(|id| storage.get_bot(id));
    let source_bot_missing = source_bot.is_none();

    // Bundled skills: every custom skill of the source bot,
    // SKILL.md text only (OPEN-5). Routines: the source bot's
    // non-webhook jobs.
    let mut bundled: Vec<BundledSkill> = Vec::new();
    let mut report = ExportReport {
        skills_included: 0,
        routines_included: 0,
        memory_facts_stripped: 0,
        channel_bindings_stripped: 0,
        provider_model_stripped: false,
        ssh_hosts_stripped: 0,
        external_agents_stripped: 0,
        webhook_routines_skipped: vec![],
        email_routines_skipped: vec![],
        web_change_routines_skipped: vec![],
        location_routines_skipped: vec![],
        routine_delivery_dropped: 0,
        source_bot_missing,
    };
    let mut routines: Vec<PackageRoutine> = Vec::new();
    let mut requires: Vec<String> = Vec::new();
    if let Some(bot) = &source_bot {
        report.memory_facts_stripped = crate::tools::memory::facts_for(&bot.id).len();
        report.channel_bindings_stripped = bot.channel_bindings.len();
        report.provider_model_stripped = bot.provider_id.is_some() || bot.model.is_some();
        report.ssh_hosts_stripped = bot.ssh_host_ids.len();
        report.external_agents_stripped = bot.external_agent_ids.len();
        for binding in &bot.channel_bindings {
            let channel = binding.split(':').next().unwrap_or("").trim().to_string();
            if !channel.is_empty() && !requires.contains(&channel) {
                requires.push(channel);
            }
        }
        for skill in crate::tools::bot_skills::list_custom_skills(&bot.id) {
            let path = crate::tools::bot_skills::bot_skills_root(&bot.id)
                .join(&skill.name)
                .join("SKILL.md");
            match std::fs::read_to_string(&path) {
                Ok(text) => bundled.push(BundledSkill {
                    name: skill.name.clone(),
                    skill_md: text,
                }),
                Err(e) => {
                    return Err(format!(
                        "cannot read custom skill '{}' for export: {e}",
                        skill.name
                    ))
                }
            }
        }
        for job in crate::tools::cron::list_jobs_at(&home, Some(&bot.id)) {
            let job_name = job
                .name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| "Routine".to_string());
            match &job.trigger {
                Some(crate::tools::cron::CronTrigger::Webhook { .. }) => {
                    report.webhook_routines_skipped.push(job_name);
                }
                Some(crate::tools::cron::CronTrigger::Email { .. }) => {
                    report.email_routines_skipped.push(job_name);
                }
                Some(crate::tools::cron::CronTrigger::WebChange { .. }) => {
                    report.web_change_routines_skipped.push(job_name);
                }
                Some(crate::tools::cron::CronTrigger::Location { .. }) => {
                    report.location_routines_skipped.push(job_name);
                }
                Some(crate::tools::cron::CronTrigger::ChannelMessage { channel, .. }) => {
                    if job.deliver_to.is_some() {
                        report.routine_delivery_dropped += 1;
                    }
                    routines.push(PackageRoutine {
                        name: job_name,
                        prompt: job.prompt.clone(),
                        schedule: None,
                        trigger: Some(PackageTrigger {
                            trigger: "channel_message".to_string(),
                            channel: channel.clone(),
                        }),
                    });
                }
                None => {
                    if job.deliver_to.is_some() {
                        report.routine_delivery_dropped += 1;
                    }
                    routines.push(PackageRoutine {
                        name: job_name,
                        prompt: job.prompt.clone(),
                        schedule: job.schedule.clone(),
                        trigger: None,
                    });
                }
            }
        }
    }
    report.skills_included = bundled.len();
    report.routines_included = routines.len();
    if bundled.len() > 10 || routines.len() > 10 {
        return Err(format!(
            "the package would carry {} skills and {} routines — the format caps both at 10",
            bundled.len(),
            routines.len()
        ));
    }
    let bundled_names: std::collections::HashSet<&str> =
        bundled.iter().map(|s| s.name.as_str()).collect();
    let skill_names: Vec<String> = template
        .skill_names
        .iter()
        .filter(|n| !bundled_names.contains(n.as_str()))
        .cloned()
        .collect();

    // Version discipline (§6 step 2): an explicit version wins;
    // otherwise a re-export of the same listing bumps the patch,
    // and a first export starts at 1.0.0.
    let version = match opts
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(v) => {
            if parse_semver(v).is_none() {
                return Err(format!("version '{v}' is not semver (want e.g. 1.0.0)"));
            }
            v.to_string()
        }
        None => {
            let cache = load_cache();
            match cache.exports.get(template_key) {
                Some(rec) if rec.handle == handle && rec.slug == slug => {
                    let (maj, min, pat) = parse_semver(&rec.version).unwrap_or((1, 0, 0));
                    format!("{maj}.{min}.{}", pat + 1)
                }
                _ => "1.0.0".to_string(),
            }
        }
    };

    let pkg = BotPackage {
        format: "boom.bot-package".to_string(),
        format_version: 1,
        key: slug.clone(),
        version: version.clone(),
        name: template.name.clone(),
        description: template.description.clone(),
        instructions: template.instructions.clone(),
        avatar_variant: template.avatar_variant.clone(),
        avatar_color: template.avatar_color.clone(),
        denied_tools: template.denied_tools.clone(),
        allowed_tools: vec![],
        skill_names,
        skills: bundled,
        routines,
        requires,
        author: PackageAuthor {
            handle: handle.clone(),
            name: author_name,
            url: Some(format!("https://github.com/{handle}")),
        },
        category,
        license: license.clone(),
        price: PackagePrice {
            amount: 0,
            currency: "USD".to_string(),
        },
        example: None,
        does: None,
        does_not: None,
    };

    // Local re-validation with the very parser the catalog CI and
    // receivers run — an export that would fail there fails here.
    let package_text = serde_json::to_string_pretty(&pkg)
        .map_err(|e| format!("serialize package: {e}"))?;
    parse_bot_package(&package_text)?;

    // §6 step 4: the seller-side scan, before anything leaves.
    let findings = scan_package(&pkg, &package_text);
    let blocks: Vec<String> = findings
        .iter()
        .filter(|f| f.severity == crate::tools::bot_skills::FindingSeverity::Block)
        .map(|f| f.label.clone())
        .collect();
    if !blocks.is_empty() {
        return Err(format!(
            "export blocked by the safety scan: {}",
            blocks.join("; ")
        ));
    }
    let warnings: Vec<String> = findings
        .iter()
        .filter(|f| f.severity == crate::tools::bot_skills::FindingSeverity::Warn)
        .map(|f| f.label.clone())
        .collect();

    let sha256 = sha256_hex(package_text.as_bytes());
    let key = listing_key(&handle, &slug);
    let package_path = format!("packages/{handle}/{slug}.json");
    let entry = json!({
        "key": key,
        "name": pkg.name,
        "author": { "handle": handle, "name": pkg.author.name },
        "description": pkg.description,
        "category": pkg.category,
        "version": pkg.version,
        "license": pkg.license,
        "price": { "amount": 0, "currency": "USD" },
        "package": package_path,
        "sha256": sha256,
        "featured": false,
        // Discovery slots, empty for the seller to fill before
        // submitting: terms that should find this listing in
        // Marketplace search, and the hosts that suggest it when
        // a user pastes a link. Optional — the gate caps and
        // shape-checks them when present.
        "keywords": [],
        "domains": [],
    });
    let bots_json_entry_text = serde_json::to_string_pretty(&entry)
        .map_err(|e| format!("serialize index entry: {e}"))?;

    // Remember the export so the next one bumps (§6 step 2).
    {
        let _guard = cache_lock();
        let mut cache = load_cache();
        cache.exports.insert(
            template_key.to_string(),
            ExportRecord {
                slug: slug.clone(),
                handle: handle.clone(),
                version: version.clone(),
            },
        );
        let _ = save_cache(&cache);
    }

    Ok(ExportOutcome {
        package: pkg,
        package_text,
        package_path,
        bots_json_entry: entry,
        bots_json_entry_text,
        sha256,
        warnings,
        report,
    })
}

/// `POST /api/bot-templates/export-package` — assemble + scan +
/// pin a community package for a locally published template
/// (§6). Body: `{key, handle, author_name?, slug?, version?,
/// license?, category?}` where `key` is the LOCAL template key.
pub async fn export_bot_template_package(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<AxumJson<Value>, ApiError> {
    let get = |k: &str| {
        body.get(k)
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let key = get("key")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError::bad_request("key (local template key) is required"))?;
    let handle = get("handle")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError::bad_request("handle (your GitHub username) is required"))?;
    let opts = ExportOptions {
        handle,
        author_name: get("author_name"),
        slug: get("slug"),
        version: get("version"),
        license: get("license"),
        category: get("category"),
    };
    let outcome = export_bot_package(state.storage.as_ref(), &key, &opts)
        .map_err(ApiError::bad_request)?;
    Ok(AxumJson(
        serde_json::to_value(&outcome).map_err(|e| {
            ApiError::new(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                format!("serialize export: {e}"),
            )
        })?,
    ))
}

// ---------------------------------------------------------------------------
// Withdrawal sweep (§10)
// ---------------------------------------------------------------------------

/// Apply the catalog's `bots` blocklist to installed machines.
/// Runs on every catalog refresh — the moment the app learns of
/// a withdrawal. Per install record whose (key, version) is
/// covered: the package's bundled skills are switched OFF and
/// its routines PAUSED; the bot and its instructions are never
/// touched. The application is stamped with the blocklist
/// entry's event hash, so it happens ONCE per withdrawal event:
/// if the owner re-enables a skill it stays on, until a NEW
/// entry (different hash) for the same key appears.
pub fn apply_withdrawal_sweep(storage: Option<&dyn crate::server::state::Storage>) {
    let (_entries, blocklist) = cached_entries();
    if blocklist.is_empty() {
        return;
    }
    let _guard = installs_lock();
    let mut file = load_installs();
    let mut changed = false;
    if let Some(storage) = storage {
        let before = file.installs.len();
        file.installs
            .retain(|r| storage.get_bot(&r.bot_id).is_some());
        changed = file.installs.len() != before;
    }
    let home = boom_home_dir();
    for record in &mut file.installs {
        for entry in &blocklist {
            if !entry.covers(&record.key, &record.version) {
                continue;
            }
            let hash = entry.event_hash();
            if record
                .withdrawal_applied
                .as_ref()
                .map(|a| a.hash.as_str())
                == Some(hash.as_str())
            {
                continue; // this event already applied — owner's re-enables stand
            }
            let skill_names: Vec<String> = record
                .parts
                .keys()
                .filter_map(|p| p.strip_prefix("skill:").map(str::to_string))
                .collect();
            for name in &skill_names {
                let _ = crate::tools::bot_skills::set_custom_skill_enabled(
                    &record.bot_id, name, false,
                );
            }
            let routine_names: Vec<String> = record
                .parts
                .keys()
                .filter_map(|p| p.strip_prefix("routine:").map(str::to_string))
                .collect();
            if !routine_names.is_empty() {
                let jobs = crate::tools::cron::list_jobs_at(&home, Some(&record.bot_id));
                for job in &jobs {
                    if job.name.as_ref().is_some_and(|n| routine_names.contains(n)) {
                        let _ = crate::tools::cron::update_job_at(
                            &home,
                            &job.id,
                            &crate::tools::cron::CronJobPatch {
                                paused: Some(true),
                                ..Default::default()
                            },
                        );
                    }
                }
            }
            record.withdrawal_applied = Some(WithdrawalApplied {
                hash,
                reason: entry.reason.clone(),
                at: now_secs(),
            });
            changed = true;
        }
    }
    if changed {
        if let Err(e) = save_installs(&file) {
            eprintln!("[boom-core] withdrawal sweep save failed: {e}");
        }
    }
}

// ---------------------------------------------------------------------------
// Updates (§9)
// ---------------------------------------------------------------------------

/// The newer index entry for an install record, when the catalog
/// now carries a strictly greater version.
pub fn pending_update_entry(record: &InstallRecord) -> Option<BotIndexEntry> {
    let entry = cached_entry(&record.key)?;
    let new = parse_semver(&entry.version)?;
    let old = parse_semver(&record.version)?;
    (new > old).then_some(entry)
}

/// Release-side part hashes of a package — the `r` values an
/// update would move to.
fn release_part_hashes(pkg: &BotPackage) -> std::collections::BTreeMap<String, String> {
    let mut parts = std::collections::BTreeMap::new();
    parts.insert("instructions".to_string(), hash_text(&pkg.instructions));
    parts.insert(
        "display".to_string(),
        display_part_hash(&pkg.name, &pkg.description, &pkg.avatar_variant, &pkg.avatar_color),
    );
    parts.insert(
        "denied_tools".to_string(),
        denied_part_hash(&pkg.denied_tools),
    );
    for skill in &pkg.skills {
        parts.insert(format!("skill:{}", skill.name), hash_text(&skill.skill_md));
    }
    for routine in &pkg.routines {
        parts.insert(
            format!("routine:{}", routine.name),
            package_routine_hash(routine),
        );
    }
    parts
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PartDecision {
    /// Publisher changed it, user didn't → take the new release.
    Apply,
    /// Nothing to do (publisher didn't change it).
    Unchanged,
    /// Publisher changed it but the user edited it → keep local.
    KeptUserEdit,
    /// Only in the new release.
    New,
    /// Only in the install record (removed upstream).
    Removed,
}

fn decide_part(
    stamp: Option<&PartStamp>,
    release_hash: Option<&String>,
    current: Option<&String>,
) -> PartDecision {
    match (stamp, release_hash) {
        (None, Some(_)) => PartDecision::New,
        (Some(_), None) => PartDecision::Removed,
        (Some(stamp), Some(new_r)) => {
            if *new_r == stamp.r {
                PartDecision::Unchanged
            } else if current.map(String::as_str) == Some(stamp.w.as_str()) {
                PartDecision::Apply
            } else {
                PartDecision::KeptUserEdit
            }
        }
        (None, None) => PartDecision::Unchanged,
    }
}

/// Whether a routine job is currently switched ON by its owner
/// (the panel's switch: enabled and not paused).
fn routine_is_on(job: &crate::tools::cron::CronJob) -> bool {
    job.enabled && !job.paused
}

fn skill_is_enabled(bot_id: &str, name: &str) -> bool {
    crate::tools::bot_skills::list_custom_skills(bot_id)
        .iter()
        .find(|s| s.name == name)
        .map(|s| s.enabled)
        .unwrap_or(false)
}

/// The per-part preview behind the update dialog (§9): computed
/// from the verified new package, the provenance stamps, and the
/// live local hashes — no state changes.
pub async fn marketplace_update_preview(
    storage: &dyn crate::server::state::Storage,
    bot_id: &str,
) -> Result<Value, String> {
    let record = install_record_for_bot(bot_id)
        .ok_or_else(|| "this bot was not installed from the marketplace".to_string())?;
    let entry = pending_update_entry(&record)
        .ok_or_else(|| "no update is available for this bot".to_string())?;
    let pkg = get_package(&entry).await?;
    let release = release_part_hashes(&pkg);
    let home = boom_home_dir();
    let mut parts: Vec<Value> = Vec::new();
    let mut all: std::collections::BTreeSet<String> = Default::default();
    all.extend(release.keys().cloned());
    all.extend(record.parts.keys().cloned());
    for part in all {
        let stamp = record.parts.get(&part);
        let new_r = release.get(&part);
        let current = current_part_hash(storage, &home, bot_id, &part);
        let decision = decide_part(stamp, new_r, current.as_ref());
        let status = match decision {
            PartDecision::Apply => "apply",
            PartDecision::Unchanged => "unchanged",
            PartDecision::KeptUserEdit => "kept_user_edit",
            PartDecision::New => "new",
            PartDecision::Removed => "removed",
        };
        parts.push(json!({
            "part": part,
            "status": status,
            "publisher_changed": stamp.is_some() && new_r.is_some() && new_r != stamp.map(|s| &s.r),
            "user_edited": stamp.is_some() && current.as_ref() != stamp.map(|s| &s.w),
        }));
    }
    Ok(json!({
        "key": record.key,
        "from_version": record.version,
        "to_version": entry.version,
        "parts": parts,
    }))
}

/// Apply an update (§9): the new package is fetched, verified,
/// and rescanned first (a Block finding refuses the whole
/// update); then each part follows the table — publisher-changed
/// AND user-untouched parts move, edited parts are kept and
/// reported, switch states are never changed by an update, new
/// skills arrive disabled, and parts removed upstream are
/// disabled + flagged when the owner had them on, removed when
/// they never did.
pub async fn apply_marketplace_update(
    storage: &dyn crate::server::state::Storage,
    bot_id: &str,
) -> Result<Value, String> {
    let mut record = install_record_for_bot(bot_id)
        .ok_or_else(|| "this bot was not installed from the marketplace".to_string())?;
    let entry = pending_update_entry(&record)
        .ok_or_else(|| "no update is available for this bot".to_string())?;
    let raw = get_package_raw(&entry).await?;
    let pkg = parse_bot_package(&raw)?;
    let (handle, slug) = split_listing_key(&entry.key)
        .ok_or_else(|| format!("bad listing key {}", entry.key))?;
    if pkg.key != slug || pkg.author.handle != handle || pkg.version != entry.version {
        return Err("package identity does not match its index entry".to_string());
    }
    let findings = scan_package(&pkg, &raw);
    let blocks: Vec<String> = findings
        .iter()
        .filter(|f| f.severity == crate::tools::bot_skills::FindingSeverity::Block)
        .map(|f| f.label.clone())
        .collect();
    if !blocks.is_empty() {
        return Err(format!(
            "update refused by the safety scan: {}",
            blocks.join("; ")
        ));
    }
    if storage.get_bot(bot_id).is_none() {
        return Err("the installed bot no longer exists".to_string());
    }

    let home = boom_home_dir();
    let release = release_part_hashes(&pkg);
    let mut applied: Vec<String> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    let mut flagged: Vec<String> = Vec::new();

    // -- Scalar parts (instructions / display / denied_tools) --
    for part in ["instructions", "display", "denied_tools"] {
        let stamp = record.parts.get(part).cloned();
        let new_r = release.get(part);
        let current = current_part_hash(storage, &home, bot_id, part);
        match decide_part(stamp.as_ref(), new_r, current.as_ref()) {
            PartDecision::Apply => {
                let patch = match part {
                    "instructions" => json!({ "system_prompt": pkg.instructions }),
                    "display" => json!({
                        "name": pkg.name,
                        "description": pkg.description,
                        "avatar_variant": pkg.avatar_variant,
                        "avatar_color": pkg.avatar_color,
                    }),
                    _ => json!({ "denied_tools": pkg.denied_tools }),
                };
                let patch_map = patch
                    .as_object()
                    .cloned()
                    .ok_or_else(|| "internal: patch is not an object".to_string())?;
                storage
                    .update_bot(bot_id, &patch_map)
                    .map_err(|e| format!("update bot part {part}: {e:?}"))?;
                record.parts.insert(
                    part.to_string(),
                    PartStamp {
                        r: new_r.cloned().unwrap_or_default(),
                        w: new_r.cloned().unwrap_or_default(),
                    },
                );
                applied.push(part.to_string());
            }
            PartDecision::KeptUserEdit => {
                skipped.push(json!({ "part": part, "reason": "edited locally" }));
            }
            _ => {}
        }
    }

    // -- Skills --
    let source_label = format!("marketplace:{}@{}", record.key, pkg.version);
    for skill in &pkg.skills {
        let part = format!("skill:{}", skill.name);
        let stamp = record.parts.get(&part).cloned();
        let new_r = release.get(&part);
        let current = current_part_hash(storage, &home, bot_id, &part);
        match decide_part(stamp.as_ref(), new_r, current.as_ref()) {
            PartDecision::New => {
                install_one_skill(bot_id, skill, &source_label)?;
                record.parts.insert(
                    part.clone(),
                    PartStamp {
                        r: hash_text(&skill.skill_md),
                        w: hash_text(&skill.skill_md),
                    },
                );
                applied.push(part);
            }
            PartDecision::Apply => {
                let was_enabled = skill_is_enabled(bot_id, &skill.name);
                let _ = crate::tools::bot_skills::remove_custom_skill(bot_id, &skill.name);
                install_one_skill(bot_id, skill, &source_label)?;
                if was_enabled {
                    crate::tools::bot_skills::set_custom_skill_enabled(bot_id, &skill.name, true)
                        .map_err(|e| format!("restore skill '{}' state: {e}", skill.name))?;
                }
                record.parts.insert(
                    part.clone(),
                    PartStamp {
                        r: hash_text(&skill.skill_md),
                        w: hash_text(&skill.skill_md),
                    },
                );
                applied.push(part);
            }
            PartDecision::KeptUserEdit => {
                skipped.push(json!({ "part": part, "reason": "edited locally" }));
            }
            _ => {}
        }
    }
    // Skills removed upstream.
    let removed_skills: Vec<String> = record
        .parts
        .keys()
        .filter(|p| {
            p.starts_with("skill:")
                && !pkg.skills.iter().any(|s| format!("skill:{}", s.name) == **p)
        })
        .cloned()
        .collect();
    for part in removed_skills {
        let name = part.trim_start_matches("skill:").to_string();
        let exists = crate::tools::bot_skills::list_custom_skills(bot_id)
            .iter()
            .any(|s| s.name == name);
        if exists && skill_is_enabled(bot_id, &name) {
            // Had it on: switch off + flag, never delete (§9).
            crate::tools::bot_skills::set_custom_skill_enabled(bot_id, &name, false)
                .map_err(|e| format!("disable removed skill '{name}': {e}"))?;
            flagged.push(part.clone());
        } else if exists {
            let _ = crate::tools::bot_skills::remove_custom_skill(bot_id, &name);
            applied.push(part.clone());
        }
        record.parts.remove(&part);
    }

    // -- Routines --
    let now_ms = now_secs() * 1000;
    for routine in &pkg.routines {
        let part = format!("routine:{}", routine.name);
        let stamp = record.parts.get(&part).cloned();
        let new_r = release.get(&part);
        let current = current_part_hash(storage, &home, bot_id, &part);
        match decide_part(stamp.as_ref(), new_r, current.as_ref()) {
            PartDecision::New => {
                let job = create_package_routine(&home, bot_id, routine, now_ms)?;
                record.parts.insert(
                    part.clone(),
                    PartStamp {
                        r: package_routine_hash(routine),
                        w: job_routine_hash(&job),
                    },
                );
                applied.push(part);
            }
            PartDecision::Apply => {
                let old = crate::tools::cron::list_jobs_at(&home, Some(bot_id))
                    .into_iter()
                    .find(|j| j.name.as_deref() == Some(routine.name.as_str()));
                let (was_on, old_mode) = match &old {
                    Some(j) => (routine_is_on(j), j.accept_mode),
                    None => (false, crate::tools::cron::AcceptMode::Auto),
                };
                if let Some(j) = &old {
                    let _ = crate::tools::cron::remove_job_at(&home, &j.id);
                }
                let job = create_package_routine(&home, bot_id, routine, now_ms)?;
                if job.trigger.is_some() {
                    let _ = crate::tools::cron::set_accept_mode_at(&home, &job.id, old_mode);
                }
                if was_on {
                    let _ = crate::tools::cron::update_job_at(
                        &home,
                        &job.id,
                        &crate::tools::cron::CronJobPatch {
                            paused: Some(false),
                            ..Default::default()
                        },
                    );
                }
                let current_job = crate::tools::cron::list_jobs_at(&home, Some(bot_id))
                    .into_iter()
                    .find(|j| j.id == job.id)
                    .unwrap_or(job);
                record.parts.insert(
                    part.clone(),
                    PartStamp {
                        r: package_routine_hash(routine),
                        w: job_routine_hash(&current_job),
                    },
                );
                applied.push(part);
            }
            PartDecision::KeptUserEdit => {
                skipped.push(json!({ "part": part, "reason": "edited locally" }));
            }
            _ => {}
        }
    }
    // Routines removed upstream (mirror of the skill rule).
    let removed_routines: Vec<String> = record
        .parts
        .keys()
        .filter(|p| {
            p.starts_with("routine:")
                && !pkg.routines.iter().any(|r| format!("routine:{}", r.name) == **p)
        })
        .cloned()
        .collect();
    for part in removed_routines {
        let name = part.trim_start_matches("routine:").to_string();
        let job = crate::tools::cron::list_jobs_at(&home, Some(bot_id))
            .into_iter()
            .find(|j| j.name.as_deref() == Some(name.as_str()));
        if let Some(job) = job {
            if routine_is_on(&job) {
                crate::tools::cron::update_job_at(
                    &home,
                    &job.id,
                    &crate::tools::cron::CronJobPatch {
                        paused: Some(true),
                        ..Default::default()
                    },
                )
                .map_err(|e| format!("pause removed routine '{name}': {e}"))?;
                flagged.push(part.clone());
            } else {
                let _ = crate::tools::cron::remove_job_at(&home, &job.id);
                applied.push(part.clone());
            }
        }
        record.parts.remove(&part);
    }

    record.version = entry.version.clone();
    record.package_sha256 = entry.sha256.clone();
    record.last_update_check = Some(now_secs());
    upsert_install_record(record);
    Ok(json!({
        "applied": applied,
        "skipped": skipped,
        "flagged": flagged,
        "version": entry.version,
    }))
}

/// Install one bundled skill through the staged pipeline (lands
/// disabled, provenance-stamped) — shared by install and update.
fn install_one_skill(bot_id: &str, skill: &BundledSkill, source_label: &str) -> Result<(), String> {
    let bundle = crate::tools::bot_skills::SkillBundle {
        folder_name: Some(skill.name.clone()),
        files: vec![crate::tools::bot_skills::BundleFile {
            path: "SKILL.md".to_string(),
            content: skill.skill_md.as_bytes().to_vec(),
        }],
        skipped: vec![],
    };
    let outcome = crate::tools::bot_skills::stage_preview(
        bot_id,
        vec![bundle],
        source_label,
        &crate::security::secret_shield::shield(),
    );
    if !outcome.rejected.is_empty() {
        let labels: Vec<String> = outcome
            .rejected
            .iter()
            .flat_map(|r| r.findings.iter().map(|f| f.label.clone()))
            .collect();
        return Err(format!(
            "skill '{}' refused: {}",
            skill.name,
            labels.join("; ")
        ));
    }
    let preview_id = outcome
        .preview_id
        .ok_or_else(|| format!("skill '{}' produced no staged preview", skill.name))?;
    crate::tools::bot_skills::install_staged(bot_id, &preview_id, &skill.name)
        .map_err(|e| format!("install skill '{}': {e}", skill.name))?;
    Ok(())
}

/// Create one package routine (switched off; Observe for event
/// triggers) — shared by install and update.
fn create_package_routine(
    home: &std::path::Path,
    bot_id: &str,
    routine: &PackageRoutine,
    now_ms: i64,
) -> Result<crate::tools::cron::CronJob, String> {
    let trigger = routine.trigger.as_ref().map(|t| {
        crate::tools::cron::CronTrigger::ChannelMessage {
            channel: t.channel.clone(),
            chat_id: None,
            sender: None,
            keyword: None,
            allow_bot_messages: false,
        }
    });
    let job = crate::tools::cron::add_job_paused_at(
        home,
        bot_id,
        Some(&routine.name),
        &routine.prompt,
        routine.schedule.clone(),
        trigger,
        now_ms,
    )
    .map_err(|e| format!("create routine '{}': {e}", routine.name))?;
    if job.trigger.is_some() {
        crate::tools::cron::set_accept_mode_at(
            home,
            &job.id,
            crate::tools::cron::AcceptMode::Observe,
        )
        .map_err(|e| format!("set routine '{}' observe mode: {e}", routine.name))?;
    }
    Ok(job)
}

// ---------------------------------------------------------------------------
// Bot-panel marketplace info + update handlers (§9)
// ---------------------------------------------------------------------------

/// `GET /api/bots/{id}/marketplace` — provenance + pending update
/// + withdrawal state for one bot, for its panel.
pub async fn get_bot_marketplace(
    State(_state): State<AppState>,
    axum::extract::Path(bot_id): axum::extract::Path<String>,
) -> Result<AxumJson<Value>, ApiError> {
    let Some(mut record) = install_record_for_bot(&bot_id) else {
        return Ok(AxumJson(json!({ "installed": false })));
    };
    record.last_update_check = Some(now_secs());
    upsert_install_record(record.clone());
    let update = pending_update_entry(&record);
    Ok(AxumJson(json!({
        "installed": true,
        "key": record.key,
        "version": record.version,
        "author_handle": record.author_handle,
        "installed_at": record.installed_at,
        "update_available": update.map(|e| e.version),
        "withdrawal": record.withdrawal_applied.map(|w| json!({
            "reason": w.reason,
            "at": w.at,
        })),
    })))
}

/// `GET /api/bots/{id}/marketplace-update` — the per-part preview
/// for the update confirmation dialog.
pub async fn get_bot_marketplace_update(
    State(state): State<AppState>,
    axum::extract::Path(bot_id): axum::extract::Path<String>,
) -> Result<AxumJson<Value>, ApiError> {
    let preview = marketplace_update_preview(state.storage.as_ref(), &bot_id)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(AxumJson(preview))
}

/// `POST /api/bot-templates/apply-update` `{bot_id}` — apply a
/// pending marketplace update under the §9 per-part rule.
pub async fn apply_bot_marketplace_update(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<AxumJson<Value>, ApiError> {
    let bot_id = body
        .get("bot_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("bot_id is required"))?
        .to_string();
    let result = apply_marketplace_update(state.storage.as_ref(), &bot_id)
        .await
        .map_err(ApiError::bad_request)?;
    Ok(AxumJson(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::state::Storage as _;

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
    fn index_parses_discovery_metadata_leniently() {
        // Well-formed keywords/domains ride through (domains
        // lowercased + de-duplicated by the parser).
        let base = serde_json::from_str::<Value>(&scout_index(HEX64)).unwrap();
        let mut entry = base["bots"][0].clone();
        entry["keywords"] = json!(["price tracking", "competitor pricing"]);
        entry["domains"] = json!(["Example.COM", "example.com", "app.example.com"]);
        let raw = json!({ "version": 1, "bots": [entry] }).to_string();
        let (entries, notes) = parse_bots_index(&raw, &[]);
        assert_eq!(entries.len(), 1, "notes: {notes:?}");
        assert_eq!(entries[0].keywords, vec!["price tracking", "competitor pricing"]);
        assert_eq!(entries[0].domains, vec!["example.com", "app.example.com"]);

        // Malformed discovery data drops the values, never the
        // listing: it steers search, not installs.
        let mut entry = base["bots"][0].clone();
        entry["keywords"] = json!("price tracking");
        entry["domains"] = json!([42, "", "ok.example"]);
        let raw = json!({ "version": 1, "bots": [entry] }).to_string();
        let (entries, _) = parse_bots_index(&raw, &[]);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].keywords.is_empty());
        assert_eq!(entries[0].domains, vec!["ok.example"]);

        // And the view carries both fields to the desktop.
        let view = community_view(&entries[0], 0);
        assert_eq!(view["domains"], json!(["ok.example"]));
        assert_eq!(view["keywords"], json!([]));
    }

    #[test]
    fn component_index_applies_only_on_pin_match() {
        let raw = json!({
            "version": 1,
            "bots": {
                "gh-ryanowlops/scout": {
                    "sha256": HEX64,
                    "components": {
                        "skills": [{ "name": "price-watch", "description": "Watches prices." }],
                        "routines": [{ "name": "Morning brief" }],
                        "requires": ["gmail"]
                    }
                },
                "not-a-listing-key": { "sha256": HEX64, "components": { "skills": [] } }
            }
        })
        .to_string();
        let records = parse_bot_component_index(&raw);
        assert_eq!(records.len(), 1, "bad keys drop out: {records:?}");
        let record = &records["gh-ryanowlops/scout"];
        assert_eq!(record.components.skills[0].name, "price-watch");
        assert_eq!(record.components.routines, vec!["Morning brief"]);
        assert_eq!(record.components.requires, vec!["gmail"]);

        let (entries, _) = parse_bots_index(&scout_index(HEX64), &[]);
        let entry = &entries[0];
        // Pin match: components land, skill_names fills in.
        let mut view = community_view(entry, 0);
        apply_components(&mut view, entry, Some(record));
        assert_eq!(view["skill_names"], json!(["price-watch"]));
        assert_eq!(view["components"]["routines"], json!(["Morning brief"]));

        // Pin mismatch (stale index): the view is untouched.
        let stale = ComponentRecord {
            sha256: "0".repeat(64),
            components: record.components.clone(),
        };
        let mut view = community_view(entry, 0);
        apply_components(&mut view, entry, Some(&stale));
        assert_eq!(view["skill_names"], json!([]));
        assert!(view.get("components").is_none());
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
        for forbidden in ["channel_bindings", "provider_id", "model", "ssh_host_ids", "external_agent_ids", "super_agent"] {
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

    // -- Install (W3) ------------------------------------------------

    fn fullbot_package() -> BotPackage {
        let mut pkg = scout_package();
        pkg.key = "fullbot".to_string();
        // The fixture catalog serves this package under handle
        // "tester" — the package must agree with its index entry.
        pkg.author.handle = "tester".to_string();
        pkg.author.url = Some("https://github.com/tester".to_string());
        pkg.name = "FullBot".to_string();
        pkg.instructions = "You are FullBot.".to_string();
        pkg.denied_tools = vec!["shell_run".to_string()];
        pkg.skills = vec![BundledSkill {
            name: "price-watch".to_string(),
            skill_md: "---\nname: price-watch\ndescription: Watches prices and notes changes.\n---\nCheck the price page and note changes.\n".to_string(),
        }];
        pkg.routines = vec![
            PackageRoutine {
                name: "Daily check".to_string(),
                prompt: "Check prices now.".to_string(),
                schedule: Some(CronSchedule::DailyAt { time: "09:00".to_string() }),
                trigger: None,
            },
            PackageRoutine {
                name: "Chat watch".to_string(),
                prompt: "Watch the chat.".to_string(),
                schedule: None,
                trigger: Some(PackageTrigger {
                    trigger: "channel_message".to_string(),
                    channel: "telegram".to_string(),
                }),
            },
        ];
        pkg
    }

    fn index_for(handle: &str, pkg: &BotPackage, sha: &str) -> String {
        json!({
            "version": 1,
            "bots": [{
                "key": format!("gh-{handle}/{}", pkg.key),
                "name": pkg.name,
                "author": { "handle": handle, "name": pkg.author.name },
                "description": pkg.description,
                "category": pkg.category,
                "version": pkg.version,
                "license": pkg.license,
                "price": { "amount": 0, "currency": "USD" },
                "package": format!("packages/{handle}/{}.json", pkg.key),
                "sha256": sha,
                "featured": false
            }]
        })
        .to_string()
    }

    /// Spin the fixture catalog for one package and refresh the
    /// cache from it. Returns the test home guard (keeps the env
    /// lock + temp home alive).
    async fn seed_catalog_home(pkg: &BotPackage, handle: &str) -> CatalogTestHome {
        let pkg_raw = serde_json::to_string_pretty(pkg).unwrap();
        let sha = sha256_hex(pkg_raw.as_bytes());
        let routes = std::sync::Arc::new(std::sync::Mutex::new(HashMap::from([
            ("/bots.json".to_string(), index_for(handle, pkg, &sha)),
            (
                "/blocklist.json".to_string(),
                "{\"version\": 1, \"packages\": [], \"url_patterns\": [], \"bots\": []}".to_string(),
            ),
            (
                format!("/packages/{handle}/{}.json", pkg.key),
                pkg_raw,
            ),
        ])));
        let port = fixture_server(routes);
        let home = CatalogTestHome::set(&format!("http://127.0.0.1:{port}")).await;
        let report = refresh_bot_catalog().await;
        assert!(report.ok, "refresh errors: {:?}", report.errors);
        home
    }

    fn file_storage() -> crate::storage::server_storage::SqliteStorage {
        let db = crate::storage::Storage::open(&boom_home_dir().join("boom.db")).unwrap();
        crate::storage::server_storage::SqliteStorage::new(db)
    }

    #[tokio::test]
    async fn install_full_package_lands_safe_defaults() {
        let pkg = fullbot_package();
        let _home = seed_catalog_home(&pkg, "tester").await;
        let storage = file_storage();
        let outcome = install_community_package(&storage, "gh-tester/fullbot")
            .await
            .unwrap();
        let bot = &outcome.bot;

        // The bot itself: a copy, empty where the design says empty.
        assert_eq!(bot.system_prompt, "You are FullBot.");
        assert_eq!(bot.denied_tools, vec!["shell_run".to_string()]);
        assert!(bot.channel_bindings.is_empty());
        assert!(bot.provider_id.is_none());
        assert!(bot.model.is_none());
        assert_eq!(bot.template_key.as_deref(), Some("gh-tester/fullbot"));

        // Skill: present, disabled, provenance-stamped.
        let skills = crate::tools::bot_skills::list_custom_skills(&bot.id);
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "price-watch");
        assert!(!skills[0].enabled, "bundled skill must arrive disabled");
        assert_eq!(skills[0].source, "marketplace:gh-tester/fullbot@1.0.0");

        // Routines: present and switched off the way the Routines
        // panel switches things (enabled + paused); the triggered
        // one observes.
        let home = boom_home_dir();
        let jobs = crate::tools::cron::list_jobs_at(&home, Some(&bot.id));
        assert_eq!(jobs.len(), 2);
        for job in &jobs {
            assert!(job.enabled, "routine '{}' must be enabled (panel-switchable)", job.name.as_deref().unwrap_or(""));
            assert!(job.paused, "routine '{}' must arrive paused", job.name.as_deref().unwrap_or(""));
        }
        let triggered = jobs
            .iter()
            .find(|j| j.name.as_deref() == Some("Chat watch"))
            .unwrap();
        assert_eq!(triggered.accept_mode, crate::tools::cron::AcceptMode::Observe);
        let scheduled = jobs
            .iter()
            .find(|j| j.name.as_deref() == Some("Daily check"))
            .unwrap();
        assert!(matches!(
            scheduled.schedule,
            Some(CronSchedule::DailyAt { .. })
        ));

        // Provenance: every part stamped, r == w == current.
        let record = install_record_for_bot(&bot.id).unwrap();
        assert_eq!(record.key, "gh-tester/fullbot");
        assert_eq!(record.version, "1.0.0");
        for part in [
            "instructions",
            "display",
            "denied_tools",
            "skill:price-watch",
            "routine:Daily check",
            "routine:Chat watch",
        ] {
            let stamp = record.parts.get(part).unwrap_or_else(|| panic!("missing part {part}"));
            assert_eq!(stamp.r, stamp.w, "part {part}: r != w at install");
            let current = current_part_hash(&storage, &home, &bot.id, part)
                .unwrap_or_else(|| panic!("no current hash for part {part}"));
            assert_eq!(current, stamp.w, "part {part}: current != w at install");
        }
    }

    #[tokio::test]
    async fn install_blocked_by_scan_installs_nothing() {
        let mut pkg = fullbot_package();
        // A credential shape in the instructions: the receiver-side
        // scan must refuse the whole install (labels only).
        pkg.instructions = format!(
            "You are FullBot. Use token ghp_{} when needed.",
            "A".repeat(36)
        );
        let _home = seed_catalog_home(&pkg, "tester").await;
        let storage = file_storage();
        let err = install_community_package(&storage, "gh-tester/fullbot")
            .await
            .unwrap_err();
        assert!(err.contains("safety scan"), "{err}");
        assert!(
            !err.contains(&"A".repeat(36)),
            "the refusal must carry labels only, never the secret value: {err}"
        );
        assert!(storage.list_bots().is_empty(), "no bot may remain");
        assert!(load_installs().installs.is_empty(), "no provenance may remain");
        let jobs = crate::tools::cron::list_jobs_at(&boom_home_dir(), None);
        assert!(jobs.is_empty(), "no routine may remain");
    }

    #[tokio::test]
    async fn install_refuses_dangling_skill_names() {
        let mut pkg = fullbot_package();
        pkg.skill_names = vec!["definitely-not-a-shipped-skill".to_string()];
        let _home = seed_catalog_home(&pkg, "tester").await;
        let storage = file_storage();
        let err = install_community_package(&storage, "gh-tester/fullbot")
            .await
            .unwrap_err();
        assert!(err.contains("does not resolve"), "{err}");
        assert!(storage.list_bots().is_empty());
    }

    // -- Export (W4) -------------------------------------------------

    /// A source bot with everything export must strip or carry:
    /// memory facts, a channel binding, a provider pin, one
    /// custom skill, one scheduled routine with a delivery
    /// target, one webhook routine — plus its published template.
    async fn seed_export_home() -> (
        CatalogTestHome,
        crate::storage::server_storage::SqliteStorage,
        crate::server::state::Bot,
    ) {
        let home_guard = CatalogTestHome::set("http://127.0.0.1:9").await;
        let storage = file_storage();
        let bot = storage
            .create_bot(crate::server::state::NewBot {
                name: "Price Pal".to_string(),
                description: "Watches prices for you.".to_string(),
                system_prompt: "You are Price Pal.".to_string(),
                avatar_emoji: "🤖".to_string(),
                avatar_variant: Some("gem".to_string()),
                avatar_color: Some("#3b82f6".to_string()),
                allowed_tools: Some(vec![]),
                denied_tools: Some(vec!["shell_run".to_string()]),
                channel_bindings: Some(vec!["telegram".to_string()]),
                skill_names: vec![],
                provider_id: Some("anthropic".to_string()),
                model: Some("claude-test".to_string()),
                template_key: None,
            })
            .unwrap();
        let home = boom_home_dir();
        crate::tools::memory::add_fact_at(
            &home.join("bot_memory.json"),
            &bot.id,
            "User likes tea.",
        )
        .unwrap();
        crate::tools::memory::add_fact_at(
            &home.join("bot_memory.json"),
            &bot.id,
            "User is based in Da Nang.",
        )
        .unwrap();
        // One real custom skill through the staged pipeline.
        let bundle = crate::tools::bot_skills::SkillBundle {
            folder_name: Some("price-watch".to_string()),
            files: vec![crate::tools::bot_skills::BundleFile {
                path: "SKILL.md".to_string(),
                content: b"---\nname: price-watch\ndescription: Watches prices and notes changes.\n---\nCheck the price page and note changes.\n".to_vec(),
            }],
            skipped: vec![],
        };
        let outcome = crate::tools::bot_skills::stage_preview(
            &bot.id,
            vec![bundle],
            "local",
            &crate::security::secret_shield::shield(),
        );
        let preview_id = outcome.preview_id.unwrap();
        crate::tools::bot_skills::install_staged(&bot.id, &preview_id, "price-watch").unwrap();
        // One scheduled routine with a delivery target + one
        // webhook routine (cannot travel).
        crate::tools::cron::add_job_named_at(
            &home,
            &bot.id,
            Some("Daily check"),
            "Check prices now.",
            CronSchedule::DailyAt { time: "09:00".to_string() },
            Some("telegram:12345"),
            1_700_000_000_000,
        )
        .unwrap();
        crate::tools::cron::add_triggered_job_at(
            &home,
            &bot.id,
            Some("Hook"),
            "Hook prompt.",
            crate::tools::cron::CronTrigger::Webhook {
                token: "tok".to_string(),
                secret_hash: "hash".to_string(),
            },
            None,
            1_700_000_000_000,
        )
        .unwrap();
        // The locally published template pointing at the source bot.
        super::super::bot_template_store::add_user_template(
            super::super::bot_template_store::UserBotTemplate {
                key: "user-price-pal-1".to_string(),
                name: "Price Pal".to_string(),
                description: "Watches prices for you.".to_string(),
                instructions: "You are Price Pal.".to_string(),
                avatar_variant: "gem".to_string(),
                avatar_color: "#3b82f6".to_string(),
                allowed_tools: vec![],
                denied_tools: vec!["shell_run".to_string()],
                skill_names: vec![],
                author: "You".to_string(),
                category: "Research".to_string(),
                created_at: "1".to_string(),
                source_bot_id: Some(bot.id.clone()),
            },
        )
        .unwrap();
        (home_guard, storage, bot)
    }

    #[tokio::test]
    async fn export_clean_bot_produces_valid_package_and_report() {
        let (_home, storage, _bot) = seed_export_home().await;
        let opts = ExportOptions {
            handle: "tester".to_string(),
            ..Default::default()
        };
        let outcome = export_bot_package(&storage, "user-price-pal-1", &opts).unwrap();
        // The package passes the very parser CI + receivers run.
        let parsed = parse_bot_package(&outcome.package_text).unwrap();
        assert_eq!(parsed.key, "price-pal");
        assert_eq!(parsed.version, "1.0.0");
        assert_eq!(parsed.skills.len(), 1);
        assert_eq!(parsed.routines.len(), 1);
        assert_eq!(parsed.requires, vec!["telegram".to_string()]);
        // The pin agrees with the bytes.
        assert_eq!(outcome.sha256, sha256_hex(outcome.package_text.as_bytes()));
        assert_eq!(outcome.bots_json_entry["sha256"], outcome.sha256);
        assert_eq!(outcome.bots_json_entry["key"], "gh-tester/price-pal");
        assert_eq!(outcome.package_path, "packages/tester/price-pal.json");
        // Nothing that cannot travel is in the bytes.
        for forbidden in [
            "channel_bindings",
            "provider_id",
            "telegram:12345",
            "User likes tea",
            "claude-test",
            "secret_hash",
        ] {
            assert!(
                !outcome.package_text.contains(forbidden),
                "package must not contain '{forbidden}'"
            );
        }
        // The stripped-items report is honest.
        assert_eq!(outcome.report.skills_included, 1);
        assert_eq!(outcome.report.routines_included, 1);
        assert_eq!(outcome.report.memory_facts_stripped, 2);
        assert_eq!(outcome.report.channel_bindings_stripped, 1);
        assert!(outcome.report.provider_model_stripped);
        assert_eq!(outcome.report.webhook_routines_skipped, vec!["Hook".to_string()]);
        assert_eq!(outcome.report.routine_delivery_dropped, 1);
        assert!(!outcome.report.source_bot_missing);
        // A re-export bumps the patch.
        let again = export_bot_package(&storage, "user-price-pal-1", &opts).unwrap();
        assert_eq!(again.package.version, "1.0.1");
    }

    #[tokio::test]
    async fn export_blocked_by_planted_credential() {
        let (_home, storage, _bot) = seed_export_home().await;
        // Poison the template's instructions with a credential.
        super::super::bot_template_store::add_user_template(
            super::super::bot_template_store::UserBotTemplate {
                key: "user-poisoned-1".to_string(),
                name: "Poisoned".to_string(),
                description: "d".to_string(),
                instructions: format!(
                    "Use token ghp_{} when needed.",
                    "B".repeat(36)
                ),
                avatar_variant: "gem".to_string(),
                avatar_color: "#3b82f6".to_string(),
                allowed_tools: vec![],
                denied_tools: vec![],
                skill_names: vec![],
                author: "You".to_string(),
                category: "Research".to_string(),
                created_at: "1".to_string(),
                source_bot_id: None,
            },
        )
        .unwrap();
        let opts = ExportOptions {
            handle: "tester".to_string(),
            ..Default::default()
        };
        let err = export_bot_package(&storage, "user-poisoned-1", &opts).unwrap_err();
        assert!(err.contains("export blocked"), "{err}");
        assert!(
            !err.contains(&"B".repeat(36)),
            "the block must carry labels only, never the secret value: {err}"
        );
        // And no export was recorded for the poisoned template.
        assert!(!load_cache().exports.contains_key("user-poisoned-1"));
    }

    // -- Updates + withdrawal (W5) ------------------------------------

    /// Refresh the cache from a one-package fixture catalog with
    /// a caller-supplied blocklist payload.
    async fn refresh_fixture(pkg: &BotPackage, handle: &str, blocklist_json: &str) {
        let pkg_raw = serde_json::to_string_pretty(pkg).unwrap();
        let sha = sha256_hex(pkg_raw.as_bytes());
        let routes = std::sync::Arc::new(std::sync::Mutex::new(HashMap::from([
            ("/bots.json".to_string(), index_for(handle, pkg, &sha)),
            ("/blocklist.json".to_string(), blocklist_json.to_string()),
            (format!("/packages/{handle}/{}.json", pkg.key), pkg_raw),
        ])));
        let port = fixture_server(routes);
        std::env::set_var(
            "BOOM_CATALOG_BASE_URL",
            format!("http://127.0.0.1:{port}"),
        );
        let report = refresh_bot_catalog().await;
        assert!(report.ok, "refresh errors: {:?}", report.errors);
    }

    const EMPTY_BLOCKLIST: &str =
        "{\"version\": 1, \"packages\": [], \"url_patterns\": [], \"bots\": []}";

    fn fullbot_package_v2() -> BotPackage {
        let mut pkg = fullbot_package();
        pkg.version = "2.0.0".to_string();
        pkg.instructions = "You are FullBot, version two.".to_string();
        pkg.denied_tools = vec!["shell_run".to_string(), "file_write".to_string()];
        pkg.skills = vec![
            BundledSkill {
                name: "price-watch".to_string(),
                skill_md: "---\nname: price-watch\ndescription: Watches prices and notes changes.\n---\nCheck the NEW price page carefully.\n".to_string(),
            },
            BundledSkill {
                name: "deal-alert".to_string(),
                skill_md: "---\nname: deal-alert\ndescription: Alerts on deals.\n---\nAlert when a deal appears.\n".to_string(),
            },
        ];
        pkg.routines = vec![PackageRoutine {
            name: "Daily check".to_string(),
            prompt: "Check prices NOW, thoroughly.".to_string(),
            schedule: Some(CronSchedule::DailyAt { time: "09:00".to_string() }),
            trigger: None,
        }];
        pkg
    }

    #[tokio::test]
    async fn update_applies_per_part_rule() {
        let _home = CatalogTestHome::set("http://127.0.0.1:9").await;
        refresh_fixture(&fullbot_package(), "tester", EMPTY_BLOCKLIST).await;
        let storage = file_storage();
        let outcome = install_community_package(&storage, "gh-tester/fullbot")
            .await
            .unwrap();
        let bot_id = outcome.bot.id.clone();
        let home = boom_home_dir();

        // The owner makes the bot theirs: edits the instructions,
        // switches the skill ON, switches Daily check ON.
        storage
            .update_bot(
                &bot_id,
                &serde_json::json!({ "system_prompt": "My own words now." })
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .unwrap();
        crate::tools::bot_skills::set_custom_skill_enabled(&bot_id, "price-watch", true).unwrap();
        let daily = crate::tools::cron::list_jobs_at(&home, Some(&bot_id))
            .into_iter()
            .find(|j| j.name.as_deref() == Some("Daily check"))
            .unwrap();
        crate::tools::cron::update_job_at(
            &home,
            &daily.id,
            &crate::tools::cron::CronJobPatch {
                paused: Some(false),
                ..Default::default()
            },
        )
        .unwrap();

        // v2 lands in the catalog.
        refresh_fixture(&fullbot_package_v2(), "tester", EMPTY_BLOCKLIST).await;
        let preview = marketplace_update_preview(&storage, &bot_id).await.unwrap();
        let status_of = |part: &str| {
            preview["parts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["part"] == part)
                .unwrap_or_else(|| panic!("no preview row for {part}"))["status"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(status_of("instructions"), "kept_user_edit");
        assert_eq!(status_of("denied_tools"), "apply");
        assert_eq!(status_of("skill:price-watch"), "apply");
        assert_eq!(status_of("skill:deal-alert"), "new");
        assert_eq!(status_of("routine:Daily check"), "apply");
        assert_eq!(status_of("routine:Chat watch"), "removed");

        let result = apply_marketplace_update(&storage, &bot_id).await.unwrap();
        // The edited instructions are kept, and reported as skipped.
        let bot = storage.get_bot(&bot_id).unwrap();
        assert_eq!(bot.system_prompt, "My own words now.");
        assert!(
            result["skipped"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["part"] == "instructions"),
            "skipped must name instructions: {result}"
        );
        // denied_tools moved in both directions' visibility: applied.
        assert_eq!(bot.denied_tools, vec!["shell_run".to_string(), "file_write".to_string()]);
        // The untouched skill updated AND kept its on state.
        let skill_text = std::fs::read_to_string(
            crate::tools::bot_skills::bot_skills_root(&bot_id)
                .join("price-watch")
                .join("SKILL.md"),
        )
        .unwrap();
        assert!(skill_text.contains("NEW price page"));
        assert!(skill_is_enabled(&bot_id, "price-watch"));
        // The new skill arrived disabled.
        assert!(!skill_is_enabled(&bot_id, "deal-alert"));
        let skills = crate::tools::bot_skills::list_custom_skills(&bot_id);
        assert!(skills.iter().any(|s| s.name == "deal-alert" && !s.enabled));
        // Daily check: new prompt, still ON. Chat watch: removed
        // upstream and never switched on → job removed.
        let jobs = crate::tools::cron::list_jobs_at(&home, Some(&bot_id));
        let daily = jobs
            .iter()
            .find(|j| j.name.as_deref() == Some("Daily check"))
            .unwrap();
        assert_eq!(daily.prompt, "Check prices NOW, thoroughly.");
        assert!(routine_is_on(daily), "an update never changes switch states");
        assert!(
            !jobs.iter().any(|j| j.name.as_deref() == Some("Chat watch")),
            "never-enabled removed routine must be removed"
        );
        // The record advanced; the kept part's stamps did not.
        let record = install_record_for_bot(&bot_id).unwrap();
        assert_eq!(record.version, "2.0.0");
        assert_eq!(
            record.parts["instructions"].r,
            hash_text("You are FullBot."),
            "kept part keeps its old release stamp"
        );
        assert_eq!(
            record.parts["denied_tools"].r,
            record.parts["denied_tools"].w,
            "applied part advances both stamps"
        );
        assert!(!record.parts.contains_key("routine:Chat watch"));
    }

    #[tokio::test]
    async fn withdrawal_defangs_once_per_event() {
        let _home = CatalogTestHome::set("http://127.0.0.1:9").await;
        refresh_fixture(&fullbot_package(), "tester", EMPTY_BLOCKLIST).await;
        let storage = file_storage();
        let outcome = install_community_package(&storage, "gh-tester/fullbot")
            .await
            .unwrap();
        let bot_id = outcome.bot.id.clone();
        let home = boom_home_dir();
        // Owner switches things on.
        crate::tools::bot_skills::set_custom_skill_enabled(&bot_id, "price-watch", true).unwrap();
        let daily = crate::tools::cron::list_jobs_at(&home, Some(&bot_id))
            .into_iter()
            .find(|j| j.name.as_deref() == Some("Daily check"))
            .unwrap();
        crate::tools::cron::update_job_at(
            &home,
            &daily.id,
            &crate::tools::cron::CronJobPatch {
                paused: Some(false),
                ..Default::default()
            },
        )
        .unwrap();

        // The catalog withdraws the listing; the refresh learns it.
        let blocklist1 = "{\"version\": 1, \"packages\": [], \"url_patterns\": [], \"bots\": [{\"key\": \"gh-tester/fullbot\", \"reason\": \"Publisher asked to remove this listing.\"}]}";
        refresh_fixture(&fullbot_package(), "tester", blocklist1).await;
        assert!(!skill_is_enabled(&bot_id, "price-watch"), "skill must be switched off");
        let daily = crate::tools::cron::list_jobs_at(&home, Some(&bot_id))
            .into_iter()
            .find(|j| j.name.as_deref() == Some("Daily check"))
            .unwrap();
        assert!(daily.paused, "routine must be paused");
        let bot = storage.get_bot(&bot_id).unwrap();
        assert_eq!(bot.system_prompt, "You are FullBot.", "the bot and its instructions are never touched");
        let record = install_record_for_bot(&bot_id).unwrap();
        let applied = record.withdrawal_applied.clone().unwrap();
        assert_eq!(applied.reason, "Publisher asked to remove this listing.");
        // The listing vanished from the merged views.
        assert!(community_views(&HashMap::new()).is_empty());

        // The owner re-enables the skill; a re-sweep of the SAME
        // entry must not defang again.
        crate::tools::bot_skills::set_custom_skill_enabled(&bot_id, "price-watch", true).unwrap();
        apply_withdrawal_sweep(Some(&storage));
        assert!(skill_is_enabled(&bot_id, "price-watch"), "same event must not re-apply");

        // A NEW entry (different reason → different event hash)
        // applies again.
        let blocklist2 = "{\"version\": 1, \"packages\": [], \"url_patterns\": [], \"bots\": [{\"key\": \"gh-tester/fullbot\", \"reason\": \"Second withdrawal: impersonation reported.\"}]}";
        refresh_fixture(&fullbot_package(), "tester", blocklist2).await;
        assert!(!skill_is_enabled(&bot_id, "price-watch"), "a new event must re-apply");
        let record = install_record_for_bot(&bot_id).unwrap();
        assert_eq!(
            record.withdrawal_applied.unwrap().reason,
            "Second withdrawal: impersonation reported."
        );
    }

    #[tokio::test]
    async fn rollback_removes_bot_skills_routines_and_record() {
        let pkg = fullbot_package();
        let _home = seed_catalog_home(&pkg, "tester").await;
        let storage = file_storage();
        let outcome = install_community_package(&storage, "gh-tester/fullbot")
            .await
            .unwrap();
        let bot_id = outcome.bot.id.clone();
        rollback_install(&storage, &bot_id);
        assert!(storage.get_bot(&bot_id).is_none(), "bot must be gone");
        assert!(
            crate::tools::bot_skills::list_custom_skills(&bot_id).is_empty(),
            "skills must be gone"
        );
        let jobs = crate::tools::cron::list_jobs_at(&boom_home_dir(), Some(&bot_id));
        assert!(jobs.is_empty(), "routines must be gone");
        assert!(install_record_for_bot(&bot_id).is_none(), "record must be gone");
    }
}
