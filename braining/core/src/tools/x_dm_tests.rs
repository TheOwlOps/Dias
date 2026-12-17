//! Tests for the X DM tools (`tools/x_dm.rs`): the pure seams —
//! inbox parsing, page-state classification, thread parsing, and
//! conversation-id validation — against hand-written snapshots in
//! the sidecar's real shape. No sidecar, no network.

use serde_json::json;

use super::*;

fn snap(url: &str, text: &str, elements: Vec<serde_json::Value>) -> serde_json::Value {
    json!({ "title": "X", "url": url, "text": text, "elements": elements })
}

fn el(r: &str, label: &str, href: Option<&str>) -> serde_json::Value {
    let mut e = json!({ "ref": r, "tag": "a", "role": "link", "label": label });
    if let Some(h) = href {
        e["href"] = json!(h);
    }
    e
}

// ---------------------------------------------------------------------------
// Conversation list parsing
// ---------------------------------------------------------------------------

#[test]
fn parse_list_dedupes_and_reads_ids_and_labels() {
    let s = snap(
        "https://x.com/messages",
        "Messages",
        vec![
            el("e1", "Alice Example\n2:34 PM\nHello there", Some("/messages/111-222")),
            el("e2", "Team Group\nNov 22\nStandup moved", Some("/messages/987654321")),
            // Same conversation rendered twice: the first ref wins.
            el("e3", "Alice Example", Some("/messages/111-222")),
            // Not a conversation anchor at all.
            el("e4", "Home", Some("/home")),
            el("e5", "Search", None),
        ],
    );
    let conversations = parse_conversations(&s);
    assert_eq!(conversations.len(), 2);
    assert_eq!(conversations[0].conversation_id, "111-222");
    assert_eq!(conversations[0].label, "Alice Example");
    assert_eq!(conversations[0].reference, "e1");
    assert_eq!(conversations[1].conversation_id, "987654321");
    assert_eq!(conversations[1].label, "Team Group");
    assert_eq!(conversations[1].reference, "e2");
}

#[test]
fn parse_list_normalizes_absolute_and_query_hrefs() {
    let s = snap(
        "https://x.com/messages",
        "Messages",
        vec![
            el("e1", "Bob", Some("https://x.com/messages/111-222")),
            el("e2", "Carol", Some("https://x.com/messages/555-666?ref=abc#top")),
            el("e3", "Dave", Some("/messages/777?foo=bar")),
        ],
    );
    let parsed = parse_conversations(&s);
    let ids: Vec<&str> = parsed
        .iter()
        .map(|c| c.conversation_id.as_str())
        .collect();
    assert_eq!(ids, vec!["111-222", "555-666", "777"]);
    assert_eq!(
        conversation_id_from_href("https://x.com/messages/42-43?x=1"),
        Some("42-43".to_string())
    );
    assert_eq!(conversation_id_from_href("/notifications"), None);
    assert_eq!(conversation_id_from_href("/messages/"), None);
}

// ---------------------------------------------------------------------------
// Page-state classification
// ---------------------------------------------------------------------------

#[test]
fn classify_login_wall() {
    let s = snap(
        "https://x.com/i/flow/login",
        "Log in to X",
        vec![json!({ "ref": "e1", "tag": "input", "type": "password", "label": "Password" })],
    );
    assert_eq!(classify_snapshot(&s), XPageState::LoginRequired);
    // A password field alone (URL not yet redirected) is also a wall.
    let s2 = snap(
        "https://x.com/",
        "Welcome",
        vec![json!({ "ref": "e1", "tag": "input", "type": "PASSWORD", "label": "Password" })],
    );
    assert_eq!(classify_snapshot(&s2), XPageState::LoginRequired);
}

#[test]
fn classify_challenge() {
    let s = snap(
        "https://x.com/messages",
        "Verify your identity to continue using X",
        vec![],
    );
    assert_eq!(classify_snapshot(&s), XPageState::Challenge);
    let s2 = snap("https://x.com/account/access", "Account access", vec![]);
    assert_eq!(classify_snapshot(&s2), XPageState::Challenge);
}

#[test]
fn classify_empty_shell_on_messages_url_is_unknown() {
    // Real payload from evidence/capture-open-attempt1.json: the
    // sidecar returned url https://x.com/messages with empty
    // title/text and zero elements on a signed-out profile. The
    // /messages URL alone is not evidence of a signed-in inbox.
    let s = json!({
        "title": "",
        "url": "https://x.com/messages",
        "text": "",
        "elements": [],
    });
    assert_eq!(classify_snapshot(&s), XPageState::Unknown);
    assert!(!has_logged_in_evidence(&s));
}

#[test]
fn classify_ready_via_inbox_chrome_without_conversations() {
    // A signed-in inbox with zero conversations has no conversation
    // anchors, but its chrome (DM search / New message) is positive
    // evidence — Ready is honest there, unlike the empty shell.
    let s = snap(
        "https://x.com/messages",
        "Messages",
        vec![
            el("e1", "Search Direct Messages", None),
            el("e2", "New message", None),
        ],
    );
    assert!(has_logged_in_evidence(&s));
    assert_eq!(classify_snapshot(&s), XPageState::Ready);
}

#[test]
fn classify_normal_messages_page_is_ready() {
    let s = snap(
        "https://x.com/messages",
        "Messages\nAlice Example\nHello there",
        vec![el("e1", "Alice Example", Some("/messages/111-222"))],
    );
    assert_eq!(classify_snapshot(&s), XPageState::Ready);
    // An empty, unrecognized page is honestly Unknown.
    let empty = snap("about:blank", "", vec![]);
    assert_eq!(classify_snapshot(&empty), XPageState::Unknown);
}

// ---------------------------------------------------------------------------
// Thread parsing
// ---------------------------------------------------------------------------

#[test]
fn parse_thread_groups_messages_by_time_separators() {
    let text = "\
Messages
Search
Hello there
2:34 PM
Hi, how are you?
Doing well, thanks
3:01 PM
One more thing
Message
Send";
    let s = snap("https://x.com/messages/111-222", text, vec![]);
    let messages = parse_thread(&s);
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].text, "Hello there");
    assert_eq!(messages[0].time.as_deref(), Some("2:34 PM"));
    assert_eq!(messages[1].text, "Hi, how are you?\nDoing well, thanks");
    assert_eq!(messages[1].time.as_deref(), Some("3:01 PM"));
    assert_eq!(messages[2].text, "One more thing");
    assert_eq!(messages[2].time, None);
    // Chrome-only text parses to no messages, never invented ones.
    let chrome = snap("https://x.com/messages/1", "Messages\nHome\nSearch", vec![]);
    assert!(parse_thread(&chrome).is_empty());
}

// ---------------------------------------------------------------------------
// Conversation-id validation
// ---------------------------------------------------------------------------

#[test]
fn validate_conversation_id_accepts_x_shapes_only() {
    assert_eq!(validate_conversation_id("123-456").unwrap(), "123-456");
    assert_eq!(validate_conversation_id("789").unwrap(), "789");
    for bad in ["abc", "1-2-3", "../etc", "", "12-", "-12", "12a", "1 2"] {
        assert!(
            validate_conversation_id(bad).is_err(),
            "'{bad}' must be refused"
        );
    }
}
