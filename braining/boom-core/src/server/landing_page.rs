//! Shared HTML helpers for the post-OAuth landing pages.
//!
//! The OAuth callback routes (`/api/connectors/{id}/oauth/callback` and
//! `/api/channels/messenger/oauth/callback`) answer with a small HTML page
//! that loads in the user's browser tab. Provider-supplied values (the
//! `error`/`error_description` query params, upstream error text, page
//! names) must never be interpolated raw — `?error=<script>…</script>`
//! would run attacker JavaScript (reflected XSS). Every interpolated value
//! goes through [`html_escape`] here.

/// Escape the five HTML-significant characters. Safe for interpolation into
/// element text and double-quoted attribute values.
pub fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Render the post-login landing page shown in the user's browser tab.
/// `title` and `message` are HTML-escaped; `ok` only switches the
/// color/icon. Minimal inline page: no external assets, works offline.
pub fn oauth_landing_html(ok: bool, title: &str, message: &str) -> String {
    let color = if ok { "#16a34a" } else { "#dc2626" };
    let icon = if ok { "✓" } else { "✕" };
    let title = html_escape(title);
    let message = html_escape(message);
    format!(
        "<!DOCTYPE html><html lang=\"vi\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{title}</title>\
         <style>body{{font-family:system-ui,sans-serif;background:#1a1a1a;color:#f4f4f5;\
         display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0}}\
         .card{{text-align:center;max-width:420px;padding:32px}}\
         .icon{{font-size:48px;color:{color}}}\
         h1{{font-size:20px;margin:16px 0 8px}}p{{color:#a1a1aa;font-size:14px;line-height:1.6}}</style>\
         </head><body><div class=\"card\"><div class=\"icon\">{icon}</div>\
         <h1>{title}</h1><p>{message}</p>\
         <p>Bạn có thể đóng tab này và quay lại Boom.</p>\
         </div></body></html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_covers_all_five_chars() {
        assert_eq!(html_escape("&<>\"'"), "&amp;&lt;&gt;&quot;&#x27;");
    }

    #[test]
    fn escape_leaves_plain_text_alone() {
        assert_eq!(html_escape("Đăng nhập thành công!"), "Đăng nhập thành công!");
        assert_eq!(html_escape(""), "");
    }

    #[test]
    fn escape_does_not_double_escape() {
        // A single pass: an already-escaped entity's `&` is escaped, which
        // is correct — the function is meant to run exactly once on raw
        // input. This pins the single-pass behavior.
        assert_eq!(html_escape("&amp;"), "&amp;amp;");
    }

    #[test]
    fn landing_page_escapes_script_injection() {
        let evil = "\"><script>alert(document.domain)</script>";
        let html = oauth_landing_html(false, evil, evil);
        assert!(!html.contains("<script>"), "raw script tag must not appear");
        assert!(
            html.contains("&lt;script&gt;alert(document.domain)&lt;/script&gt;"),
            "payload must be escaped"
        );
    }

    #[test]
    fn landing_page_escapes_title_and_message() {
        let html = oauth_landing_html(true, "A&B", "x < y");
        assert!(html.contains("<title>A&amp;B</title>"));
        assert!(html.contains("<p>x &lt; y</p>"));
    }
}
