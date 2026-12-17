//! Tests for Deal Watcher (`tools/price_watch.rs`): the store's
//! per-bot isolation, the alert rule, deterministic price
//! extraction, the tool's turn-context identity discipline, and a
//! live fixture loop (local HTTP page → extract → record → alert).

use std::path::PathBuf;
use std::sync::Arc;

use super::*;
use crate::groups::bot_factory::{BotFactoryContext, BotFactoryExecutor, BOT_FACTORY_CONTEXT};
use crate::groups::bot_factory::{CreateBotRequest, CreatedBot};

fn tmp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dias-price-watch-test-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const T0: i64 = 1_700_000_000;

// ---------------------------------------------------------------------------
// Number parsing + extraction
// ---------------------------------------------------------------------------

#[test]
fn parse_price_number_handles_common_formats() {
    assert_eq!(parse_price_number("1299"), Some(1299.0));
    assert_eq!(parse_price_number("1299.00"), Some(1299.0));
    assert_eq!(parse_price_number("1,299.00"), Some(1299.0));
    assert_eq!(parse_price_number("1.299,00"), Some(1299.0));
    assert_eq!(parse_price_number("1.299.000"), Some(1_299_000.0));
    assert_eq!(parse_price_number("1299,50"), Some(1299.5));
    assert_eq!(parse_price_number("1,299"), Some(1299.0));
    assert_eq!(parse_price_number("12.99"), Some(12.99));
    assert_eq!(parse_price_number("$ 42"), Some(42.0));
    assert_eq!(parse_price_number(""), None);
    assert_eq!(parse_price_number("abc"), None);
    assert_eq!(parse_price_number("0"), None);
    assert_eq!(parse_price_number("0.00"), None);
}

#[test]
fn extract_price_prefers_structured_data() {
    let html = r#"<html><head>
      <script type="application/ld+json">{"@type":"Product","offers":{"priceCurrency":"USD","price":129.00}}</script>
      </head><body><p>Was $199.00, great deal</p></body></html>"#;
    let (price, cur) = extract_price(html, "Was $199.00").unwrap();
    assert_eq!(price, 129.0);
    assert_eq!(cur.as_deref(), Some("USD"));
}

#[test]
fn extract_price_reads_meta_and_itemprop() {
    let html = r#"<meta property="og:price:amount" content="59.99"><body><p>hello</p></body>"#;
    assert_eq!(extract_price(html, "hello").unwrap().0, 59.99);
    let html2 = r#"<span itemprop="price" content="250000">250.000₫</span>"#;
    assert_eq!(extract_price(html2, "").unwrap().0, 250000.0);
}

#[test]
fn extract_price_falls_back_to_visible_text() {
    let (price, cur) = extract_price("<body>no structured</body>", "Only $42.50 today").unwrap();
    assert_eq!(price, 42.50);
    assert_eq!(cur.as_deref(), Some("USD"));
    let (price2, cur2) = extract_price("", "Giá: 1.299.000₫").unwrap();
    assert_eq!(price2, 1_299_000.0);
    assert_eq!(cur2.as_deref(), Some("VND"));
    assert!(extract_price("<body>free</body>", "no prices here").is_none());
}

// ---------------------------------------------------------------------------
// Stock extraction
// ---------------------------------------------------------------------------

#[test]
fn extract_stock_reads_json_ld_availability() {
    let in_html = r#"<script type="application/ld+json">{"@type":"Product","offers":{"availability":"https://schema.org/InStock","price":10}}</script>"#;
    assert_eq!(extract_stock(in_html, ""), Some(StockStatus::InStock));
    let out_html = r#"<script type="application/ld+json">{"@type":"Product","offers":{"availability":"https://schema.org/OutOfStock"}}</script>"#;
    assert_eq!(extract_stock(out_html, ""), Some(StockStatus::OutOfStock));
    let sold_html = r#"<script type="application/ld+json">{"offers":{"availability":"http://schema.org/SoldOut"}}</script>"#;
    assert_eq!(extract_stock(sold_html, ""), Some(StockStatus::OutOfStock));
    let disc_html = r#"<script type="application/ld+json">{"offers":{"availability":"https://schema.org/Discontinued"}}</script>"#;
    assert_eq!(extract_stock(disc_html, ""), Some(StockStatus::OutOfStock));
}

#[test]
fn extract_stock_reads_meta_and_itemprop_availability() {
    let meta_in = r#"<meta property="product:availability" content="in stock">"#;
    assert_eq!(extract_stock(meta_in, ""), Some(StockStatus::InStock));
    let meta_out = r#"<meta content="out of stock" property="product:availability">"#;
    assert_eq!(extract_stock(meta_out, ""), Some(StockStatus::OutOfStock));
    let micro = r#"<link itemprop="availability" href="https://schema.org/InStock"/>"#;
    assert_eq!(extract_stock(micro, ""), Some(StockStatus::InStock));
}

#[test]
fn extract_stock_reads_visible_text_en_and_vi() {
    assert_eq!(extract_stock("", "Only a few left — In Stock"), Some(StockStatus::InStock));
    assert_eq!(extract_stock("", "Add to Cart"), Some(StockStatus::InStock));
    assert_eq!(extract_stock("", "Buy Now"), Some(StockStatus::InStock));
    assert_eq!(extract_stock("", "This item is Out of Stock"), Some(StockStatus::OutOfStock));
    assert_eq!(extract_stock("", "Sold Out"), Some(StockStatus::OutOfStock));
    assert_eq!(extract_stock("", "Currently unavailable"), Some(StockStatus::OutOfStock));
    assert_eq!(extract_stock("", "Còn hàng — mua ngay"), Some(StockStatus::InStock));
    assert_eq!(extract_stock("", "Hết hàng"), Some(StockStatus::OutOfStock));
    assert_eq!(extract_stock("", "Tạm hết hàng"), Some(StockStatus::OutOfStock));
}

#[test]
fn extract_stock_never_guesses() {
    // Both sides in the visible text: contradictory → no evidence.
    assert_eq!(extract_stock("", "Out of stock here, but in stock at our other store — add to cart"), None);
    // No stock evidence at all.
    assert_eq!(extract_stock("<body>hello</body>", "A fine product, $42"), None);
    // PreOrder / BackOrder are ambiguous structured values.
    let pre = r#"<script type="application/ld+json">{"offers":{"availability":"https://schema.org/PreOrder"}}</script>"#;
    assert_eq!(extract_stock(pre, ""), None);
    let back = r#"<meta property="product:availability" content="backorder">"#;
    assert_eq!(extract_stock(back, ""), None);
    // Structured evidence beats visible text.
    let out_html = r#"<script type="application/ld+json">{"offers":{"availability":"https://schema.org/OutOfStock"}}</script>"#;
    assert_eq!(extract_stock(out_html, "Add to cart"), Some(StockStatus::OutOfStock));
}

// ---------------------------------------------------------------------------
// Alert rule
// ---------------------------------------------------------------------------

#[test]
fn alert_rule_target_and_any_drop() {
    // Target: first sight at/below target alerts; same price never twice.
    assert!(should_alert(Some(100.0), None, None, 90.0));
    assert!(!should_alert(Some(100.0), None, None, 110.0));
    assert!(!should_alert(Some(100.0), Some(90.0), Some(90.0), 90.0));
    // Still below target but a further drop alerts again.
    assert!(should_alert(Some(100.0), Some(90.0), Some(90.0), 80.0));
    // Crossing down through the target alerts.
    assert!(should_alert(Some(100.0), Some(120.0), None, 100.0));
    // No target: any strict drop alerts, a rise or flat never does.
    assert!(should_alert(None, Some(120.0), None, 119.0));
    assert!(!should_alert(None, Some(120.0), None, 120.0));
    assert!(!should_alert(None, Some(120.0), None, 130.0));
    assert!(!should_alert(None, None, None, 50.0));
}

#[test]
fn drop_pct_rounds_and_rejects_non_drops() {
    assert_eq!(drop_pct(100.0, 80.0), Some(20));
    assert_eq!(drop_pct(3.0, 2.0), Some(33));
    assert_eq!(drop_pct(200.0, 199.0), Some(1)); // 0.5% rounds up
    assert_eq!(drop_pct(100.0, 100.0), None);
    assert_eq!(drop_pct(100.0, 120.0), None);
    assert_eq!(drop_pct(0.0, 0.0), None);
}

#[test]
fn alert_json_carries_drop_pct_for_the_bot() {
    let alert = PriceAlert {
        id: "alert_1".to_string(),
        watch_id: "watch_1".to_string(),
        bot_id: "bot_a".to_string(),
        url: "https://example.com/p1".to_string(),
        note: "Widget".to_string(),
        old_price: Some(100.0),
        new_price: 80.0,
        target_price: None,
        currency: Some("USD".to_string()),
        created_at: T0,
        seen: false,
    };
    assert_eq!(alert_json(&alert)["drop_pct"], serde_json::json!(20));
    let no_old = PriceAlert { old_price: None, ..alert };
    assert!(alert_json(&no_old)["drop_pct"].is_null());
}

// ---------------------------------------------------------------------------
// Store: isolation, lifecycle, dedupe
// ---------------------------------------------------------------------------

#[test]
fn store_create_list_remove_are_per_bot() {
    let home = tmp_home("isolation");
    let a = create_watch_at(&home, "bot_a", "https://example.com/p1", Some(100.0), "Widget", T0).unwrap();
    create_watch_at(&home, "bot_b", "https://example.com/p2", None, "", T0).unwrap();
    assert_eq!(list_watches_at(&home, "bot_a").len(), 1);
    assert_eq!(list_watches_at(&home, "bot_a")[0].id, a.id);
    assert_eq!(list_watches_at(&home, "bot_b").len(), 1);
    // Bot B cannot remove bot A's watch — and is told nothing.
    assert!(!remove_watch_at(&home, "bot_b", &a.id).unwrap());
    assert_eq!(list_watches_at(&home, "bot_a").len(), 1);
    // The owner bot can.
    assert!(remove_watch_at(&home, "bot_a", &a.id).unwrap());
    assert!(list_watches_at(&home, "bot_a").is_empty());
    // Duplicate URL for the same bot is refused; another bot may watch it.
    create_watch_at(&home, "bot_a", "https://example.com/dup", None, "", T0).unwrap();
    assert!(create_watch_at(&home, "bot_a", "https://example.com/dup", None, "", T0).is_err());
    assert!(create_watch_at(&home, "bot_b", "https://example.com/dup", None, "", T0).is_ok());
    // Bad inputs are refused.
    assert!(create_watch_at(&home, "bot_a", "ftp://example.com/x", None, "", T0).is_err());
    assert!(create_watch_at(&home, "bot_a", "https://example.com/x", Some(-5.0), "", T0).is_err());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn record_check_baseline_then_drop_alerts_once() {
    let home = tmp_home("lifecycle");
    let w = create_watch_at(&home, "bot_a", "https://example.com/p", Some(100.0), "Gadget", T0).unwrap();
    // Baseline (create-time) observation below target: NO alert.
    let alert = record_check_at(&home, &w.id, 90.0, Some("USD".into()), T0 + 10, true).unwrap();
    assert!(alert.is_none());
    assert!(list_alerts_at(&home, "bot_a").is_empty());
    // A rise, then a drop back below target: the crossing alerts.
    assert!(record_check_at(&home, &w.id, 120.0, None, T0 + 20, false).unwrap().is_none());
    let alert = record_check_at(&home, &w.id, 95.0, None, T0 + 30, false).unwrap();
    let alert = alert.expect("crossing below target must alert");
    assert_eq!(alert.new_price, 95.0);
    assert_eq!(alert.old_price, Some(120.0));
    assert_eq!(alert.bot_id, "bot_a");
    // The same price checked again: no second alert.
    assert!(record_check_at(&home, &w.id, 95.0, None, T0 + 40, false).unwrap().is_none());
    // A further drop alerts again; history + state moved.
    assert!(record_check_at(&home, &w.id, 80.0, None, T0 + 50, false).unwrap().is_some());
    let watches = list_watches_at(&home, "bot_a");
    assert_eq!(watches[0].last_price, Some(80.0));
    assert_eq!(watches[0].history.len(), 5);
    assert_eq!(list_alerts_at(&home, "bot_a").len(), 2);
    assert!(list_alerts_at(&home, "bot_b").is_empty());
    // Failed checks stamp the error and keep the last price.
    record_error_at(&home, &w.id, "fetch failed: dias", T0 + 60).unwrap();
    let w2 = &list_watches_at(&home, "bot_a")[0];
    assert_eq!(w2.last_status, "error");
    assert_eq!(w2.last_price, Some(80.0));
    let _ = std::fs::remove_dir_all(&home);
}

// ---------------------------------------------------------------------------
// Restock transitions
// ---------------------------------------------------------------------------

#[test]
fn restock_fires_only_on_out_to_in_transition() {
    let home = tmp_home("restock");
    let w = create_watch_at(&home, "bot_a", "https://example.com/p", None, "Gadget", T0).unwrap();
    let stock_check = |price: f64, stock: Option<StockStatus>, at: i64, baseline: bool| {
        record_check_stock_at(&home, &w.id, price, Some("USD".into()), stock, at, baseline).unwrap()
    };
    // Baseline out of stock: sets state, fires nothing.
    let out = stock_check(50.0, Some(StockStatus::OutOfStock), T0 + 10, true);
    assert!(out.restock.is_none());
    assert_eq!(list_watches_at(&home, "bot_a")[0].last_stock, Some(StockStatus::OutOfStock));
    // out → out: nothing.
    assert!(stock_check(50.0, Some(StockStatus::OutOfStock), T0 + 20, false).restock.is_none());
    // out → in: exactly one restock, priced from this check.
    let out = stock_check(45.0, Some(StockStatus::InStock), T0 + 30, false);
    let restock = out.restock.expect("out→in must record a restock");
    assert_eq!(restock.bot_id, "bot_a");
    assert_eq!(restock.watch_id, w.id);
    assert_eq!(restock.price, Some(45.0));
    assert_eq!(restock.currency.as_deref(), Some("USD"));
    assert!(!restock.seen);
    // in → in: nothing more.
    assert!(stock_check(45.0, Some(StockStatus::InStock), T0 + 40, false).restock.is_none());
    // in → out: no restock (that is the opposite news).
    assert!(stock_check(45.0, Some(StockStatus::OutOfStock), T0 + 50, false).restock.is_none());
    assert_eq!(list_restocks_at(&home, "bot_a").len(), 1);
    assert!(list_restocks_at(&home, "bot_b").is_empty());
    // Restocks share the alert seen route's store op.
    assert!(mark_alert_seen_at(&home, "bot_a", &restock.id).unwrap());
    assert!(list_restocks_at(&home, "bot_a")[0].seen);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn restock_survives_a_no_evidence_check_in_between() {
    let home = tmp_home("restock-none-gap");
    let w = create_watch_at(&home, "bot_a", "https://example.com/p", None, "", T0).unwrap();
    // First (non-baseline) sighting is out of stock: no restock,
    // but the state is now known.
    let out = record_check_stock_at(&home, &w.id, 50.0, None, Some(StockStatus::OutOfStock), T0 + 10, false).unwrap();
    assert!(out.restock.is_none());
    // A check with NO stock evidence must not reset the state.
    let out = record_check_stock_at(&home, &w.id, 50.0, None, None, T0 + 20, false).unwrap();
    assert!(out.restock.is_none());
    assert_eq!(list_watches_at(&home, "bot_a")[0].last_stock, Some(StockStatus::OutOfStock));
    // Back in stock after the gap: the transition still fires.
    let out = record_check_stock_at(&home, &w.id, 50.0, None, Some(StockStatus::InStock), T0 + 30, false).unwrap();
    assert!(out.restock.is_some(), "None evidence must not swallow the out→in transition");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn extract_stock_handles_negated_in_stock_phrases() {
    assert_eq!(
        extract_stock("", "Sản phẩm hiện không còn hàng"),
        Some(StockStatus::OutOfStock)
    );
    assert_eq!(
        extract_stock("", "Item is currently not in stock"),
        Some(StockStatus::OutOfStock)
    );
}

#[test]
fn legacy_store_without_stock_fields_still_loads() {
    let home = tmp_home("legacy-store");
    // A store written before restock existed: no `last_stock` on
    // the watch, no `restocks` key at all.
    let body = serde_json::json!({
        "watches": [{
            "id": "watch_old",
            "bot_id": "bot_a",
            "url": "https://example.com/old",
            "note": "Old watch",
            "created_at": T0,
            "last_status": "ok",
            "history": []
        }],
        "alerts": []
    });
    std::fs::write(store_path(&home), body.to_string()).unwrap();
    let store = load_store_at(&home);
    assert_eq!(store.watches.len(), 1);
    assert_eq!(store.watches[0].last_stock, None);
    assert!(store.restocks.is_empty());
    // watch_json always carries the key (null when unknown).
    assert!(watch_json(&store.watches[0])["last_stock"].is_null());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn due_watches_respect_the_check_interval() {
    let home = tmp_home("due");
    let w = create_watch_at(&home, "bot_a", "https://example.com/p", None, "", T0).unwrap();
    assert_eq!(due_watches_at(&home, T0).len(), 1);
    record_check_at(&home, &w.id, 10.0, None, T0, true).unwrap();
    assert!(due_watches_at(&home, T0 + CHECK_INTERVAL_SECS - 1).is_empty());
    assert_eq!(due_watches_at(&home, T0 + CHECK_INTERVAL_SECS).len(), 1);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn remove_watches_for_bot_purges_only_that_bot() {
    let home = tmp_home("purge");
    create_watch_at(&home, "bot_a", "https://example.com/1", None, "", T0).unwrap();
    let wb = create_watch_at(&home, "bot_b", "https://example.com/2", None, "", T0).unwrap();
    record_check_at(&home, &wb.id, 10.0, None, T0, true).unwrap();
    record_check_at(&home, &wb.id, 5.0, None, T0 + 1, false).unwrap();
    assert_eq!(remove_watches_for_bot_at(&home, "bot_a").unwrap(), 1);
    assert!(list_watches_at(&home, "bot_a").is_empty());
    assert_eq!(list_watches_at(&home, "bot_b").len(), 1);
    assert_eq!(list_alerts_at(&home, "bot_b").len(), 1);
    let _ = std::fs::remove_dir_all(&home);
}

// ---------------------------------------------------------------------------
// Tool: identity comes from the turn context, never from args
// ---------------------------------------------------------------------------

struct StubExecutor;

#[async_trait::async_trait]
impl BotFactoryExecutor for StubExecutor {
    async fn create_bot(
        &self,
        _ctx: &BotFactoryContext,
        _req: &CreateBotRequest,
    ) -> Result<CreatedBot, String> {
        Err("stub".to_string())
    }
}

async fn run_tool_as(bot_id: &str, args: serde_json::Value) -> Result<Value, ToolError> {
    let factory = BotFactoryContext {
        executor: Arc::new(StubExecutor),
        group_id: None,
        requester_bot_id: bot_id.to_string(),
        requester_bot_name: "Test".to_string(),
    };
    BOT_FACTORY_CONTEXT
        .scope(factory, PriceWatchTool.execute(args))
        .await
}

#[tokio::test]
async fn tool_ignores_model_supplied_bot_id() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let home = tmp_home("tool-identity");
    let prev = std::env::var_os("DIAS_HOME");
    std::env::set_var("DIAS_HOME", &home);

    // Create as bot_a while the args try to attribute the watch to
    // bot_evil. The fetch baseline fails fast (loopback is SSRF-
    // blocked), which must not fail the create.
    let out = run_tool_as(
        "bot_a",
        serde_json::json!({
            "action": "create",
            "url": "http://127.0.0.1:9/product",
            "bot_id": "bot_evil",
            "note": "trap watch"
        }),
    )
    .await
    .expect("create as bot_a");
    let watch_id = out["watch"]["id"].as_str().unwrap().to_string();
    assert_eq!(out["watch"]["bot_id"], "bot_a");

    // Listing as bot_evil (again passing bot_a in args) sees nothing.
    let out_b = run_tool_as(
        "bot_evil",
        serde_json::json!({"action": "list", "bot_id": "bot_a"}),
    )
    .await
    .unwrap();
    assert_eq!(out_b["watches"].as_array().unwrap().len(), 0);

    // Removing bot_a's watch while running as bot_evil is refused
    // as not-found, and the watch survives.
    let err = run_tool_as(
        "bot_evil",
        serde_json::json!({"action": "remove", "watch_id": watch_id, "bot_id": "bot_a"}),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("no price watch"), "err={err}");
    assert_eq!(list_watches_at(&home, "bot_a").len(), 1);

    match prev {
        Some(v) => std::env::set_var("DIAS_HOME", v),
        None => std::env::remove_var("DIAS_HOME"),
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn tool_refuses_outside_a_bot_turn() {
    // No turn context at all: the tool must refuse rather than
    // guess an owner for the watch.
    let err = PriceWatchTool
        .execute(serde_json::json!({"action": "list"}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("only works inside a bot conversation"), "err={err}");
}

// ---------------------------------------------------------------------------
// Live fixture: local page → extract → record → alert
// ---------------------------------------------------------------------------

/// The fixture page is served on a loopback port and read with a
/// plain reqwest client on purpose: the production fetch path's
/// SSRF guard correctly refuses loopback, so the fixture drives
/// the extract + record half with the bytes a real fetch would
/// have returned — the same split the http tests use for
/// `read_body`.
#[tokio::test]
async fn live_fixture_price_drop_creates_alert() {
    let home = tmp_home("live-fixture");
    // Mutable price behind a shared cell so the "page" can drop.
    let price = Arc::new(std::sync::Mutex::new("$129.00".to_string()));
    let price2 = price.clone();
    let url = {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let price = price2.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    let current = price.lock().unwrap().clone();
                    let body = format!(
                        "<html><head><title>Fixture Widget</title></head><body><h1>Fixture Widget</h1><div class=\"price\">{current}</div></body></html>"
                    );
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        format!("http://127.0.0.1:{port}/product")
    };
    let fetch_fixture = |url: String| async move {
        let body = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(&url)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let markdown = crate::tools::scrape::html_to_markdown(&body, &url, true);
        extract_price(&body, &markdown).ok_or_else(|| "no price".to_string())
    };

    let watch = create_watch_at(&home, "bot_live", &url, Some(100.0), "Fixture Widget", T0).unwrap();
    // Baseline at $129 (above target): no alert.
    let r = fetch_fixture(url.clone()).await;
    assert!(apply_check_result_at(&home, &watch.id, r, T0 + 10).unwrap().is_none());
    // The page drops to $89: the checker records it and alerts.
    *price.lock().unwrap() = "$89.00".to_string();
    let r = fetch_fixture(url.clone()).await;
    let alert = apply_check_result_at(&home, &watch.id, r, T0 + 20)
        .unwrap()
        .expect("drop below target must produce an owner-visible alert");
    assert_eq!(alert.new_price, 89.0);
    assert_eq!(alert.old_price, Some(129.0));
    assert_eq!(alert.currency.as_deref(), Some("USD"));
    let alerts = list_alerts_at(&home, "bot_live");
    assert_eq!(alerts.len(), 1);
    assert!(!alerts[0].seen);
    assert!(mark_alert_seen_at(&home, "bot_live", &alert.id).unwrap());
    assert!(list_alerts_at(&home, "bot_live")[0].seen);
    let _ = std::fs::remove_dir_all(&home);
}
