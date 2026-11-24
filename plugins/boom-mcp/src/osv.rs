//! CVE gate for MCP installs: query OSV.dev for the exact-pinned
//! package a config would install, and turn the answer into a
//! verdict the install paths can enforce.
//!
//! Fail-closed rules:
//! - ANY failure to reach OSV (network, timeout, HTTP error,
//!   oversize or unparseable payload) is [`CveCheck::Unchecked`] —
//!   never `Clean`. Callers decide what Unchecked means on their
//!   path (strict 1-click paths block; the manual path warns).
//! - A spec whose version is not an exact pin cannot be checked
//!   (OSV answers per exact version), so it contributes
//!   `Unchecked`, never a silent pass.
//!
//! Verdict merge across several specs of one config (coordinator
//! decision, 2026-11-24): **Blocked > Unchecked > Warnings >
//! Clean** — an unchecked spec must not be hidden behind a clean
//! one, and a warning must not hide a block.
//!
//! Results are cached in-process for one hour, EXCEPT `Unchecked`:
//! a transient network failure must not freeze a package as
//! uncheckable for the whole TTL.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde::Serialize;
use serde_json::Value;

use crate::client::{parse_dotted_version, McpServerConfig};
use crate::import::{package_specs, parse_package_spec};

const OSV_QUERY_URL: &str = "https://api.osv.dev/v1/query";
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// OSV responses for vulnerability-rich packages run to tens of
/// KB; 16 MiB is the same hard bound the remote catalog uses.
const MAX_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;
const CACHE_TTL: Duration = Duration::from_secs(3600);

/// Severity band of one finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CveBand {
    Critical,
    High,
    Medium,
    Low,
    Unknown,
}

/// One vulnerability affecting the checked version.
#[derive(Clone, Debug, Serialize)]
pub struct CveFinding {
    /// OSV id (e.g. a GHSA id; the CVE id, when one exists, is an
    /// alias of that record on OSV).
    pub id: String,
    pub summary: String,
    pub band: CveBand,
    /// CVSS v3 base score when a v3 vector was present.
    pub cvss: Option<f32>,
    /// Smallest fixed version greater than the checked version,
    /// when OSV lists one for this package.
    pub fixed_version: Option<String>,
}

/// The verdict of a CVE check.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CveCheck {
    Clean,
    Warnings { findings: Vec<CveFinding> },
    Blocked { findings: Vec<CveFinding> },
    NotApplicable { reason: String },
    Unchecked { reason: String },
}

impl CveCheck {
    pub fn is_blocked(&self) -> bool {
        matches!(self, CveCheck::Blocked { .. })
    }

    pub fn findings(&self) -> &[CveFinding] {
        match self {
            CveCheck::Warnings { findings } | CveCheck::Blocked { findings } => findings,
            _ => &[],
        }
    }
}

/// Verdict for one package's findings: any Critical/High finding
/// blocks; any finding at all warns; none is clean.
pub fn verdict(findings: Vec<CveFinding>) -> CveCheck {
    if findings
        .iter()
        .any(|f| matches!(f.band, CveBand::Critical | CveBand::High))
    {
        CveCheck::Blocked { findings }
    } else if findings.is_empty() {
        CveCheck::Clean
    } else {
        CveCheck::Warnings { findings }
    }
}

/// Merge per-spec verdicts into one config verdict, with priority
/// Blocked > Unchecked > Warnings > Clean (see module docs).
/// Findings from every warning/blocked spec are preserved.
pub fn merge_checks(checks: Vec<CveCheck>) -> CveCheck {
    let mut findings: Vec<CveFinding> = Vec::new();
    let mut unchecked_reasons: Vec<String> = Vec::new();
    let mut saw_blocked = false;
    let mut saw_warnings = false;
    for check in checks {
        match check {
            CveCheck::Blocked { findings: f } => {
                saw_blocked = true;
                findings.extend(f);
            }
            CveCheck::Warnings { findings: f } => {
                saw_warnings = true;
                findings.extend(f);
            }
            CveCheck::Unchecked { reason } => unchecked_reasons.push(reason),
            CveCheck::Clean | CveCheck::NotApplicable { .. } => {}
        }
    }
    if saw_blocked {
        return CveCheck::Blocked { findings };
    }
    if !unchecked_reasons.is_empty() {
        return CveCheck::Unchecked {
            reason: unchecked_reasons.join("; "),
        };
    }
    if saw_warnings {
        return CveCheck::Warnings { findings };
    }
    CveCheck::Clean
}

// ---------------------------------------------------------------------
// Bands and CVSS v3.1 base scores (pure)
// ---------------------------------------------------------------------

pub fn band_from_cvss(score: f32) -> CveBand {
    if score >= 9.0 {
        CveBand::Critical
    } else if score >= 7.0 {
        CveBand::High
    } else if score >= 4.0 {
        CveBand::Medium
    } else if score > 0.0 {
        CveBand::Low
    } else {
        CveBand::Unknown
    }
}

fn band_from_ghsa_severity(raw: &str) -> Option<CveBand> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "CRITICAL" => Some(CveBand::Critical),
        "HIGH" => Some(CveBand::High),
        "MODERATE" | "MEDIUM" => Some(CveBand::Medium),
        "LOW" => Some(CveBand::Low),
        _ => None,
    }
}

/// CVSS v3.1 base score for a vector string such as
/// `CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H`. Returns `None`
/// for a malformed vector or one missing a base metric.
/// (The 3.0 formula is identical for base metrics, so 3.0 vectors
/// are accepted too.)
pub fn cvss31_base_score(vector: &str) -> Option<f32> {
    let body = vector.trim().strip_prefix("CVSS:")?;
    let mut parts = body.split('/');
    let version = parts.next()?;
    if version != "3.1" && version != "3.0" {
        return None;
    }
    let mut m: HashMap<&str, &str> = HashMap::new();
    for part in parts {
        let (k, v) = part.split_once(':')?;
        m.insert(k, v);
    }
    let scope_changed = match *m.get("S")? {
        "U" => false,
        "C" => true,
        _ => return None,
    };
    let av = match *m.get("AV")? {
        "N" => 0.85,
        "A" => 0.62,
        "L" => 0.55,
        "P" => 0.20,
        _ => return None,
    };
    let ac = match *m.get("AC")? {
        "L" => 0.77,
        "H" => 0.44,
        _ => return None,
    };
    let pr = match (*m.get("PR")?, scope_changed) {
        ("N", _) => 0.85,
        ("L", false) => 0.62,
        ("L", true) => 0.68,
        ("H", false) => 0.27,
        ("H", true) => 0.50,
        _ => return None,
    };
    let ui = match *m.get("UI")? {
        "N" => 0.85,
        "R" => 0.62,
        _ => return None,
    };
    let impact_value = |key: &str| -> Option<f64> {
        match *m.get(key)? {
            "N" => Some(0.0),
            "L" => Some(0.22),
            "H" => Some(0.56),
            _ => None,
        }
    };
    let (c, i, a) = (impact_value("C")?, impact_value("I")?, impact_value("A")?);

    let isc_base = 1.0 - (1.0 - c) * (1.0 - i) * (1.0 - a);
    let impact = if scope_changed {
        7.52 * (isc_base - 0.029) - 3.25 * (isc_base - 0.02).powi(15)
    } else {
        6.42 * isc_base
    };
    if impact <= 0.0 {
        return Some(0.0);
    }
    let exploitability = 8.22 * av * ac * pr * ui;
    let raw = if scope_changed {
        (1.08 * (impact + exploitability)).min(10.0)
    } else {
        (impact + exploitability).min(10.0)
    };
    Some(cvss_round_up(raw) as f32)
}

/// The CVSS "round up" to one decimal, using the spec's
/// 5-decimal intermediate to dodge float noise.
fn cvss_round_up(input: f64) -> f64 {
    let scaled = (input * 100_000.0).round() as i64;
    if scaled % 10_000 == 0 {
        scaled as f64 / 100_000.0
    } else {
        (scaled.div_euclid(10_000) + 1) as f64 / 10.0
    }
}

// ---------------------------------------------------------------------
// OSV response parsing (pure)
// ---------------------------------------------------------------------

/// Compare two dotted versions (shorter padded with zeros).
/// Unparseable pairs fall back to string order so the result is
/// always total and deterministic.
fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (parse_dotted_version(a), parse_dotted_version(b)) {
        (Some(x), Some(y)) => {
            let len = x.len().max(y.len());
            for idx in 0..len {
                let ord = x.get(idx).copied().unwrap_or(0).cmp(&y.get(idx).copied().unwrap_or(0));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            Ordering::Equal
        }
        _ => a.cmp(b),
    }
}

/// Package-name match tolerant of PyPI's `-`/`_`/`.` equivalence
/// and case, so an OSV `affected` entry for the same package is
/// not missed over spelling.
fn same_package(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        s.chars()
            .map(|c| if c == '_' || c == '.' { '-' } else { c.to_ascii_lowercase() })
            .collect::<String>()
    };
    norm(a) == norm(b)
}

/// The smallest `fixed` event version, across every `affected`
/// entry naming this package, that is greater than `version`.
fn fixed_version_for(vuln: &Value, name: &str, version: &str) -> Option<String> {
    use std::cmp::Ordering;
    let mut best: Option<String> = None;
    let affected = vuln.get("affected")?.as_array()?;
    for entry in affected {
        let pkg_name = entry
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !same_package(pkg_name, name) {
            continue;
        }
        let Some(ranges) = entry.get("ranges").and_then(Value::as_array) else {
            continue;
        };
        for range in ranges {
            let Some(events) = range.get("events").and_then(Value::as_array) else {
                continue;
            };
            for event in events {
                if let Some(fixed) = event.get("fixed").and_then(Value::as_str) {
                    if compare_versions(fixed, version) == Ordering::Greater
                        && best
                            .as_deref()
                            .map(|b| compare_versions(fixed, b) == Ordering::Less)
                            .unwrap_or(true)
                    {
                        best = Some(fixed.to_string());
                    }
                }
            }
        }
    }
    best
}

/// Parse an OSV query response into findings for (`name`,
/// `version`). Band priority: the record's GHSA
/// `database_specific.severity` first, then a CVSS v3 score
/// computed from the `severity[]` vector, else Unknown.
pub fn parse_osv_response(json: &Value, name: &str, version: &str) -> Vec<CveFinding> {
    let Some(vulns) = json.get("vulns").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut findings = Vec::new();
    for vuln in vulns {
        let Some(id) = vuln.get("id").and_then(Value::as_str) else {
            continue;
        };
        // CVSS v3 vector, when present (also fills `cvss` when the
        // band itself comes from the GHSA severity label).
        let mut cvss: Option<f32> = None;
        if let Some(severities) = vuln.get("severity").and_then(Value::as_array) {
            for sev in severities {
                if sev.get("type").and_then(Value::as_str) == Some("CVSS_V3") {
                    if let Some(vector) = sev.get("score").and_then(Value::as_str) {
                        cvss = cvss31_base_score(vector);
                        if cvss.is_some() {
                            break;
                        }
                    }
                }
            }
        }
        let band = vuln
            .get("database_specific")
            .and_then(|d| d.get("severity"))
            .and_then(Value::as_str)
            .and_then(band_from_ghsa_severity)
            .or_else(|| cvss.map(band_from_cvss))
            .unwrap_or(CveBand::Unknown);
        findings.push(CveFinding {
            id: id.to_string(),
            summary: vuln
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            band,
            cvss,
            fixed_version: fixed_version_for(vuln, name, version),
        });
    }
    findings
}

// ---------------------------------------------------------------------
// Live OSV query + cache
// ---------------------------------------------------------------------

type CveCache = Mutex<HashMap<(String, String, String), (Instant, CveCheck)>>;

fn cache() -> &'static CveCache {
    static CACHE: OnceLock<CveCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_get(ecosystem: &str, name: &str, version: &str) -> Option<CveCheck> {
    let guard = cache().lock().ok()?;
    let (at, check) = guard.get(&(ecosystem.to_string(), name.to_string(), version.to_string()))?;
    if at.elapsed() < CACHE_TTL {
        Some(check.clone())
    } else {
        None
    }
}

fn cache_put(ecosystem: &str, name: &str, version: &str, check: &CveCheck) {
    // Unchecked is never cached: a transient failure must not
    // freeze the package as uncheckable for the TTL.
    if matches!(check, CveCheck::Unchecked { .. }) {
        return;
    }
    if let Ok(mut guard) = cache().lock() {
        guard.insert(
            (ecosystem.to_string(), name.to_string(), version.to_string()),
            (Instant::now(), check.clone()),
        );
    }
}

/// POST one query to OSV and read the body with the same
/// discipline as `catalog_remote::fetch_text`: 10s timeout,
/// success-status required, payload bounded while streaming.
async fn query_osv(ecosystem: &str, name: &str, version: &str) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .timeout(FETCH_TIMEOUT)
        .build()
        .map_err(|e| format!("could not build HTTP client: {e}"))?;
    let body = serde_json::json!({
        "package": { "name": name, "ecosystem": ecosystem },
        "version": version,
    });
    let resp = client
        .post(OSV_QUERY_URL)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("OSV query for {name}@{version} failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "OSV query for {name}@{version} returned HTTP {}",
            resp.status()
        ));
    }
    if let Some(len) = resp.content_length() {
        if len as usize > MAX_PAYLOAD_BYTES {
            return Err(format!(
                "OSV response for {name}@{version} too large: {len} bytes (cap {MAX_PAYLOAD_BYTES})"
            ));
        }
    }
    let mut buf: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("OSV response read failed: {e}"))?;
        buf.extend_from_slice(&chunk);
        if buf.len() > MAX_PAYLOAD_BYTES {
            return Err(format!(
                "OSV response for {name}@{version} exceeded size cap {MAX_PAYLOAD_BYTES} bytes"
            ));
        }
    }
    serde_json::from_slice(&buf)
        .map_err(|e| format!("OSV response for {name}@{version} does not parse: {e}"))
}

/// Check one exact-pinned package against OSV. `ecosystem` is
/// `"npm"` or `"PyPI"` (OSV's own spelling). Any failure is
/// [`CveCheck::Unchecked`] — never a panic, never `Clean`.
pub async fn check_package_cve(ecosystem: &str, name: &str, version: &str) -> CveCheck {
    if let Some(hit) = cache_get(ecosystem, name, version) {
        return hit;
    }
    let check = match query_osv(ecosystem, name, version).await {
        Ok(json) => verdict(parse_osv_response(&json, name, version)),
        Err(reason) => CveCheck::Unchecked { reason },
    };
    cache_put(ecosystem, name, version, &check);
    check
}

// ---------------------------------------------------------------------
// Config-level check
// ---------------------------------------------------------------------

/// True when a spec version is an exact pin OSV can answer for:
/// present, non-empty, not `latest`, and free of range operators
/// (`^ ~ > < * |`) and whitespace.
fn is_exact_version(version: &Option<String>) -> bool {
    match version {
        Some(v) => {
            !v.is_empty()
                && v != "latest"
                && !v.chars().any(|c| matches!(c, '^' | '~' | '>' | '<' | '*' | '|'))
                && !v.chars().any(char::is_whitespace)
        }
        None => false,
    }
}

/// OSV ecosystem for the launcher a config uses: `npx` → npm,
/// `uvx` → PyPI. Bare-command specs (a versioned binary name) are
/// overwhelmingly npm-distributed, so they default to npm.
fn ecosystem_for(config: &McpServerConfig) -> &'static str {
    let base = config
        .command
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let base = base.strip_suffix(".exe").or_else(|| base.strip_suffix(".cmd")).unwrap_or(&base);
    if base == "uvx" {
        "PyPI"
    } else {
        "npm"
    }
}

/// Check every installable package spec in a config against OSV
/// and merge the per-spec verdicts (Blocked > Unchecked >
/// Warnings > Clean). A spec without an exact pin contributes
/// `Unchecked`. When no spec can be extracted at all, the check
/// is NotApplicable with the reason spelled out — remote servers
/// and vendored forks are never silently treated as checked.
pub async fn check_config_cve(config: &McpServerConfig) -> CveCheck {
    let specs = package_specs(config);
    if specs.is_empty() {
        if !config.url.is_empty()
            || config
                .transport
                .as_deref()
                .map(|t| t.eq_ignore_ascii_case("http") || t.eq_ignore_ascii_case("sse"))
                .unwrap_or(false)
        {
            return CveCheck::NotApplicable {
                reason: "remote server — no package".to_string(),
            };
        }
        if config.vendored.is_some() {
            return CveCheck::NotApplicable {
                reason: "vendored fork — quét qua thirdparty review".to_string(),
            };
        }
        return CveCheck::NotApplicable {
            reason: "no installable package spec".to_string(),
        };
    }
    let ecosystem = ecosystem_for(config);
    let mut checks = Vec::new();
    for spec in &specs {
        let (name, version) = parse_package_spec(spec);
        if is_exact_version(&version) {
            let version = version.unwrap_or_default();
            checks.push(check_package_cve(ecosystem, &name, &version).await);
        } else {
            checks.push(CveCheck::Unchecked {
                reason: format!("spec chưa ghim version exact: {spec}"),
            });
        }
    }
    merge_checks(checks)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real OSV response for lodash@4.17.20, captured from
    /// api.osv.dev on 2026-11-24. Four records: CVE-2021-23337
    /// (GHSA-35jh-r3h4-6jhm, HIGH, fixed 4.17.21), CVE-2020-28500
    /// (MODERATE), CVE-2025-13465 (MODERATE), CVE-2026-4800 (HIGH).
    const LODASH_VULN_JSON: &str =
        include_str!("../tests/fixtures/osv_lodash_4_17_20.json");
    /// Real OSV response for is-odd@3.0.1, captured the same day:
    /// `{}` — no vulnerabilities.
    const CLEAN_JSON: &str =
        include_str!("../tests/fixtures/osv_is_odd_3_0_1_clean.json");

    #[test]
    fn cvss31_known_vectors() {
        assert_eq!(
            cvss31_base_score("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:C/C:H/I:H/A:H"),
            Some(10.0)
        );
        assert_eq!(
            cvss31_base_score("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:N/A:N"),
            Some(7.5)
        );
        assert_eq!(
            cvss31_base_score("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:C/C:H/I:N/A:N"),
            Some(8.6)
        );
        assert_eq!(
            cvss31_base_score("CVSS:3.1/AV:L/AC:H/PR:H/UI:R/S:U/C:L/I:N/A:N"),
            Some(1.8)
        );
        assert_eq!(
            cvss31_base_score("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:N"),
            Some(0.0)
        );
        // Malformed / incomplete vectors are None, never a guess.
        assert_eq!(cvss31_base_score("not a vector"), None);
        assert_eq!(cvss31_base_score("CVSS:3.1/AV:N/AC:L"), None);
        assert_eq!(
            cvss31_base_score("CVSS:4.0/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"),
            None
        );
    }

    #[test]
    fn band_thresholds() {
        assert_eq!(band_from_cvss(9.0), CveBand::Critical);
        assert_eq!(band_from_cvss(10.0), CveBand::Critical);
        assert_eq!(band_from_cvss(7.0), CveBand::High);
        assert_eq!(band_from_cvss(8.9), CveBand::High);
        assert_eq!(band_from_cvss(4.0), CveBand::Medium);
        assert_eq!(band_from_cvss(0.1), CveBand::Low);
        assert_eq!(band_from_cvss(0.0), CveBand::Unknown);
    }

    #[test]
    fn parse_real_lodash_response() {
        let json: Value = serde_json::from_str(LODASH_VULN_JSON).unwrap();
        let findings = parse_osv_response(&json, "lodash", "4.17.20");
        assert_eq!(findings.len(), 4, "findings: {findings:?}");
        // CVE-2021-23337 is the alias of GHSA-35jh-r3h4-6jhm.
        let cmd_injection = findings
            .iter()
            .find(|f| f.id == "GHSA-35jh-r3h4-6jhm")
            .expect("CVE-2021-23337 record present");
        assert_eq!(cmd_injection.band, CveBand::High);
        assert_eq!(cmd_injection.fixed_version.as_deref(), Some("4.17.21"));
        assert!(cmd_injection.summary.contains("Command Injection"));
        // GHSA severity labels win: MODERATE → Medium.
        let redos = findings
            .iter()
            .find(|f| f.id == "GHSA-29mw-wpgm-hmr9")
            .expect("CVE-2020-28500 record present");
        assert_eq!(redos.band, CveBand::Medium);
        assert_eq!(redos.fixed_version.as_deref(), Some("4.17.21"));
        // The verdict over the whole set blocks (High present).
        assert!(verdict(findings).is_blocked());
    }

    #[test]
    fn parse_real_clean_response() {
        let json: Value = serde_json::from_str(CLEAN_JSON).unwrap();
        let findings = parse_osv_response(&json, "is-odd", "3.0.1");
        assert!(findings.is_empty());
        assert!(matches!(verdict(findings), CveCheck::Clean));
    }

    #[test]
    fn verdict_bands() {
        let finding = |band: CveBand| CveFinding {
            id: "GHSA-test".to_string(),
            summary: String::new(),
            band,
            cvss: None,
            fixed_version: None,
        };
        assert!(matches!(verdict(vec![]), CveCheck::Clean));
        assert!(matches!(
            verdict(vec![finding(CveBand::Low)]),
            CveCheck::Warnings { .. }
        ));
        assert!(matches!(
            verdict(vec![finding(CveBand::Unknown)]),
            CveCheck::Warnings { .. }
        ));
        assert!(verdict(vec![finding(CveBand::Critical)]).is_blocked());
        assert!(verdict(vec![finding(CveBand::Medium), finding(CveBand::High)]).is_blocked());
    }

    #[test]
    fn merge_priority_blocked_unchecked_warnings_clean() {
        let finding = |band: CveBand| CveFinding {
            id: "GHSA-test".to_string(),
            summary: String::new(),
            band,
            cvss: None,
            fixed_version: None,
        };
        let blocked = || CveCheck::Blocked { findings: vec![finding(CveBand::High)] };
        let warnings = || CveCheck::Warnings { findings: vec![finding(CveBand::Low)] };
        let unchecked = || CveCheck::Unchecked { reason: "no route".to_string() };

        assert!(merge_checks(vec![blocked(), CveCheck::Clean]).is_blocked());
        assert!(merge_checks(vec![blocked(), unchecked()]).is_blocked());
        // Coordinator decision: Unchecked outranks Warnings — an
        // unchecked spec must not be hidden behind a warning.
        assert!(matches!(
            merge_checks(vec![warnings(), unchecked()]),
            CveCheck::Unchecked { .. }
        ));
        assert!(matches!(
            merge_checks(vec![CveCheck::Clean, unchecked()]),
            CveCheck::Unchecked { .. }
        ));
        assert!(matches!(
            merge_checks(vec![warnings(), CveCheck::Clean]),
            CveCheck::Warnings { .. }
        ));
        assert!(matches!(
            merge_checks(vec![CveCheck::Clean, CveCheck::Clean]),
            CveCheck::Clean
        ));
    }

    #[test]
    fn serialize_shape_uses_status_tag() {
        let blocked = verdict(vec![CveFinding {
            id: "GHSA-x".to_string(),
            summary: "s".to_string(),
            band: CveBand::High,
            cvss: Some(7.5),
            fixed_version: Some("1.0.1".to_string()),
        }]);
        let text = serde_json::to_string(&blocked).unwrap();
        assert!(text.contains("\"status\":\"blocked\""), "{text}");
        assert!(text.contains("\"band\":\"high\""), "{text}");
        let unchecked = serde_json::to_string(&CveCheck::Unchecked {
            reason: "boom".to_string(),
        })
        .unwrap();
        assert!(unchecked.contains("\"status\":\"unchecked\""), "{unchecked}");
    }

    #[tokio::test]
    async fn config_remote_is_not_applicable_offline() {
        let config = McpServerConfig {
            transport: Some("http".to_string()),
            url: "https://example.com/mcp".to_string(),
            ..Default::default()
        };
        match check_config_cve(&config).await {
            CveCheck::NotApplicable { reason } => {
                assert_eq!(reason, "remote server — no package")
            }
            other => panic!("expected NotApplicable, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn config_vendored_is_not_applicable_offline() {
        let config = McpServerConfig {
            vendored: Some("infisical".to_string()),
            ..Default::default()
        };
        match check_config_cve(&config).await {
            CveCheck::NotApplicable { reason } => {
                assert!(reason.contains("vendored fork"), "{reason}")
            }
            other => panic!("expected NotApplicable, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn config_unpinned_spec_is_unchecked_offline() {
        // No version pin → Unchecked without touching the network.
        for args in [
            vec!["-y".to_string(), "lodash".to_string()],
            vec!["-y".to_string(), "lodash@latest".to_string()],
            vec!["-y".to_string(), "lodash@^4.17.20".to_string()],
        ] {
            let config = McpServerConfig {
                command: "npx".to_string(),
                args,
                ..Default::default()
            };
            match check_config_cve(&config).await {
                CveCheck::Unchecked { reason } => {
                    assert!(reason.contains("spec chưa ghim version exact"), "{reason}")
                }
                other => panic!("expected Unchecked, got {other:?}"),
            }
        }
    }

    /// Live OSV check — ignored by default (needs network; on this
    /// VM, export https_proxy/HTTPS_PROXY from the egress proxy
    /// first). Run with `cargo test -p boom-mcp osv -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn live_lodash_4_17_20_is_blocked() {
        let check = check_package_cve("npm", "lodash", "4.17.20").await;
        assert!(check.is_blocked(), "expected Blocked, got {check:?}");
        assert!(check
            .findings()
            .iter()
            .any(|f| f.id == "GHSA-35jh-r3h4-6jhm"
                && f.fixed_version.as_deref() == Some("4.17.21")));
    }
}
