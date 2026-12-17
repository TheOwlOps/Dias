//! Keyless geolocation helpers for automatic user-location detection
//! (the `get_current_location` cascade in [`super::memory`] and the
//! `PUT /api/settings/user-location-auto` report route).
//!
//! Two fixed, first-party endpoints only:
//!
//! - [`ip_lookup`] — `https://ipwho.is/` (keyless IP geolocation:
//!   city-level at best, labeled as such).
//! - [`reverse_geocode`] — OpenStreetMap Nominatim reverse geocoding
//!   (turn coordinates into a compact human label).
//!
//! These URLs are hardcoded and NO user/model input reaches them:
//! the only interpolated values are `lat`/`lon` after `f64`
//! finiteness + range validation. That is why they call the shared
//! [`super::http::client`] directly instead of going through the
//! SSRF-guarded fetch path in `tools/mod.rs` — that guard exists for
//! user-supplied URLs, which these are not. Both helpers are
//! timeout-bounded (≤ 8 s) and fail soft (`None`): a detection
//! attempt must never break the turn that asked for it.

use std::time::Duration;

use serde_json::Value;

use super::http;

/// The honesty label attached to every IP-derived location. IP
/// geolocation is city-level at best and often just the ISP/egress
/// region — it must never be presented as a street address. The
/// exact wording is part of the contract (tests pin it).
pub const IP_ACCURACY_LABEL: &str = "coarse (city-level, from IP — not a street address)";

/// The SERVER-owned honesty label for an auto-location record,
/// derived from its provenance (`source`) and reported accuracy —
/// never taken from the caller. A detection client (desktop shell,
/// the location cascade) only reports facts (source, coordinates,
/// accuracy in metres); what those facts may be CALLED is decided
/// here, in one place, so a flattering caller-supplied label
/// ("exact street address") can never stick to a coarse fix.
///
/// Wording mirrors the `get_current_location` cascade exactly:
/// IP results carry [`IP_ACCURACY_LABEL`] verbatim; browser/OS
/// results name the mechanism, with a `(±N m)` fragment only when
/// the reported accuracy rounds to at least 1 m (0, sub-0.5 and
/// non-finite all mean "unknown" — no fragment, so a label can
/// never claim `(±0 m)`).
pub fn derive_accuracy_label(source: &str, accuracy_m: Option<f64>) -> String {
    let positive = accuracy_m.filter(|m| m.is_finite() && m.round() >= 1.0);
    match source {
        "auto-ip" => IP_ACCURACY_LABEL.to_string(),
        "auto-browser" => match positive {
            Some(m) => format!("browser geolocation (±{} m)", m.round() as i64),
            None => "browser geolocation".to_string(),
        },
        _ => match positive {
            Some(m) => format!("operating-system location (±{} m)", m.round() as i64),
            None => "operating-system location".to_string(),
        },
    }
}

/// Hard bound for one geo lookup.
const GEO_TIMEOUT: Duration = Duration::from_secs(8);

/// What [`ip_lookup`] returns: a coarse label plus the coordinates
/// the service reported (so results can be stored and reused as a
/// map anchor, with their coarse provenance attached).
#[derive(Debug, Clone, PartialEq)]
pub struct IpLocation {
    pub label: String,
    pub lat: f64,
    pub lon: f64,
}

fn valid_coords(lat: f64, lon: f64) -> bool {
    lat.is_finite() && lon.is_finite() && (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)
}

/// Build the "City, Region, Country" label from ipwho.is fields,
/// skipping blanks and duplicates (city == region happens).
fn ip_label(city: Option<&str>, region: Option<&str>, country: Option<&str>) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in [city, region, country] {
        if let Some(part) = part.map(str::trim).filter(|p| !p.is_empty()) {
            if !parts.contains(&part) {
                parts.push(part);
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(", "))
    }
}

/// Parse an ipwho.is response body into an [`IpLocation`]. Pure, so
/// the shape handling is unit-testable without the network.
fn parse_ipwho(body: &Value) -> Option<IpLocation> {
    if body.get("success").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let lat = body.get("latitude").and_then(Value::as_f64)?;
    let lon = body.get("longitude").and_then(Value::as_f64)?;
    if !valid_coords(lat, lon) {
        return None;
    }
    let label = ip_label(
        body.get("city").and_then(Value::as_str),
        body.get("region").and_then(Value::as_str),
        body.get("country").and_then(Value::as_str),
    )?;
    Some(IpLocation { label, lat, lon })
}

/// Coarse location from the machine's public IP, via the keyless
/// `https://ipwho.is/` service. Returns `None` on any failure
/// (network, non-200, `success:false`, implausible coordinates).
pub async fn ip_lookup() -> Option<IpLocation> {
    let resp = http::client()
        .get("https://ipwho.is/")
        .timeout(GEO_TIMEOUT)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    parse_ipwho(&body)
}

/// Compose the compact label from a Nominatim `address` object:
/// the most local named area first (suburb / quarter / neighbourhood
/// / city_district), then city/town/village, then state/country —
/// duplicates and blanks skipped. Pure for unit tests.
fn label_from_address(address: &Value) -> Option<String> {
    let get = |key: &str| {
        address
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    let local = ["suburb", "quarter", "neighbourhood", "city_district"]
        .iter()
        .find_map(|k| get(k));
    let city = ["city", "town", "village"].iter().find_map(|k| get(k));
    let mut parts: Vec<&str> = Vec::new();
    for part in [local, city, get("state"), get("country")] {
        if let Some(part) = part {
            if !parts.contains(&part) {
                parts.push(part);
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(", "))
    }
}

/// Parse a Nominatim reverse-geocode response into a compact label:
/// address fields first, `display_name` as the fallback. Pure for
/// unit tests.
fn parse_nominatim(body: &Value) -> Option<String> {
    if let Some(address) = body.get("address") {
        if let Some(label) = label_from_address(address) {
            return Some(label);
        }
    }
    body.get("display_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// Reverse-geocode coordinates to a compact human label via OSM
/// Nominatim. Returns `None` on invalid coordinates or any failure.
pub async fn reverse_geocode(lat: f64, lon: f64) -> Option<String> {
    if !valid_coords(lat, lon) {
        return None;
    }
    // Fixed first-party URL; only validated numeric coordinates are
    // interpolated (see module doc).
    let url = format!(
        "https://nominatim.openstreetmap.org/reverse?format=jsonv2&addressdetails=1&lat={lat}&lon={lon}"
    );
    let resp = http::client()
        .get(url)
        .timeout(GEO_TIMEOUT)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    parse_nominatim(&body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ipwho_success_parses_label_and_coords() {
        let body = json!({
            "success": true,
            "city": "Ho Chi Minh City",
            "region": "Ho Chi Minh",
            "country": "Vietnam",
            "latitude": 10.762622,
            "longitude": 106.660172
        });
        let got = parse_ipwho(&body).expect("parses");
        assert_eq!(got.label, "Ho Chi Minh City, Ho Chi Minh, Vietnam");
        assert_eq!(got.lat, 10.762622);
        assert_eq!(got.lon, 106.660172);
    }

    #[test]
    fn ipwho_failure_or_implausible_coords_yield_none() {
        assert!(parse_ipwho(&json!({"success": false})).is_none());
        assert!(parse_ipwho(&json!({
            "success": true, "city": "X", "latitude": 123.0, "longitude": 0.0
        }))
        .is_none());
        assert!(parse_ipwho(&json!({"success": true, "latitude": 1.0, "longitude": 2.0})).is_none());
    }

    #[test]
    fn accuracy_label_is_derived_from_source_and_accuracy() {
        // IP: the coarse contract label verbatim, accuracy ignored.
        assert_eq!(derive_accuracy_label("auto-ip", None), IP_ACCURACY_LABEL);
        assert_eq!(derive_accuracy_label("auto-ip", Some(5.0)), IP_ACCURACY_LABEL);
        // Browser: mechanism named, (±N m) only for positive accuracy.
        assert_eq!(derive_accuracy_label("auto-browser", None), "browser geolocation");
        assert_eq!(
            derive_accuracy_label("auto-browser", Some(12.4)),
            "browser geolocation (±12 m)"
        );
        // OS: same pattern.
        assert_eq!(
            derive_accuracy_label("auto-os", None),
            "operating-system location"
        );
        assert_eq!(
            derive_accuracy_label("auto-os", Some(25.0)),
            "operating-system location (±25 m)"
        );
        // Zero / negative / NaN accuracy means "unknown": no fragment.
        assert_eq!(
            derive_accuracy_label("auto-os", Some(0.0)),
            "operating-system location"
        );
        assert_eq!(
            derive_accuracy_label("auto-browser", Some(f64::NAN)),
            "browser geolocation"
        );
        // Sub-0.5 m rounds to 0 — still "unknown", never "(±0 m)".
        assert_eq!(
            derive_accuracy_label("auto-browser", Some(0.4)),
            "browser geolocation"
        );
        assert_eq!(
            derive_accuracy_label("auto-os", Some(0.4)),
            "operating-system location"
        );
    }

    #[test]
    fn nominatim_label_prefers_local_area_then_city_then_state() {
        let body = json!({
            "display_name": "long, display, name, with, many, parts",
            "address": {
                "suburb": "Phường Bến Nghé",
                "city": "Hồ Chí Minh",
                "state": "Hồ Chí Minh",
                "country": "Việt Nam"
            }
        });
        assert_eq!(
            parse_nominatim(&body).as_deref(),
            Some("Phường Bến Nghé, Hồ Chí Minh, Việt Nam")
        );
    }

    /// Live plumbing check (real network through the shared client):
    /// run explicitly with `cargo test -- --ignored live_`.
    #[tokio::test]
    #[ignore = "live network check"]
    async fn live_ip_lookup_and_reverse_geocode() {
        let ip = ip_lookup().await.expect("ipwho.is reachable");
        assert!(!ip.label.is_empty());
        let label = reverse_geocode(10.776, 106.701)
            .await
            .expect("nominatim reachable");
        assert!(!label.is_empty());
    }

    #[test]
    fn nominatim_falls_back_to_display_name() {
        let body = json!({"display_name": "Somewhere, Earth", "address": {}});
        assert_eq!(parse_nominatim(&body).as_deref(), Some("Somewhere, Earth"));
        assert!(parse_nominatim(&json!({})).is_none());
    }
}
