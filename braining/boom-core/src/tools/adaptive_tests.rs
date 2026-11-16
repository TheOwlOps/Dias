//! Tests for adaptive relocation. The fixtures are one product
//! page in three versions: V1 the original markup, V2 the same
//! page after a redesign (classes renamed, a wrapper inserted,
//! siblings reordered), V3 the page with the price element truly
//! removed. The headline flow is the before/after pair: selectors
//! alone fail on V2 (the BEFORE), and with a fingerprint stored
//! from V1 the same spec extracts the same data from V2 via
//! relocation, disclosed as such (the AFTER) — while V3 must
//! still come back honestly empty.

use super::*;
use crate::tools::scrape::parse_html;

const ORIGIN: &str = "https://shop.example";

const V1: &str = r#"<!DOCTYPE html>
<html><head><title>Trail Boots — Outdoor Shop</title></head><body>
<header class="site-head"><span class="brand">Outdoor Shop</span></header>
<main>
  <article class="product" data-sku="BK-1042">
    <h1 class="product-title">Men's Trail Boots</h1>
    <div class="buy-box">
      <span class="price-value" data-currency="USD">$129.00</span>
      <button class="add-cart" type="button">Add to cart</button>
    </div>
    <p class="stock-note">In stock, ships in 24h</p>
  </article>
</main>
<footer class="site-foot"><span class="foot-note">Free returns within 30 days</span></footer>
</body></html>"#;

/// The redesign: every class the spec relies on is renamed, the
/// price span gained a wrapper div, and the buy-box children were
/// reordered. Text content, data attributes and structure intent
/// are unchanged.
const V2: &str = r#"<!DOCTYPE html>
<html><head><title>Trail Boots — Outdoor Shop</title></head><body>
<header class="site-head"><span class="brand">Outdoor Shop</span></header>
<main>
  <article class="product-card" data-sku="BK-1042">
    <h1 class="ttl-9">Men's Trail Boots</h1>
    <div class="purchase-panel">
      <button class="add-cart" type="button">Add to cart</button>
      <div class="pp-row">
        <span class="amount-x7" data-currency="USD">$129.00</span>
      </div>
    </div>
    <p class="stock-note">In stock, ships in 24h</p>
  </article>
</main>
<footer class="site-foot"><span class="foot-note">Free returns within 30 days</span></footer>
</body></html>"#;

/// The price element is GONE — replaced by a note paragraph in a
/// different tag. Relocation must not invent a value.
const V3: &str = r#"<!DOCTYPE html>
<html><head><title>Trail Boots — Outdoor Shop</title></head><body>
<header class="site-head"><span class="brand">Outdoor Shop</span></header>
<main>
  <article class="product" data-sku="BK-1042">
    <h1 class="product-title">Men's Trail Boots</h1>
    <div class="buy-box">
      <p class="price-note">Price unavailable</p>
      <button class="add-cart" type="button">Add to cart</button>
    </div>
    <p class="stock-note">In stock, ships in 24h</p>
  </article>
</main>
<footer class="site-foot"><span class="foot-note">Free returns within 30 days</span></footer>
</body></html>"#;

fn spec() -> ExtractSpec {
    parse_extract_arg(&serde_json::json!({
        "price": "span.price-value",
        "title": "h1.product-title",
        "sku": {"selector": "article.product", "attribute": "data-sku"},
    }))
    .unwrap()
}

fn run(html: &str, store: Option<&mut FingerprintStore>) -> (Value, bool) {
    let tree = parse_html(html);
    extract_fields(&tree, ORIGIN, &spec(), store, 1_700_000_000)
}

#[test]
fn seq_ratio_matches_difflib() {
    assert_eq!(str_ratio("", ""), 1.0);
    assert_eq!(str_ratio("abc", ""), 0.0);
    assert_eq!(str_ratio("abcd", "abcd"), 1.0);
    assert_eq!(str_ratio("abcd", "abce"), 0.75);
    assert_eq!(str_ratio("xyz", "abc"), 0.0);
    // difflib: SequenceMatcher(None, "kitten", "sitting").ratio()
    let r = str_ratio("kitten", "sitting");
    assert!((r - 8.0 / 13.0).abs() < 0.001, "kitten/sitting ratio {r}");
    let tags_a: Vec<String> = vec!["html".into(), "body".into(), "div".into()];
    let tags_b: Vec<String> = vec!["html".into(), "body".into(), "span".into()];
    assert!((seq_ratio(&tags_a, &tags_b) - 4.0 / 6.0).abs() < 0.001);
}

#[test]
fn selector_parse_accepts_the_supported_subset() {
    for ok in [
        "span",
        "*",
        ".price-value",
        "#main",
        "span.price-value",
        "article.product[data-sku]",
        "article[data-sku=\"BK-1042\"]",
        "div > span",
        "div>span",
        "main article span",
        "ul li:nth-of-type(2)",
        "div.buy-box > span.price-value",
    ] {
        assert!(parse_selector(ok).is_ok(), "should parse: {ok}");
    }
}

#[test]
fn selector_parse_rejects_what_it_cannot_mean() {
    for bad in [
        "",
        "  ",
        "> div",
        "div >",
        "div >> span",
        "div + span",
        "div ~ span",
        "[attr",
        "div[attr=\"x\"",
        "div:hover",
        "div:nth-of-type(x)",
        "#",
        ".",
    ] {
        assert!(parse_selector(bad).is_err(), "should reject: {bad:?}");
    }
}

#[test]
fn find_all_and_generated_selector_roundtrip() {
    let tree = parse_html(V1);
    let located = locate_all(&tree);
    let sel = parse_selector("div.buy-box > span.price-value").unwrap();
    let hits = find_all(&tree, &located, &sel);
    assert_eq!(hits.len(), 1);
    let generated = generate_selector(&located[hits[0]]);
    assert_eq!(generated, "html > body > main > article > div > span");
    // The generated selector finds the same element again.
    let sel2 = parse_selector(&generated).unwrap();
    let hits2 = find_all(&tree, &located, &sel2);
    assert_eq!(hits2, hits);
    // Descendant vs child: the price span is NOT a child of article.
    let child = parse_selector("article > span").unwrap();
    assert!(find_all(&tree, &located, &child).is_empty());
    let desc = parse_selector("article span").unwrap();
    assert_eq!(find_all(&tree, &located, &desc).len(), 1);
    // nth-of-type: the button is the first button in its parent.
    let nth = parse_selector("button:nth-of-type(1)").unwrap();
    assert_eq!(find_all(&tree, &located, &nth).len(), 1);
}

#[test]
fn generated_selector_anchors_at_nearest_id() {
    let tree = parse_html(
        r#"<html><body><div id="buy"><p><span class="x">hi</span></p></div></body></html>"#,
    );
    let located = locate_all(&tree);
    let sel = parse_selector("span.x").unwrap();
    let hits = find_all(&tree, &located, &sel);
    assert_eq!(hits.len(), 1);
    assert_eq!(generate_selector(&located[hits[0]]), "#buy > p > span");
}

#[test]
fn baseline_extraction_on_original_markup() {
    let mut store = FingerprintStore::default();
    let (out, dirty) = run(V1, Some(&mut store));
    assert!(dirty, "a first successful run stores fingerprints");
    assert_eq!(out["price"]["value"], "$129.00");
    assert_eq!(out["price"]["relocated"], false);
    assert_eq!(out["title"]["value"], "Men's Trail Boots");
    assert_eq!(out["sku"]["value"], "BK-1042");
    // All three fingerprints are in memory now.
    for f in ["price", "title", "sku"] {
        assert!(store.get(ORIGIN, f).is_some(), "missing fingerprint for {f}");
    }
}

/// BEFORE: against the redesigned page, the same spec with an
/// empty memory extracts nothing — selectors alone are brittle.
#[test]
fn before_selectors_alone_fail_on_redesign() {
    let mut store = FingerprintStore::default();
    let (out, _) = run(V2, Some(&mut store));
    for f in ["price", "title", "sku"] {
        assert_eq!(out[f]["value"], Value::Null, "{f} should miss: {out}");
        assert!(
            out[f]["error"].as_str().unwrap().contains("no fingerprint"),
            "{f} error should explain the missing memory: {out}"
        );
    }
}

/// AFTER: with fingerprints stored from V1, the redesigned page
/// yields the same data — via relocation, disclosed with scores.
#[test]
fn after_relocation_heals_the_redesign() {
    let mut store = FingerprintStore::default();
    let (v1, _) = run(V1, Some(&mut store));
    assert_eq!(v1["price"]["value"], "$129.00");

    let (v2, _) = run(V2, Some(&mut store));
    assert_eq!(v2["price"]["value"], "$129.00");
    assert_eq!(v2["price"]["relocated"], true);
    let score = v2["price"]["score"].as_f64().unwrap();
    // Calibration record (visible with --nocapture): the redesign
    // fixture's true-positive scores, against the 55% floor.
    eprintln!(
        "relocation scores on V2: price={score}, title={}, sku={}",
        v2["title"]["score"], v2["sku"]["score"]
    );
    assert!(
        score >= DEFAULT_FLOOR && score < 100.0,
        "relocated price score {score} should be a real, imperfect match"
    );
    assert_eq!(v2["title"]["value"], "Men's Trail Boots");
    assert_eq!(v2["title"]["relocated"], true);
    assert_eq!(v2["sku"]["value"], "BK-1042");
    assert_eq!(v2["sku"]["relocated"], true);
    // The disclosure names the selector that actually matched.
    assert!(
        v2["price"]["matched_selector"]
            .as_str()
            .unwrap()
            .ends_with("span"),
        "matched_selector: {v2}"
    );

    // Self-healing compounds: a second run over the redesigned
    // page relocates against the UPDATED fingerprint, which now
    // describes the element exactly (score ~100).
    let (v2b, _) = run(V2, Some(&mut store));
    assert_eq!(v2b["price"]["value"], "$129.00");
    assert_eq!(v2b["price"]["relocated"], true);
    let score2 = v2b["price"]["score"].as_f64().unwrap();
    assert!(score2 >= 99.0, "second-run score {score2} should be ~100");
}

/// The negative fixture: the element is truly gone. Relocation
/// must return an honest miss, not the "Price unavailable" note
/// or any other element's text.
#[test]
fn gone_element_stays_an_honest_miss() {
    let mut store = FingerprintStore::default();
    let _ = run(V1, Some(&mut store));
    let (v3, _) = run(V3, Some(&mut store));
    assert_eq!(v3["price"]["value"], Value::Null);
    let err = v3["price"]["error"].as_str().unwrap();
    assert!(err.contains("similarity floor"), "error: {err}");
    assert!(err.contains("gone"), "error: {err}");
    // The fields whose selectors still match are unaffected.
    assert_eq!(v3["title"]["value"], "Men's Trail Boots");
    assert_eq!(v3["title"]["relocated"], false);
    assert_eq!(v3["sku"]["value"], "BK-1042");
}

#[test]
fn multiple_extraction_collects_all_matches() {
    let html = r#"<html><body><ul>
      <li class="card"><span class="card-price">$10</span></li>
      <li class="card"><span class="card-price">$20</span></li>
      <li class="card"><span class="card-price">$30</span></li>
    </ul></body></html>"#;
    let spec = parse_extract_arg(&serde_json::json!({
        "prices": {"selector": "span.card-price", "multiple": true},
    }))
    .unwrap();
    let tree = parse_html(html);
    let (out, _) = extract_fields(&tree, ORIGIN, &spec, None, 1);
    assert_eq!(out["prices"]["value"], serde_json::json!(["$10", "$20", "$30"]));
    assert_eq!(out["prices"]["count"], 3);
}

#[test]
fn missing_attribute_is_an_honest_null_not_a_relocation() {
    let spec = parse_extract_arg(&serde_json::json!({
        "sku": {"selector": "article.product", "attribute": "data-nonexistent"},
    }))
    .unwrap();
    let tree = parse_html(V1);
    let mut store = FingerprintStore::default();
    let (out, _) = extract_fields(&tree, ORIGIN, &spec, Some(&mut store), 1);
    assert_eq!(out["sku"]["value"], Value::Null);
    assert!(
        out["sku"]["error"]
            .as_str()
            .unwrap()
            .contains("no attribute 'data-nonexistent'")
    );
    // The element WAS found, so its fingerprint is stored anyway.
    assert!(store.get(ORIGIN, "sku").is_some());
}

#[test]
fn identical_element_scores_100() {
    let tree = parse_html(V1);
    let located = locate_all(&tree);
    let sel = parse_selector("span.price-value").unwrap();
    let hits = find_all(&tree, &located, &sel);
    let print = capture(&located[hits[0]]);
    assert_eq!(similarity(&print, &print), 100.0);
    let (idx, score) = relocate(&located, &print, DEFAULT_FLOOR).unwrap();
    assert_eq!(idx, hits[0]);
    assert_eq!(score, 100.0);
}

#[test]
fn store_roundtrips_through_disk() {
    let mut store = FingerprintStore::default();
    let _ = run(V1, Some(&mut store));
    let dir = std::env::temp_dir().join(format!("boom-adaptive-test-{}", std::process::id()));
    let path = dir.join("fingerprints.json");
    store.save(&path).unwrap();
    let loaded = FingerprintStore::load(&path);
    let orig = store.get(ORIGIN, "price").unwrap();
    let back = loaded.get(ORIGIN, "price").unwrap();
    assert_eq!(orig.print, back.print);
    assert_eq!(orig.selector, "span.price-value");
    let _ = std::fs::remove_dir_all(&dir);
    // A corrupt file loads as an empty store, never an error.
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&path, "{not json").unwrap();
    assert!(FingerprintStore::load(&path).get(ORIGIN, "price").is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parse_extract_arg_validates() {
    assert!(parse_extract_arg(&serde_json::json!({"a": "span"})).is_ok());
    assert!(parse_extract_arg(&serde_json::json!({})).is_err());
    assert!(parse_extract_arg(&serde_json::json!({"a": 3})).is_err());
    assert!(parse_extract_arg(&serde_json::json!({"a": {"attribute": "href"}})).is_err());
    assert!(parse_extract_arg(&serde_json::json!({"a": "div >> span"})).is_err());
    assert!(parse_extract_arg(&serde_json::json!(["span"])).is_err());
}

#[test]
fn concurrent_extraction_cycles_never_lose_fingerprints() {
    // Store-race repro (audit V4): scrape.rs's apply_selector_
    // extraction composes FingerprintStore::load → extract_fields
    // → save with NO lock, and same-turn parallel web_scrape calls
    // with `extract` (plus subagent children sharing the parent
    // bot's workspace) run that cycle concurrently — each writer
    // loads the same snapshot and the last save drops the others'
    // learned fingerprints. Writers go through the production
    // composition (extract_fields_persisting — the call scrape.rs
    // makes), one distinct origin per writer so no two writers
    // share a key. On the pre-fix composition (an unlocked
    // load → extract → save in scrape.rs) this lost fingerprints.
    let dir = std::env::temp_dir().join(format!(
        "boom-adaptive-race-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("scrape_fingerprints.json");
    const THREADS: usize = 8;
    std::thread::scope(|scope| {
        for t in 0..THREADS {
            let path = &path;
            scope.spawn(move || {
                let origin = format!("https://shop{t}.example");
                let tree = parse_html(V1);
                let (_, save_error) = extract_fields_persisting(
                    &tree,
                    &origin,
                    &spec(),
                    Some(path),
                    1_700_000_000,
                );
                assert!(save_error.is_none(), "fingerprint save must succeed");
            });
        }
    });
    let store = FingerprintStore::load(&path);
    for t in 0..THREADS {
        let origin = format!("https://shop{t}.example");
        for field in ["price", "title", "sku"] {
            assert!(
                store.get(&origin, field).is_some(),
                "fingerprint for {origin}/{field} must persist"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
