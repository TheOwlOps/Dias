//! Known-value secret shield — Lớp 1 (GĐ1) of the secret-egress design
//! (`research_notes/boom-secret-egress-study-20261101.md` §3.2).
//!
//! The core assembles a **SecretSet** in memory from the very stores it
//! manages, then answers three questions about arbitrary text: does it
//! contain one of our own secret values ([`SecretShield::scan`] /
//! [`SecretShield::first_hit`]), and what does it look like with those
//! values masked ([`SecretShield::redact`]). Matching covers the raw
//! value plus its standard encodings (Base64, hex, URL percent-encoding,
//! whitespace-stripped), because a bot repeating a secret rarely repeats
//! it byte-for-byte — it quotes the encoding it saw.
//!
//! This module is ONLY the set + matcher. Wiring it into the ReAct
//! ingress point, the broker's egress classification, channel replies
//! and MCP arguments is the integration step that follows; nothing here
//! is called from those paths yet (the one call site is server startup,
//! which builds the global set — see [`refresh_shield`]).
//!
//! # Trust model — read this before extending
//!
//! The Aho-Corasick automaton necessarily holds the tracked values (and
//! their encodings) as **plaintext in RAM**. That is the same trust
//! domain as the core process itself, which already holds every one of
//! these values in memory while it works. The discipline that keeps
//! this safe is about *egress from this module*, not about the RAM:
//!
//! - The set is **never serialized**, never written to disk, never
//!   logged. There is deliberately no `Serialize` impl and no way to
//!   enumerate the values back out — the API only answers "does this
//!   text contain one, and from which store class".
//! - [`SecretHit`] carries only a [`StoreClass`]. No value, no length,
//!   no prefix/suffix hint — safe to put in audit logs and approval
//!   cards verbatim.
//! - `Debug` for [`SecretShield`] prints counts only. [`SecretShield::len`]
//!   is a count, for tests/diagnostics — never log it per-store in
//!   normal operation (a count timeline leaks rotation events).
//!
//! # Assembly coverage (audit §1 store ids)
//!
//! | Store | Source | Class | Status |
//! |---|---|---|---|
//! | S1 | `providers.json` → `api_key` | `ProviderKey` | ✅ |
//! | S2 | legacy `boom.db` provider table | — | ❌ excluded: same values as S1 (the file store is the live one); opening the SQLite DB from the shield would add a second reader with locking/contention concerns for zero extra coverage |
//! | S3 | `oauth/*.json` → access + refresh tokens | `OAuthToken` | ✅ |
//! | S4 | `antigravity.json` → access + refresh tokens | `OAuthToken` | ✅ |
//! | S5 | `mcp.json` → `env` values + `headers` values | `McpSecret` | ✅ (header values also contribute their trailing credential token, e.g. after `Bearer `) |
//! | S6 | `mcp_approvals.json` | — | ❌ skipped by design: it is a duplicate copy of S5's values |
//! | S7 | `connectors/<id>.json` → access + refresh tokens | `ConnectorSecret` | ✅ |
//! | S8 | `connectors/<id>.oauth.json` → `client_secret` | `ConnectorSecret` | ✅ |
//! | S9 | connector passwords in the encrypted secret store (email) | `ConnectorSecret` | ✅ via enumeration below |
//! | S10 | browser Vault passwords in the encrypted secret store | `VaultSecret` | ✅ via enumeration below |
//! | S11 | `channels/<id>.json`, legacy `channels.json`, `channels/messenger_oauth.json` → `token`, `secrets{}`, `app_secret`, `app_token`, … | `ChannelToken` | ✅ |
//! | S13 | per-bot browser-profile cookies/localStorage | — | ❌ OUT OF SCOPE (design §3.4): session state, not a value the shield can redact meaningfully; blocking session theft is a session-policy problem, not DLP |
//! | S14 | `.api_token` | `ApiToken` | ✅ (read-only — the shield never creates one; creation stays with `server::auth`) |
//! | S15 | `egress.json` / `BOOM_PROXY_URL` → proxy password + full credentialed URL | `ProxyCredential` | ✅ (the bare username is NOT tracked — a username alone is not a secret) |
//!
//! S9/S10 enumeration: `secret_store` has no list API, and this module
//! does not hack around the keychain (e.g. by scanning the fallback
//! directory filenames). It enumerates only through indexes the owning
//! subsystems already maintain for exactly this purpose —
//! `browser-logins.json` (the password-free Vault index) via the
//! existing [`crate::tools::browser::load_saved_login`] reader, and the
//! email connector's own config (its address lives in
//! `connectors/email.json`'s `extra`) via
//! [`crate::connectors::secret_store::load_secret`]. Because the secret
//! store resolves its home from the process environment, this part only
//! runs when the shield is built for the process-global `$BOOM_HOME`
//! (which is always the case for [`shield`]/[`refresh_shield`]).
//!
//! # False-positive discipline
//!
//! Known-value matching has near-zero FP *by construction* — a hit
//! means the exact stored value (or a standard encoding of it) is
//! present in the text. The residual FP risk is **short/common values**:
//! a 4-digit PIN or the string `"true"` stored in some field would
//! match ordinary prose constantly and train everyone to ignore the
//! shield. Hence [`MIN_SECRET_CHARS`]: values shorter than 10
//! characters are not tracked. Every real credential in the stores
//! above is far longer in practice (API keys, OAuth tokens and bot
//! tokens are 20+ chars; the per-install API token is 64). The known
//! cost: a genuinely short password (a 6-char Vault password) is not
//! covered by this layer — accepted, and Lớp 2 (pattern/entropy) is
//! the design's answer for secrets this layer cannot see. Also skipped
//! as obvious non-secrets even when long enough: `true`/`false`/etc.,
//! short pure-numeric strings (ids/timestamps), and bare URLs without
//! credentials (base URLs sitting in secret-adjacent fields).
//!
//! # Variant bounds
//!
//! Encoded variants are generated only for values up to
//! [`MAX_VARIANT_BYTES`] (1 KiB); longer values are matched raw only.
//! Values over [`MAX_VALUE_BYTES`] (4 KiB) are not tracked at all — a
//! multi-KiB "secret" is a document, not a credential, and one giant
//! pattern would slow every scan. Hex is generated in BOTH cases:
//! encoders in the wild emit lowercase and uppercase hex, and matching
//! is otherwise case-sensitive (secrets are case-sensitive; a
//! case-folded automaton would FP on prose).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use aho_corasick::AhoCorasick;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine as _;
use serde_json::Value;

/// Minimum length (in characters) for a stored value to be tracked.
/// See the module doc's "False-positive discipline" — below this, the
/// chance a stored value collides with ordinary text dwarfs its chance
/// of being a real credential.
pub const MIN_SECRET_CHARS: usize = 10;

/// Values longer than this (bytes) are not tracked at all.
const MAX_VALUE_BYTES: usize = 4096;

/// Encoded variants are generated only for values up to this size
/// (bytes); longer values are matched in raw form only. Bounds the
/// automaton at ~9 patterns per value.
const MAX_VARIANT_BYTES: usize = 1024;

/// Hard cap on total patterns, a safety valve against a pathological
/// store (e.g. thousands of MCP env entries) bloating every scan.
const MAX_PATTERNS: usize = 200_000;

/// Which store a matched secret came from. Carries no value material —
/// safe for audit logs and approval cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StoreClass {
    ProviderKey,
    OAuthToken,
    McpSecret,
    ConnectorSecret,
    ChannelToken,
    VaultSecret,
    ApiToken,
    ProxyCredential,
}

impl StoreClass {
    /// Stable short label, used in redaction markers and audit events.
    /// Never a value, never derived from one.
    pub fn label(self) -> &'static str {
        match self {
            StoreClass::ProviderKey => "provider_key",
            StoreClass::OAuthToken => "oauth_token",
            StoreClass::McpSecret => "mcp_secret",
            StoreClass::ConnectorSecret => "connector_secret",
            StoreClass::ChannelToken => "channel_token",
            StoreClass::VaultSecret => "vault_secret",
            StoreClass::ApiToken => "api_token",
            StoreClass::ProxyCredential => "proxy_credential",
        }
    }

    /// The marker [`SecretShield::redact`] substitutes for a matched
    /// value: `[REDACTED:<label>]`.
    pub fn marker(self) -> String {
        format!("[REDACTED:{}]", self.label())
    }
}

/// One matched store class. Deliberately carries NOTHING about the
/// matched value — not the value, not its length, not a hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecretHit {
    pub store: StoreClass,
}

/// An immutable, built SecretSet: one Aho-Corasick automaton over every
/// tracked value and encoding variant, each pattern mapped to its
/// [`StoreClass`]. Construct via [`SecretShield::build_from_home`] (or
/// the process global via [`shield`]); rebuild on refresh rather than
/// mutating.
pub struct SecretShield {
    automaton: Option<AhoCorasick>,
    /// Pattern id → store class, parallel to the automaton's patterns.
    pattern_classes: Vec<StoreClass>,
    /// Number of distinct secret VALUES tracked (not patterns) — the
    /// [`SecretShield::len`] count.
    value_count: usize,
}

impl std::fmt::Debug for SecretShield {
    /// Counts only — a `Debug` that could print values would defeat
    /// the entire module the first time someone logged a shield.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretShield")
            .field("values", &self.value_count)
            .field("patterns", &self.pattern_classes.len())
            .finish()
    }
}

impl SecretShield {
    /// An empty shield (matches nothing). Used as the pre-build global
    /// placeholder and for empty homes.
    pub fn empty() -> Self {
        Self {
            automaton: None,
            pattern_classes: Vec::new(),
            value_count: 0,
        }
    }

    /// Assemble the set from every store under `home` (a `$BOOM_HOME`
    /// directory). Best-effort per store: a missing file means "no
    /// secrets of that kind", a corrupt file means that store is
    /// skipped — assembly never fails and never panics, because a
    /// shield that crashes startup protects nothing.
    pub fn build_from_home(home: &Path) -> Self {
        let mut candidates: Vec<(StoreClass, String)> = Vec::new();
        collect_providers(home, &mut candidates);
        collect_oauth(home, &mut candidates);
        collect_mcp(home, &mut candidates);
        collect_connectors(home, &mut candidates);
        collect_channels(home, &mut candidates);
        collect_api_token(home, &mut candidates);
        collect_proxy(home, &mut candidates);
        if home == crate::server::state::boom_home_dir() {
            // The encrypted secret store resolves its home from the
            // process env, so its values can only be enumerated when
            // building for the process-global home (see module doc).
            collect_secret_store(&mut candidates);
            if let Some(url) = crate::egress::config_proxy_url() {
                collect_proxy_url(&url, &mut candidates);
            }
        }
        Self::build(candidates)
    }

    /// Build the automaton from raw `(class, value)` candidates:
    /// eligibility filter → dedup by value (first class wins) →
    /// variant generation → one Aho-Corasick.
    fn build(candidates: Vec<(StoreClass, String)>) -> Self {
        let mut seen_values: HashSet<String> = HashSet::new();
        let mut seen_patterns: HashSet<String> = HashSet::new();
        let mut patterns: Vec<String> = Vec::new();
        let mut pattern_classes: Vec<StoreClass> = Vec::new();
        let mut value_count = 0usize;

        for (class, raw) in candidates {
            let Some(value) = eligible_value(&raw) else {
                continue;
            };
            if !seen_values.insert(value.to_string()) {
                continue; // same value in two stores: first class wins
            }
            value_count += 1;
            for variant in variants_of(value) {
                if patterns.len() >= MAX_PATTERNS {
                    break;
                }
                if seen_patterns.insert(variant.clone()) {
                    patterns.push(variant);
                    pattern_classes.push(class);
                }
            }
        }

        let automaton = if patterns.is_empty() {
            None
        } else {
            // Infallible in practice (patterns are valid UTF-8 strs);
            // degrade to an empty shield rather than panic.
            AhoCorasick::new(&patterns).ok()
        };
        // If construction somehow failed, keep the counts honest.
        let (automaton, pattern_classes, has_automaton) = match automaton {
            Some(ac) => (Some(ac), pattern_classes, true),
            None => (None, Vec::new(), false),
        };
        Self {
            automaton,
            pattern_classes,
            value_count: if has_automaton { value_count } else { 0 },
        }
    }

    /// Scan `text` for any tracked value (or encoding variant).
    /// Returns one [`SecretHit`] per distinct store class that matched,
    /// in order of first appearance in the text.
    pub fn scan(&self, text: &str) -> Vec<SecretHit> {
        let Some(ac) = &self.automaton else {
            return Vec::new();
        };
        if text.is_empty() {
            return Vec::new();
        }
        let mut classes: Vec<StoreClass> = Vec::new();
        for m in ac.find_iter(text) {
            let class = self.pattern_classes[m.pattern().as_usize()];
            if !classes.contains(&class) {
                classes.push(class);
            }
        }
        classes.into_iter().map(|store| SecretHit { store }).collect()
    }

    /// The store class of the first match in `text`, if any. Cheaper
    /// than [`SecretShield::scan`] when the caller only needs a
    /// block/allow decision.
    pub fn first_hit(&self, text: &str) -> Option<StoreClass> {
        let ac = self.automaton.as_ref()?;
        let m = ac.find_iter(text).next()?;
        Some(self.pattern_classes[m.pattern().as_usize()])
    }

    /// Replace every matched value/variant in `text` with its class
    /// marker (`[REDACTED:<label>]`). Returns the redacted text plus
    /// the distinct store classes that were replaced, in order of
    /// first appearance. Overlapping matches (e.g. a header value and
    /// the token inside it) resolve longest-first at each position, so
    /// no fragment of a matched value survives.
    pub fn redact(&self, text: &str) -> (String, Vec<StoreClass>) {
        let Some(ac) = &self.automaton else {
            return (text.to_string(), Vec::new());
        };
        let mut matches: Vec<(usize, usize, StoreClass)> = ac
            .find_overlapping_iter(text)
            .map(|m| {
                (
                    m.start(),
                    m.end(),
                    self.pattern_classes[m.pattern().as_usize()],
                )
            })
            .collect();
        if matches.is_empty() {
            return (text.to_string(), Vec::new());
        }
        // Earliest start first; at the same start, the longest match
        // wins so a shorter pattern nested inside it is skipped.
        matches.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        let mut out = String::with_capacity(text.len());
        let mut classes: Vec<StoreClass> = Vec::new();
        let mut cursor = 0usize;
        for (start, end, class) in matches {
            if start < cursor {
                continue; // inside an already-redacted span
            }
            out.push_str(&text[cursor..start]);
            out.push_str(&class.marker());
            if !classes.contains(&class) {
                classes.push(class);
            }
            cursor = end;
        }
        out.push_str(&text[cursor..]);
        (out, classes)
    }

    /// Number of distinct secret VALUES tracked (encodings not
    /// counted). For tests and diagnostics only — see the module doc
    /// on why this is not logged per-store in normal operation.
    pub fn len(&self) -> usize {
        self.value_count
    }

    /// True when no values are tracked.
    pub fn is_empty(&self) -> bool {
        self.value_count == 0
    }
}

// ---------------------------------------------------------------------------
// Process-global shield
// ---------------------------------------------------------------------------

static GLOBAL: OnceLock<RwLock<Arc<SecretShield>>> = OnceLock::new();

fn global() -> &'static RwLock<Arc<SecretShield>> {
    GLOBAL.get_or_init(|| RwLock::new(Arc::new(SecretShield::empty())))
}

/// The process-global shield, lazily built from `$BOOM_HOME` on first
/// use. Cheap to call per scan: returns a shared `Arc` snapshot, so a
/// concurrent [`refresh_shield`] never blocks or invalidates a scan
/// already in flight.
pub fn shield() -> Arc<SecretShield> {
    let lock = global();
    {
        let guard = lock.read().unwrap_or_else(|p| p.into_inner());
        if !guard.is_empty() {
            return Arc::clone(&guard);
        }
    }
    // First use (or an empty home at first use): build outside the
    // write lock, then publish. A racing builder just rebuilds the
    // same set; last publish wins, both are correct snapshots.
    let built = Arc::new(SecretShield::build_from_home(
        &crate::server::state::boom_home_dir(),
    ));
    let mut guard = lock.write().unwrap_or_else(|p| p.into_inner());
    if guard.is_empty() {
        *guard = Arc::clone(&built);
    }
    Arc::clone(&guard)
}

/// Rebuild the process-global shield from the stores currently on
/// disk. Called once at server startup (`server::serve_on_port`).
/// Mutation-point refreshes (provider save, connector connect, channel
/// connect, token rotation, …) are the integration step's job — until
/// they land, a secret saved mid-session enters the set at the next
/// restart or the next explicit `refresh_shield()` call.
pub fn refresh_shield() {
    let built = Arc::new(SecretShield::build_from_home(
        &crate::server::state::boom_home_dir(),
    ));
    let mut guard = global().write().unwrap_or_else(|p| p.into_inner());
    *guard = built;
}

// ---------------------------------------------------------------------------
// Egress interception audit (design §3.2 Lớp 1/4: structured audit
// events that NEVER carry the value — class, surface, decision only).
// ---------------------------------------------------------------------------

/// Append one `secret_egress` interception event to an audit file
/// (the same `approval-decisions.jsonl` the broker writes, in the
/// same field shape: ts/event/request_id/bot_id/session_id/tool/
/// class/summary/source/decision, plus `store_class`). Best-effort:
/// a failed write never fails the caller, and the file is kept 0600
/// like the broker's own appends (it can sit next to shell summaries).
pub fn audit_secret_egress_at(
    path: &Path,
    tool: &str,
    bot_id: &str,
    session_id: &str,
    store: StoreClass,
) {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = serde_json::json!({
        "ts": ts,
        "event": "secret_egress",
        "request_id": "",
        "bot_id": bot_id,
        "session_id": session_id,
        "tool": tool,
        "class": "secret_egress",
        "summary": format!("blocked: outbound content contains a known {} secret", store.label()),
        "source": "secret_shield",
        "decision": "deny",
        "store_class": store.label(),
    });
    let Ok(text) = serde_json::to_string(&line) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if let Ok(mut f) = options.open(path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        let _ = writeln!(f, "{text}");
    }
}

/// [`audit_secret_egress_at`] against the production audit path
/// (`$BOOM_HOME/approval-decisions.jsonl`).
pub fn record_secret_egress(tool: &str, bot_id: &str, session_id: &str, store: StoreClass) {
    audit_secret_egress_at(
        &crate::server::state::boom_home_dir().join("approval-decisions.jsonl"),
        tool,
        bot_id,
        session_id,
        store,
    );
}

/// Serializes tests (across modules) that mutate the process-global
/// shield state: `BOOM_HOME` env + [`refresh_shield`]. Any test that
/// plants a fake home and refreshes the global MUST hold this lock
/// for the whole plant → exercise → restore sequence.
#[cfg(test)]
pub(crate) static SHIELD_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

// ---------------------------------------------------------------------------
// Eligibility (FP discipline) + variants
// ---------------------------------------------------------------------------

/// Normalize a stored value into a trackable secret, or `None` when it
/// must not be tracked. Trims surrounding whitespace (files are
/// machine-written; stray whitespace is not part of the credential).
/// See the module doc for the reasoning behind every rule here.
fn eligible_value(raw: &str) -> Option<&str> {
    let v = raw.trim();
    if v.is_empty() || v.len() > MAX_VALUE_BYTES {
        return None;
    }
    if v.chars().count() < MIN_SECRET_CHARS {
        return None;
    }
    // Obvious non-secrets that show up in secret-adjacent fields.
    let lower = v.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "true" | "false" | "null" | "none" | "undefined" | "yes" | "no" | "on" | "off"
    ) {
        return None;
    }
    // Short pure-numeric strings are ids/timestamps, not credentials.
    // (16+ digits stay tracked: if one is sitting in a secret field at
    // that length, treating it as a secret is the safer error.)
    if v.len() < 16 && v.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // A bare URL with no credentials is an endpoint, not a secret
    // (base URLs land in secret-adjacent fields all the time). A URL
    // WITH a password stays tracked — it is a credentialed URL.
    if let Ok(u) = reqwest::Url::parse(v) {
        if matches!(u.scheme(), "http" | "https" | "ws" | "wss")
            && u.password().is_none()
            && u.username().is_empty()
        {
            return None;
        }
    }
    Some(v)
}

/// All match patterns for one eligible value: the raw value plus its
/// standard encodings. Bounded by [`MAX_VARIANT_BYTES`] (raw-only
/// above it) and deduplicated by the caller.
fn variants_of(value: &str) -> Vec<String> {
    let mut out = vec![value.to_string()];
    if value.len() > MAX_VARIANT_BYTES {
        return out;
    }
    // Whitespace-stripped (design §3.2): a secret quoted across a line
    // wrap or re-typed without its spaces still matches.
    let stripped: String = value.chars().filter(|c| !c.is_whitespace()).collect();
    if stripped != value && stripped.chars().count() >= MIN_SECRET_CHARS {
        out.push(stripped);
    }
    let bytes = value.as_bytes();
    out.push(STANDARD.encode(bytes));
    out.push(STANDARD_NO_PAD.encode(bytes));
    out.push(URL_SAFE.encode(bytes));
    out.push(URL_SAFE_NO_PAD.encode(bytes));
    // Hex in both cases (see module doc).
    let mut lower = String::with_capacity(bytes.len() * 2);
    let mut upper = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        lower.push_str(&format!("{b:02x}"));
        upper.push_str(&format!("{b:02X}"));
    }
    out.push(lower);
    out.push(upper);
    out.push(percent_encode(value));
    out
}

/// RFC 3986 percent-encoding: unreserved bytes (`A-Z a-z 0-9 - . _ ~`)
/// pass through, everything else becomes `%XX` (uppercase hex) — the
/// form `encodeURIComponent`-style encoders emit for token material.
/// (Characters JS leaves alone, like `!` and `'`, are encoded here;
/// a value whose only special characters are those would be missed in
/// its JS-encoded form — a documented, accepted gap, since the raw
/// and Base64 forms still cover the common leak paths.)
fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Store collectors — one per store, all best-effort and silent.
// A corrupt file skips that store only; nothing here logs (a log line
// naming which store failed is fine operationally, but value-adjacent
// logging habits are how shields leak — silence by default).
// ---------------------------------------------------------------------------

fn read_json(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn push_str(
    out: &mut Vec<(StoreClass, String)>,
    class: StoreClass,
    value: Option<&str>,
) {
    if let Some(s) = value {
        if !s.is_empty() {
            out.push((class, s.to_string()));
        }
    }
}

/// Pull every string stored under any of `keys` in a JSON object.
fn collect_keys(
    out: &mut Vec<(StoreClass, String)>,
    class: StoreClass,
    obj: &Value,
    keys: &[&str],
) {
    for key in keys {
        push_str(out, class, obj.get(key).and_then(Value::as_str));
    }
}

/// S1 — `providers.json`: `{providers: {<id>: {api_key, …}}}`.
fn collect_providers(home: &Path, out: &mut Vec<(StoreClass, String)>) {
    let Some(doc) = read_json(&home.join("providers.json")) else {
        return;
    };
    if let Some(providers) = doc.get("providers").and_then(Value::as_object) {
        for cfg in providers.values() {
            collect_keys(out, StoreClass::ProviderKey, cfg, &["api_key"]);
        }
    }
}

/// S3/S4 — `oauth/*.json` and `antigravity.json`:
/// `{refresh_token, access_token, …}` (identity fields ignored —
/// an email address is not a secret).
fn collect_oauth(home: &Path, out: &mut Vec<(StoreClass, String)>) {
    let mut files: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(home.join("oauth")) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().is_some_and(|e| e == "json") {
                files.push(p);
            }
        }
    }
    files.push(home.join("antigravity.json"));
    for path in files {
        if let Some(doc) = read_json(&path) {
            collect_keys(
                out,
                StoreClass::OAuthToken,
                &doc,
                &["access_token", "refresh_token"],
            );
        }
    }
}

/// S5 — `mcp.json`: `{mcp_servers|mcpServers: {<name>: {env{}, headers{}, …}}}`.
/// Every env value and header value is a candidate. Header values also
/// contribute their trailing token (`"Bearer abc…"` → `"abc…"`), since
/// a leak usually quotes the credential, not the scheme word.
fn collect_mcp(home: &Path, out: &mut Vec<(StoreClass, String)>) {
    let Some(doc) = read_json(&home.join("mcp.json")) else {
        return;
    };
    let servers = doc
        .get("mcp_servers")
        .or_else(|| doc.get("mcpServers"))
        .and_then(Value::as_object);
    let Some(servers) = servers else { return };
    for server in servers.values() {
        if let Some(env) = server.get("env").and_then(Value::as_object) {
            for v in env.values() {
                push_str(out, StoreClass::McpSecret, v.as_str());
            }
        }
        if let Some(headers) = server.get("headers").and_then(Value::as_object) {
            for v in headers.values() {
                let Some(hv) = v.as_str() else { continue };
                push_str(out, StoreClass::McpSecret, Some(hv));
                if let Some((_, token)) = hv.rsplit_once(' ') {
                    if !token.is_empty() && token != hv {
                        push_str(out, StoreClass::McpSecret, Some(token));
                    }
                }
            }
        }
    }
}

/// S7/S8 — `connectors/<id>.json` (`{access_token, refresh_token, …}`)
/// and `connectors/<id>.oauth.json` (`{client_secret, …}`).
fn collect_connectors(home: &Path, out: &mut Vec<(StoreClass, String)>) {
    let Ok(rd) = std::fs::read_dir(home.join("connectors")) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some(_id) = name.strip_suffix(".oauth.json") {
            if let Some(doc) = read_json(&path) {
                collect_keys(out, StoreClass::ConnectorSecret, &doc, &["client_secret"]);
            }
        } else if name.ends_with(".json") {
            if let Some(doc) = read_json(&path) {
                collect_keys(
                    out,
                    StoreClass::ConnectorSecret,
                    &doc,
                    &["access_token", "refresh_token"],
                );
            }
        }
    }
}

/// S11 — channel credentials. Per-channel objects carry `token` plus a
/// free-form `secrets{}` map (webhook app secrets, Slack `app_token`, …);
/// Messenger's OAuth config carries `app_secret`. Extraction is by key
/// name so new secret fields added under those names are covered
/// without a shield change.
fn collect_channel_object(out: &mut Vec<(StoreClass, String)>, obj: &Value) {
    collect_keys(
        out,
        StoreClass::ChannelToken,
        obj,
        &[
            "token",
            "app_secret",
            "app_token",
            "access_token",
            "refresh_token",
            "client_secret",
        ],
    );
    if let Some(secrets) = obj.get("secrets").and_then(Value::as_object) {
        for v in secrets.values() {
            push_str(out, StoreClass::ChannelToken, v.as_str());
        }
    }
}

fn collect_channels(home: &Path, out: &mut Vec<(StoreClass, String)>) {
    // Per-channel files: channels/<id>.json (+ messenger_oauth.json,
    // whose app_secret the key-based extraction picks up).
    if let Ok(rd) = std::fs::read_dir(home.join("channels")) {
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "json") {
                if let Some(doc) = read_json(&path) {
                    collect_channel_object(out, &doc);
                }
            }
        }
    }
    // Legacy single file: channels.json = {channels: {<id>: {…}}}.
    if let Some(doc) = read_json(&home.join("channels.json")) {
        if let Some(channels) = doc.get("channels").and_then(Value::as_object) {
            for ch in channels.values() {
                collect_channel_object(out, ch);
            }
        }
    }
}

/// S14 — `.api_token`: the raw file content, trimmed. Read-only: the
/// shield must never mint a token (that is `server::auth`'s job, with
/// its validity rules).
fn collect_api_token(home: &Path, out: &mut Vec<(StoreClass, String)>) {
    if let Ok(raw) = std::fs::read_to_string(home.join(".api_token")) {
        push_str(out, StoreClass::ApiToken, Some(raw.trim()));
    }
}

/// S15 — proxy credential from one credentialed URL: the password
/// itself plus the full URL (a leak usually quotes one or the other).
/// The bare username is deliberately NOT added.
fn collect_proxy_url(url: &str, out: &mut Vec<(StoreClass, String)>) {
    if let Ok(u) = reqwest::Url::parse(url) {
        if let Some(pw) = u.password() {
            if !pw.is_empty() {
                // URL parsing leaves the password percent-encoded;
                // track both the encoded form (as it appears in URLs)
                // and the decoded form (as a human/config would quote).
                push_str(out, StoreClass::ProxyCredential, Some(pw));
                let decoded = percent_decode(pw);
                if decoded != pw {
                    push_str(out, StoreClass::ProxyCredential, Some(&decoded));
                }
            }
        }
    }
    push_str(out, StoreClass::ProxyCredential, Some(url));
}

/// S15 — `egress.json` under `home` (`{"proxy_url": "…"}`). The
/// `BOOM_PROXY_URL` env source is handled by the caller for the
/// process-global home via `egress::config_proxy_url`.
fn collect_proxy(home: &Path, out: &mut Vec<(StoreClass, String)>) {
    if let Some(doc) = read_json(&home.join("egress.json")) {
        if let Some(url) = doc.get("proxy_url").and_then(Value::as_str) {
            collect_proxy_url(url, out);
        }
    }
}

/// Minimal percent-decoder for proxy passwords (invalid sequences pass
/// through untouched — a best-effort extra variant, never a failure).
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| -> Option<u8> {
                match b {
                    b'0'..=b'9' => Some(b - b'0'),
                    b'a'..=b'f' => Some(b - b'a' + 10),
                    b'A'..=b'F' => Some(b - b'A' + 10),
                    _ => None,
                }
            };
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// S9/S10 — values from the encrypted secret store, enumerated ONLY
/// through the owners' own indexes (see module doc). Runs solely for
/// the process-global home. Any error (no keychain, no entry, corrupt
/// payload) simply means that value is not tracked.
fn collect_secret_store(out: &mut Vec<(StoreClass, String)>) {
    // S10 — Vault: browser-logins.json lists the hosts; the existing
    // reader returns (username, password) — only the password is a
    // secret; the username is never tracked.
    for (host, _username) in read_vault_index() {
        if let Ok(Some((_user, password))) = crate::tools::browser::load_saved_login(&host) {
            push_str(out, StoreClass::VaultSecret, Some(&password));
        }
    }
    // S9 — email connector password: the account address is the
    // connector config's `extra.email`; the password lives only in
    // the secret store under service "email" (see connectors::email).
    let home = crate::server::state::boom_home_dir();
    if let Some(doc) = read_json(&home.join("connectors").join("email.json")) {
        if let Some(email) = doc
            .get("extra")
            .and_then(|e| e.get("email"))
            .and_then(Value::as_str)
        {
            if let Ok(Some(pw)) =
                crate::connectors::secret_store::load_secret("email", email)
            {
                push_str(out, StoreClass::ConnectorSecret, Some(&pw));
            }
        }
    }
}

/// The password-free Vault index (`$BOOM_HOME/browser-logins.json`,
/// `[{host, username}]`) — the same file `tools::browser` maintains.
/// Parsed here (rather than via its private reader) because assembly
/// needs the hosts for a home directory, while the index reader in
/// `tools::browser` is bound to the global home; the two agree
/// whenever the shield is built for the global home, which is the
/// only case this collector runs in.
fn read_vault_index() -> Vec<(String, String)> {
    let home = crate::server::state::boom_home_dir();
    let Some(doc) = read_json(&home.join("browser-logins.json")) else {
        return Vec::new();
    };
    let Some(entries) = doc.as_array() else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|e| {
            let host = e.get("host").and_then(Value::as_str)?.to_string();
            let user = e
                .get("username")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            Some((host, user))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Distinctive fake secrets — long, unique, and impossible to
    /// confuse with ordinary prose or with each other.
    const PROVIDER_KEY: &str = "sk-FAKEPROVIDERKEY-7f3a9c1e51";
    const OAUTH_REFRESH: &str = "oauth-refresh-FAKE-3b7d91aa02";
    const OAUTH_ACCESS: &str = "oauth-access-FAKE-44c2e8f613";
    const ANTIGRAVITY_REFRESH: &str = "1//FAKE-ANTIGRAVITY-REFRESH-99xy";
    const MCP_ENV_SECRET: &str = "ghp_FAKEMCPTOKEN0123456789ab";
    const MCP_ENCODED_SECRET: &str = "mcp+key/with=equals42zz";
    const MCP_BEARER: &str = "FAKE-MCP-BEARER-777aa";
    const CONNECTOR_TOKEN: &str = "ghp_FAKECONNECTORTOKEN123456";
    const CONNECTOR_CLIENT_SECRET: &str = "FAKE-CLIENT-SECRET-42zz11";
    const CHANNEL_TOKEN: &str = "123456789:FAKE-TELEGRAM-TOKEN-zz42";
    const CHANNEL_APP_SECRET: &str = "FAKE-APP-SECRET-88bb22cc";
    const LEGACY_CHANNEL_TOKEN: &str = "xoxb-FAKE-LEGACY-SLACK-123456";
    const API_TOKEN: &str = "boom-api-token-FAKE-0123456789abcdef99";
    const PROXY_PASSWORD: &str = "FakeProxyPass!89zz";
    const PROXY_URL: &str = "http://boomuser:FakeProxyPass!89zz@proxy.example.com:3128";

    fn write(home: &Path, rel: &str, content: &str) {
        let path = home.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// A home populated with one planted secret per store.
    fn fixture_home() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let h = dir.path();
        write(
            h,
            "providers.json",
            &format!(
                r#"{{"active":"openai","providers":{{"openai":{{"api_key":"{PROVIDER_KEY}","model":"gpt-4o","base_url":"https://api.openai.com/v1"}}}}}}"#
            ),
        );
        write(
            h,
            "oauth/claude.json",
            &format!(
                r#"{{"refresh_token":"{OAUTH_REFRESH}","access_token":"{OAUTH_ACCESS}","expires_at":9999999999}}"#
            ),
        );
        write(
            h,
            "antigravity.json",
            &format!(r#"{{"refresh_token":"{ANTIGRAVITY_REFRESH}","access_token":""}}"#),
        );
        write(
            h,
            "mcp.json",
            &format!(
                r#"{{"mcp_servers":{{"github":{{"command":"npx","env":{{"GITHUB_TOKEN":"{MCP_ENV_SECRET}","PLAIN":"{MCP_ENCODED_SECRET}"}},"headers":{{"Authorization":"Bearer {MCP_BEARER}"}}}}}}}}"#
            ),
        );
        write(
            h,
            "connectors/github.json",
            &format!(r#"{{"access_token":"{CONNECTOR_TOKEN}","extra":{{}}}}"#),
        );
        write(
            h,
            "connectors/github.oauth.json",
            &format!(
                r#"{{"client_id":"fake-client-id","client_secret":"{CONNECTOR_CLIENT_SECRET}"}}"#
            ),
        );
        write(
            h,
            "channels/telegram.json",
            &format!(r#"{{"token":"{CHANNEL_TOKEN}","bot_username":"fakebot"}}"#),
        );
        write(
            h,
            "channels/messenger_oauth.json",
            &format!(r#"{{"app_id":"1234567890","app_secret":"{CHANNEL_APP_SECRET}"}}"#),
        );
        write(
            h,
            "channels.json",
            &format!(
                r#"{{"channels":{{"slack":{{"token":"{LEGACY_CHANNEL_TOKEN}"}}}}}}"#
            ),
        );
        write(h, ".api_token", &format!("{API_TOKEN}\n"));
        write(
            h,
            "egress.json",
            &format!(r#"{{"proxy_url":"{PROXY_URL}"}}"#),
        );
        dir
    }

    fn classes(hits: &[SecretHit]) -> Vec<StoreClass> {
        hits.iter().map(|h| h.store).collect()
    }

    #[test]
    fn assembles_and_scans_each_store() {
        let dir = fixture_home();
        let s = SecretShield::build_from_home(dir.path());
        assert!(!s.is_empty(), "fixture shield must track values");
        // values: provider 1, oauth 2, antigravity 1, mcp env 2 +
        // header full 1 + bearer token-part 1, connector 2,
        // channel 3 (token + app_secret + legacy), api_token 1,
        // proxy password 1 + full URL 1 = 16
        assert_eq!(s.len(), 16, "distinct tracked values");

        assert_eq!(
            classes(&s.scan(&format!("key is {PROVIDER_KEY} ok"))),
            vec![StoreClass::ProviderKey]
        );
        assert_eq!(
            classes(&s.scan(&format!("r={OAUTH_REFRESH} a={OAUTH_ACCESS}"))),
            vec![StoreClass::OAuthToken]
        );
        assert_eq!(
            classes(&s.scan(&format!("ag {ANTIGRAVITY_REFRESH}"))),
            vec![StoreClass::OAuthToken]
        );
        assert_eq!(
            classes(&s.scan(&format!("env {MCP_ENV_SECRET}"))),
            vec![StoreClass::McpSecret]
        );
        // The bearer token alone (without the "Bearer " prefix) hits.
        assert_eq!(
            classes(&s.scan(&format!("tok {MCP_BEARER}"))),
            vec![StoreClass::McpSecret]
        );
        assert_eq!(
            classes(&s.scan(&format!("c {CONNECTOR_TOKEN}"))),
            vec![StoreClass::ConnectorSecret]
        );
        assert_eq!(
            classes(&s.scan(&format!("cs {CONNECTOR_CLIENT_SECRET}"))),
            vec![StoreClass::ConnectorSecret]
        );
        assert_eq!(
            classes(&s.scan(&format!("t {CHANNEL_TOKEN}"))),
            vec![StoreClass::ChannelToken]
        );
        assert_eq!(
            classes(&s.scan(&format!("as {CHANNEL_APP_SECRET}"))),
            vec![StoreClass::ChannelToken]
        );
        assert_eq!(
            classes(&s.scan(&format!("legacy {LEGACY_CHANNEL_TOKEN}"))),
            vec![StoreClass::ChannelToken]
        );
        assert_eq!(
            classes(&s.scan(&format!("api {API_TOKEN}"))),
            vec![StoreClass::ApiToken]
        );
        assert_eq!(
            classes(&s.scan(&format!("pw {PROXY_PASSWORD}"))),
            vec![StoreClass::ProxyCredential]
        );
        assert_eq!(
            classes(&s.scan(&format!("url {PROXY_URL}"))),
            vec![StoreClass::ProxyCredential]
        );
        // Non-secret neighbours are NOT hits: base URL, username, model.
        assert!(s.scan("see https://api.openai.com/v1 for docs").is_empty());
        assert!(s.scan("user boomuser connected").is_empty());
        assert!(s.scan("nothing secret here at all").is_empty());
        assert_eq!(s.first_hit("no secrets"), None);
        assert_eq!(
            s.first_hit(&format!("x {CHANNEL_TOKEN}")),
            Some(StoreClass::ChannelToken)
        );
    }

    #[test]
    fn catches_encoded_variants() {
        let dir = fixture_home();
        let s = SecretShield::build_from_home(dir.path());

        // Base64, standard alphabet (of the raw provider key).
        let b64 = STANDARD.encode(PROVIDER_KEY.as_bytes());
        assert_eq!(
            classes(&s.scan(&format!("blob {b64} end"))),
            vec![StoreClass::ProviderKey]
        );
        // Base64, URL-safe no-pad.
        let b64u = URL_SAFE_NO_PAD.encode(OAUTH_REFRESH.as_bytes());
        assert_eq!(
            classes(&s.scan(&format!("blob {b64u} end"))),
            vec![StoreClass::OAuthToken]
        );
        // Hex, lowercase and uppercase, of the channel token.
        let hex_lower: String = CHANNEL_TOKEN.bytes().map(|b| format!("{b:02x}")).collect();
        let hex_upper: String = CHANNEL_TOKEN.bytes().map(|b| format!("{b:02X}")).collect();
        assert_eq!(
            classes(&s.scan(&format!("dump {hex_lower}"))),
            vec![StoreClass::ChannelToken]
        );
        assert_eq!(
            classes(&s.scan(&format!("dump {hex_upper}"))),
            vec![StoreClass::ChannelToken]
        );
        // URL percent-encoded form of the MCP env value
        // ("+" -> %2B, "/" -> %2F, "=" -> %3D).
        assert_eq!(
            classes(&s.scan("q=mcp%2Bkey%2Fwith%3Dequals42zz")),
            vec![StoreClass::McpSecret]
        );
    }

    #[test]
    fn redact_replaces_with_marker_and_leaves_no_fragment() {
        let dir = fixture_home();
        let s = SecretShield::build_from_home(dir.path());
        let text = format!("leak: {PROVIDER_KEY} and {CHANNEL_TOKEN} done");
        let (out, classes) = s.redact(&text);
        assert_eq!(
            out,
            "leak: [REDACTED:provider_key] and [REDACTED:channel_token] done"
        );
        assert_eq!(
            classes,
            vec![StoreClass::ProviderKey, StoreClass::ChannelToken]
        );
        assert!(!out.contains(PROVIDER_KEY));
        assert!(!out.contains(CHANNEL_TOKEN));
        // No distinctive fragment of either secret survives.
        assert!(!out.contains("FAKEPROVIDERKEY"));
        assert!(!out.contains("FAKE-TELEGRAM"));
        // Encoded forms redact too.
        let b64 = STANDARD.encode(PROVIDER_KEY.as_bytes());
        let (out2, classes2) = s.redact(&format!("x {b64} y"));
        assert_eq!(out2, "x [REDACTED:provider_key] y");
        assert_eq!(classes2, vec![StoreClass::ProviderKey]);
        // Clean text passes through untouched.
        let (out3, classes3) = s.redact("perfectly ordinary sentence");
        assert_eq!(out3, "perfectly ordinary sentence");
        assert!(classes3.is_empty());
    }

    #[test]
    fn substring_semantics_and_near_miss() {
        let dir = fixture_home();
        let s = SecretShield::build_from_home(dir.path());
        // A tracked value appearing as a substring (chars appended)
        // IS a hit — that is exactly the leak shape (value embedded
        // in a larger blob).
        assert_eq!(
            classes(&s.scan(&format!("{PROVIDER_KEY}EXTRA"))),
            vec![StoreClass::ProviderKey]
        );
        // One character changed: NOT a hit. Known-value matching is
        // exact; a mutated value is a different string. (This is the
        // documented ceiling of Lớp 1 — pattern/entropy layers are
        // what catch near-copies, and even they cannot catch all.)
        let mut mutated = PROVIDER_KEY.to_string();
        mutated.replace_range(5..6, "Z"); // 'F' -> 'Z' inside FAKE…
        assert_ne!(mutated, PROVIDER_KEY);
        assert!(s.scan(&mutated).is_empty(), "mutated value must not hit");
    }

    #[test]
    fn short_and_common_values_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let h = dir.path();
        write(
            h,
            "providers.json",
            r#"{"providers":{
                "short":{"api_key":"abc123"},
                "bool":{"api_key":"true"},
                "numeric":{"api_key":"123456789012"},
                "url":{"api_key":"https://api.example.com/v1"},
                "real":{"api_key":"sk-REALKEY-0123456789abcdef"}
            }}"#,
        );
        let s = SecretShield::build_from_home(h);
        assert_eq!(s.len(), 1, "only the real key is tracked");
        assert!(s.scan("abc123").is_empty());
        assert!(s.scan("the value is true today").is_empty());
        assert!(s.scan("id 123456789012 end").is_empty());
        assert!(s.scan("https://api.example.com/v1").is_empty());
        assert_eq!(
            classes(&s.scan("k sk-REALKEY-0123456789abcdef k")),
            vec![StoreClass::ProviderKey]
        );
    }

    #[test]
    fn empty_and_corrupt_stores_degrade_gracefully() {
        // Empty (nonexistent content) home: empty set, no panic.
        let dir = tempfile::tempdir().unwrap();
        let s = SecretShield::build_from_home(dir.path());
        assert_eq!(s.len(), 0);
        assert!(s.is_empty());
        assert!(s.scan("anything at all").is_empty());
        assert_eq!(s.first_hit("anything"), None);
        let (out, redacted_classes) = s.redact("unchanged");
        assert_eq!(out, "unchanged");
        assert!(redacted_classes.is_empty());

        // Corrupt JSON in one store: that store is skipped, the
        // others still load.
        let h = dir.path();
        write(h, "providers.json", "{this is not json");
        write(h, "oauth/broken.json", "][");
        write(
            h,
            "channels/telegram.json",
            &format!(r#"{{"token":"{CHANNEL_TOKEN}"}}"#),
        );
        let s2 = SecretShield::build_from_home(h);
        assert_eq!(s2.len(), 1);
        assert_eq!(
            classes(&s2.scan(&format!("t {CHANNEL_TOKEN}"))),
            vec![StoreClass::ChannelToken]
        );
    }

    /// Serializes the one test that mutates the process env
    /// (`BOOM_HOME`) — every other test here is home-parameterized and
    /// env-free, so this lock only ever contends with itself.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn secret_store_vault_and_email_passwords_are_tracked() {
        use crate::connectors::secret_store;
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let prev = std::env::var("BOOM_HOME").ok();
        std::env::set_var("BOOM_HOME", &home);

        let vault_pw = "VaultPass-FAKE-99zz!long";
        let email_pw = "EmailAppPass-FAKE-77qq";
        let result = (|| -> Result<(), String> {
            // Vault entry: index + encrypted-store payload, exactly
            // the shape tools::browser maintains.
            write(
                &home,
                "browser-logins.json",
                r#"[{"host":"example.com","username":"vaultuser"}]"#,
            );
            secret_store::store_secret(
                "browser",
                "browser_login:example.com",
                &format!(r#"{{"username":"vaultuser","password":"{vault_pw}"}}"#),
            )?;
            // Email connector: config carries the address, the
            // password lives only in the secret store.
            write(
                &home,
                "connectors/email.json",
                r#"{"access_token":"imap-token-not-a-password-0123","extra":{"email":"owner@example.com","imap_host":"imap.example.com","imap_port":993,"smtp_host":"smtp.example.com","smtp_port":587}}"#,
            );
            secret_store::store_secret("email", "owner@example.com", email_pw)?;
            Ok(())
        })();
        assert!(result.is_ok(), "fixture setup failed: {result:?}");

        let s = SecretShield::build_from_home(&home);
        assert_eq!(
            classes(&s.scan(&format!("pw is {vault_pw}"))),
            vec![StoreClass::VaultSecret],
            "vault password must be tracked as VaultSecret"
        );
        assert_eq!(
            classes(&s.scan(&format!("pw is {email_pw}"))),
            vec![StoreClass::ConnectorSecret],
            "email password must be tracked as ConnectorSecret"
        );
        // The username is NOT a secret and is never tracked.
        assert!(s.scan("vaultuser logged in").is_empty());

        // Cleanup: remove the stored secrets and restore the env.
        let _ = secret_store::delete_secret("browser", "browser_login:example.com");
        let _ = secret_store::delete_secret("email", "owner@example.com");
        match prev {
            Some(v) => std::env::set_var("BOOM_HOME", v),
            None => std::env::remove_var("BOOM_HOME"),
        }
    }
}
