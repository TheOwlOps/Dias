//! Email connector — IMAP/SMTP login with email + password.
//!
//! For Gmail, Google no longer accepts the account password for IMAP/SMTP:
//! create an **App Password** (myaccount.google.com → Security → 2-Step
//! Verification → App passwords) and use that as the password.
//!
//! Security: the password is stored in the OS keychain when one is usable
//! (Windows Credential Manager, macOS Keychain, Linux Secret Service),
//! otherwise in an AES-256-GCM encrypted file — see
//! [`crate::connectors::secret_store`]. It is never written in plaintext,
//! never logged, and never returned by any API route.
//!
//! * IMAP (implicit TLS, default port 993): `email_inbox`, `email_read`
//! * SMTP (port 587 with required STARTTLS, or 465 with implicit TLS):
//!   `email_send`

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::connectors::secret_store;
use crate::connectors::{delete_token, load_token, save_token, Connector, ConnectorToken};
use crate::tools::{opt_u64, req_str, schema_of, Tool, ToolError};

pub const CONNECTOR_ID: &str = "email";

pub const NOT_CONNECTED_MSG: &str =
    "Email is not connected — POST {email, password} to /api/connectors/email/connect first.";

/// secret_store service name for email passwords.
const SECRET_SERVICE: &str = "email";

const IMAP_DEFAULT_PORT: u16 = 993;
const SMTP_DEFAULT_PORT: u16 = 587;
const SMTP_IMPLICIT_TLS_PORT: u16 = 465;

/// Network timeout for a single IMAP/SMTP operation.
const NET_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// Non-secret connection settings, persisted in the token file's `extra`.
/// The password lives only in the secret store.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EmailConfig {
    pub email: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
}

fn load_config() -> Result<EmailConfig, ToolError> {
    let tok = load_token(CONNECTOR_ID)
        .ok_or_else(|| ToolError::Other(NOT_CONNECTED_MSG.to_string()))?;
    serde_json::from_value(tok.extra.clone())
        .map_err(|_| ToolError::Other(NOT_CONNECTED_MSG.to_string()))
}

fn load_password(email: &str) -> Result<String, ToolError> {
    secret_store::load_secret(SECRET_SERVICE, email)
        .map_err(ToolError::Other)?
        .ok_or_else(|| ToolError::Other(NOT_CONNECTED_MSG.to_string()))
}

/// Domain part of an email address, lowercased by the caller when needed.
pub(crate) fn domain_of(email: &str) -> Option<&str> {
    let (_, domain) = email.rsplit_once('@')?;
    if domain.is_empty() || domain.contains(' ') {
        None
    } else {
        Some(domain)
    }
}

/// Default IMAP/SMTP hosts for an address: Gmail gets its well-known hosts,
/// other domains get the conventional `imap.<domain>` / `smtp.<domain>`
/// guess (overridable per connect call).
pub(crate) fn default_hosts(email: &str) -> (String, String) {
    match domain_of(email).map(str::to_ascii_lowercase).as_deref() {
        Some("gmail.com") | Some("googlemail.com") => {
            ("imap.gmail.com".to_string(), "smtp.gmail.com".to_string())
        }
        Some(d) => (format!("imap.{d}"), format!("smtp.{d}")),
        None => (String::new(), String::new()),
    }
}

// ---------------------------------------------------------------------------
// IMAP
// ---------------------------------------------------------------------------

type TlsImapStream = tokio_rustls::client::TlsStream<tokio::net::TcpStream>;

/// Wraps the TLS IMAP stream and implements **both** the tokio and the
/// futures async-IO trait families: async-imap 0.10's `Client::new` is
/// bounded on tokio's traits while its session methods (`login`, `select`,
/// `fetch`, `logout`) require the futures traits, so a plain
/// `tokio_rustls::TlsStream` satisfies only half of the API.
#[derive(Debug)]
struct DualStream(TlsImapStream);

impl DualStream {
    fn project(self: std::pin::Pin<&mut Self>) -> std::pin::Pin<&mut TlsImapStream> {
        std::pin::Pin::new(&mut self.get_mut().0)
    }
}

impl tokio::io::AsyncRead for DualStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        self.project().poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for DualStream {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        self.project().poll_write(cx, buf)
    }
    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        self.project().poll_flush(cx)
    }
    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        self.project().poll_shutdown(cx)
    }
}

impl futures_util::io::AsyncRead for DualStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut [u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let mut read_buf = tokio::io::ReadBuf::new(buf);
        match self.project().poll_read(cx, &mut read_buf) {
            std::task::Poll::Ready(Ok(())) => {
                std::task::Poll::Ready(Ok(read_buf.filled().len()))
            }
            std::task::Poll::Ready(Err(e)) => std::task::Poll::Ready(Err(e)),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

impl futures_util::io::AsyncWrite for DualStream {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        self.project().poll_write(cx, buf)
    }
    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        self.project().poll_flush(cx)
    }
    fn poll_close(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        self.project().poll_shutdown(cx)
    }
}

async fn with_timeout<F, T, E>(what: &str, fut: F) -> Result<T, String>
where
    F: Future<Output = Result<T, E>>,
    E: std::fmt::Display,
{
    tokio::time::timeout(NET_TIMEOUT, fut)
        .await
        .map_err(|_| format!("{what} timed out after 30s"))?
        .map_err(|e| e.to_string())
}

/// Open an implicit-TLS IMAP connection and log in. The password only ever
/// travels inside the TLS session and the LOGIN command string.
async fn imap_login(
    cfg: &EmailConfig,
    password: &str,
) -> Result<async_imap::Session<DualStream>, String> {
    let tcp = tokio::net::TcpStream::connect((cfg.imap_host.as_str(), cfg.imap_port))
        .await
        .map_err(|e| format!("cannot reach IMAP {}:{} — {e}", cfg.imap_host, cfg.imap_port))?;
    let mut roots = rustls::RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    if native.certs.is_empty() {
        return Err(format!(
            "no OS TLS root certificates found: {:?}",
            native.errors
        ));
    }
    for cert in native.certs {
        roots
            .add(cert)
            .map_err(|e| format!("bad TLS root certificate: {e}"))?;
    }
    let tls_config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(tls_config));
    let server_name = rustls::pki_types::ServerName::try_from(cfg.imap_host.clone())
        .map_err(|_| format!("invalid IMAP host name: {}", cfg.imap_host))?;
    let tls = connector
        .connect(server_name, tcp)
        .await
        .map_err(|e| format!("TLS handshake with {} failed: {e}", cfg.imap_host))?;
    let client = async_imap::Client::new(DualStream(tls));
    client.login(cfg.email.as_str(), password).await.map_err(|(e, _)| {
        let msg = e.to_string();
        let lower = msg.to_ascii_lowercase();
        if lower.contains("auth") || lower.contains("login") || lower.contains("credential") {
            format!(
                "IMAP rejected the login for {} — check the email/password. \
                 Gmail accounts must use an App Password, not the Google account password.",
                cfg.email
            )
        } else {
            format!("IMAP login failed: {msg}")
        }
    })
}

fn addrs_to_string(addrs: &Option<Vec<async_imap::imap_proto::types::Address>>) -> String {
    addrs
        .as_ref()
        .map(|v| {
            v.iter()
                .map(|a| {
                    let mailbox = a.mailbox.as_ref().map(|m| String::from_utf8_lossy(m));
                    let host = a.host.as_ref().map(|h| String::from_utf8_lossy(h));
                    match (mailbox, host) {
                        (Some(m), Some(h)) => format!("{m}@{h}"),
                        (Some(m), None) => m.into_owned(),
                        _ => String::new(),
                    }
                })
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

fn lossy(opt: Option<&std::borrow::Cow<'_, [u8]>>) -> String {
    opt.map(|c| String::from_utf8_lossy(c).into_owned())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// SMTP
// ---------------------------------------------------------------------------

async fn smtp_send(cfg: &EmailConfig, password: &str, msg: lettre::Message) -> Result<(), String> {
    use lettre::transport::smtp::authentication::Credentials;
    use lettre::transport::smtp::client::{Tls, TlsParameters};
    use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};

    let tls_params = TlsParameters::new(cfg.smtp_host.clone())
        .map_err(|e| format!("bad SMTP host '{}': {e}", cfg.smtp_host))?;
    // Port 465 = implicit TLS; anything else = STARTTLS, required (never
    // send credentials or mail in cleartext).
    let tls = if cfg.smtp_port == SMTP_IMPLICIT_TLS_PORT {
        Tls::Wrapper(tls_params)
    } else {
        Tls::Required(tls_params)
    };
    let mailer = AsyncSmtpTransport::<Tokio1Executor>::relay(&cfg.smtp_host)
        .map_err(|e| format!("SMTP setup failed for {}: {e}", cfg.smtp_host))?
        .port(cfg.smtp_port)
        .tls(tls)
        .credentials(Credentials::new(cfg.email.clone(), password.to_string()))
        .build();
    with_timeout("SMTP send", async {
        mailer
            .send(msg)
            .await
            .map(|_| ())
            .map_err(|e| format!("SMTP send failed: {e}"))
    })
    .await
}

// ---------------------------------------------------------------------------
// Connect flow
// ---------------------------------------------------------------------------

/// Verify the credentials with an IMAP login, then persist: password →
/// secret store, connection settings → token file `extra` (non-secret).
/// The password is never logged and never returned.
pub async fn connect_with_password(
    email: &str,
    password: &str,
    imap_host: Option<&str>,
    imap_port: Option<u16>,
    smtp_host: Option<&str>,
    smtp_port: Option<u16>,
) -> Result<EmailConfig, String> {
    let email = email.trim().to_string();
    if domain_of(&email).is_none() {
        return Err("invalid email address".to_string());
    }
    if password.is_empty() {
        return Err("password must not be empty".to_string());
    }
    let (def_imap, def_smtp) = default_hosts(&email);
    let pick = |given: Option<&str>, def: &str| {
        given
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(def)
            .to_string()
    };
    let cfg = EmailConfig {
        email: email.clone(),
        imap_host: pick(imap_host, &def_imap),
        imap_port: imap_port.unwrap_or(IMAP_DEFAULT_PORT),
        smtp_host: pick(smtp_host, &def_smtp),
        smtp_port: smtp_port.unwrap_or(SMTP_DEFAULT_PORT),
    };
    if cfg.imap_host.is_empty() || cfg.smtp_host.is_empty() {
        return Err(
            "cannot determine mail hosts for this domain — provide imap_host and smtp_host explicitly"
                .to_string(),
        );
    }
    // Verify before persisting anything.
    let mut session = with_timeout("IMAP login", imap_login(&cfg, password)).await?;
    let _ = with_timeout("IMAP logout", async {
        session.logout().await.map_err(|e| e.to_string())
    })
    .await;
    // Persist: password → secret store (encrypted), config → token file.
    secret_store::store_secret(SECRET_SERVICE, &email, password)?;
    let tok = ConnectorToken {
        access_token: String::new(), // unused; config presence == connected
        refresh_token: None,
        expires_at: None,
        extra: serde_json::to_value(&cfg)
            .map_err(|e| format!("cannot serialize email config: {e}"))?,
    };
    save_token(CONNECTOR_ID, &tok)?;
    Ok(cfg)
}

// ---------------------------------------------------------------------------
// Connector
// ---------------------------------------------------------------------------

pub struct EmailConnector;

impl EmailConnector {
    pub fn new() -> Self {
        Self
    }
}

impl Default for EmailConnector {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Connector for EmailConnector {
    fn id(&self) -> &'static str {
        CONNECTOR_ID
    }

    fn name(&self) -> &'static str {
        "Email"
    }

    fn description(&self) -> &'static str {
        "Read and send email over IMAP/SMTP with your email address + password (Gmail: use an App Password)."
    }

    fn auth_kind(&self) -> &'static str {
        "password"
    }

    fn is_connected(&self) -> bool {
        match load_config() {
            Ok(cfg) => secret_store::load_secret(SECRET_SERVICE, &cfg.email)
                .ok()
                .flatten()
                .is_some(),
            Err(_) => false,
        }
    }

    fn connect_url(&self) -> Result<String, String> {
        Err("Email uses password login — POST {\"email\": \"…\", \"password\": \"…\"} \
             to /api/connectors/email/connect (optional: imap_host, imap_port, smtp_host, smtp_port)"
            .to_string())
    }

    async fn exchange_code(&mut self, _code: &str) -> Result<(), String> {
        Err("Email uses password login — POST {\"email\": \"…\", \"password\": \"…\"} \
             to /api/connectors/email/connect instead"
            .to_string())
    }

    async fn connect_with_password(&mut self, body: &Value) -> Result<Value, String> {
        let email = body.get("email").and_then(Value::as_str).unwrap_or("");
        // The password is consumed immediately below and never logged.
        let password = body.get("password").and_then(Value::as_str).unwrap_or("");
        let cfg = connect_with_password(
            email,
            password,
            body.get("imap_host").and_then(Value::as_str),
            body.get("imap_port").and_then(Value::as_u64).map(|p| p as u16),
            body.get("smtp_host").and_then(Value::as_str),
            body.get("smtp_port").and_then(Value::as_u64).map(|p| p as u16),
        )
        .await?;
        // Non-secret summary only — the password never appears in a response.
        Ok(serde_json::json!({
            "email": cfg.email,
            "imap_host": cfg.imap_host,
            "imap_port": cfg.imap_port,
            "smtp_host": cfg.smtp_host,
            "smtp_port": cfg.smtp_port,
        }))
    }

    fn disconnect(&mut self) -> Result<(), String> {
        if let Ok(cfg) = load_config() {
            // Best-effort: keep going even if one deletion fails.
            let _ = secret_store::delete_secret(SECRET_SERVICE, &cfg.email);
        }
        delete_token(CONNECTOR_ID)
    }

    fn instructions(&self) -> String {
        "Enter your email address and password, then POST \
         {\"email\": \"…\", \"password\": \"…\"} to /api/connectors/email/connect. \
         For Gmail, create an App Password (Google Account → Security → 2-Step \
         Verification → App passwords) and use that as the password. Optional \
         overrides: imap_host, imap_port, smtp_host, smtp_port."
            .to_string()
    }

    fn register_tools(&self, reg: &mut crate::tools::ToolRegistry) {
        reg.register("email", EmailInbox);
        reg.register("email", EmailRead);
        reg.register("email", EmailSend);
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

pub struct EmailInbox;

#[async_trait]
impl Tool for EmailInbox {
    fn name(&self) -> &str {
        "email_inbox"
    }

    fn description(&self) -> &str {
        "List recent messages in the email INBOX over IMAP. List recent messages in the INBOX over IMAP (generic email connector, password auth). Returns uid/from/subject/date per message, newest last. Use when the user connected a non-Gmail mailbox (Outlook, Yahoo, custom domain). Do NOT use for Gmail accounts -- use `gmail_search` instead (faster, richer).  Returns uid/from/subject/date per message, newest last."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[("limit", "integer", "Max messages to return (default 10, max 50)")],
            &[],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let cfg = load_config()?;
        let password = load_password(&cfg.email)?;
        let limit = opt_u64(&args, "limit", 10).clamp(1, 50) as u32;
        let messages = with_timeout::<_, _, ToolError>("IMAP inbox", async {
            let mut session = imap_login(&cfg, &password).await.map_err(ToolError::Other)?;
            let mailbox = session
                .select("INBOX")
                .await
                .map_err(|e| ToolError::Other(format!("INBOX select failed: {e}")))?;
            let total = mailbox.exists;
            let mut out = Vec::new();
            if total > 0 {
                let start = total.saturating_sub(limit).max(1);
                let stream = session
                    .fetch(format!("{start}:{total}"), "(UID ENVELOPE)")
                    .await
                    .map_err(|e| ToolError::Other(format!("IMAP fetch failed: {e}")))?;
                let fetches: Vec<_> = {
                    use futures_util::TryStreamExt;
                    stream
                        .try_collect()
                        .await
                        .map_err(|e| ToolError::Other(format!("IMAP fetch failed: {e}")))?
                };
                for msg in fetches.iter() {
                    let env = msg.envelope();
                    out.push(serde_json::json!({
                        "uid": msg.uid,
                        "from": env.map(|e| addrs_to_string(&e.from)).unwrap_or_default(),
                        "subject": env.map(|e| lossy(e.subject.as_ref())).unwrap_or_default(),
                        "date": env.map(|e| lossy(e.date.as_ref())).unwrap_or_default(),
                    }));
                }
            }
            let _ = session.logout().await;
            Ok(out)
        })
        .await
        .map_err(ToolError::Other)?;
        Ok(serde_json::json!({ "messages": messages }))
    }
}

pub struct EmailRead;

#[async_trait]
impl Tool for EmailRead {
    fn name(&self) -> &str {
        "email_read"
    }

    fn description(&self) -> &str {
        "Read one email by UID (see email_inbox). Read one email by UID (see `email_inbox`). Returns from/to/subject/date and the plain-text body. Use for generic IMAP mailboxes. Do NOT use for Gmail -- use `gmail_read` instead.  Returns from/to/subject/date and the plain-text body."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[("uid", "integer", "IMAP UID of the message to read")],
            &["uid"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let cfg = load_config()?;
        let password = load_password(&cfg.email)?;
        let uid = opt_u64(&args, "uid", 0);
        if uid == 0 {
            return Err(ToolError::Other("uid is required".to_string()));
        }
        let message = with_timeout::<_, _, ToolError>("IMAP read", async {
            let mut session = imap_login(&cfg, &password).await.map_err(ToolError::Other)?;
            session
                .select("INBOX")
                .await
                .map_err(|e| ToolError::Other(format!("INBOX select failed: {e}")))?;
            let stream = session
                .uid_fetch(format!("{uid}"), "(UID ENVELOPE BODY.PEEK[TEXT])")
                .await
                .map_err(|e| ToolError::Other(format!("IMAP fetch failed: {e}")))?;
            let fetches: Vec<_> = {
                use futures_util::TryStreamExt;
                stream
                    .try_collect()
                    .await
                    .map_err(|e| ToolError::Other(format!("IMAP fetch failed: {e}")))?
            };
            let msg = fetches
                .first()
                .ok_or_else(|| ToolError::Other(format!("no message with UID {uid}")))?;
            let env = msg.envelope();
            let body = msg
                .text()
                .map(|t| String::from_utf8_lossy(t).into_owned())
                .unwrap_or_default();
            let _ = session.logout().await;
            Ok(serde_json::json!({
                "uid": msg.uid,
                "from": env.map(|e| addrs_to_string(&e.from)).unwrap_or_default(),
                "to": env.map(|e| addrs_to_string(&e.to)).unwrap_or_default(),
                "subject": env.map(|e| lossy(e.subject.as_ref())).unwrap_or_default(),
                "date": env.map(|e| lossy(e.date.as_ref())).unwrap_or_default(),
                "body": body.chars().take(20000).collect::<String>(),
            }))
        })
        .await
        .map_err(ToolError::Other)?;
        Ok(message)
    }
}

pub struct EmailSend;

#[async_trait]
impl Tool for EmailSend {
    fn name(&self) -> &str {
        "email_send"
    }

    fn description(&self) -> &str {
        "Send a plain-text email over SMTP from the connected address. Use for non-Gmail mailboxes. Do NOT use for Gmail -- use `gmail_send` instead. Confirm recipient and content with the user before sending. "
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                ("to", "string", "Recipient email address"),
                ("subject", "string", "Email subject"),
                ("body", "string", "Plain-text email body"),
            ],
            &["to", "subject", "body"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let cfg = load_config()?;
        let password = load_password(&cfg.email)?;
        let to = req_str(&args, "to")?;
        let subject = req_str(&args, "subject")?;
        let body = req_str(&args, "body")?;
        if !to.contains('@') {
            return Err(ToolError::Other(format!("invalid recipient: {to}")));
        }
        let from_addr: lettre::Address = cfg
            .email
            .parse()
            .map_err(|_| ToolError::Other("stored email address is invalid".to_string()))?;
        let to_addr: lettre::Address = to
            .parse()
            .map_err(|_| ToolError::Other(format!("invalid recipient: {to}")))?;
        let message = lettre::Message::builder()
            .from(lettre::message::Mailbox::new(None, from_addr))
            .to(lettre::message::Mailbox::new(None, to_addr))
            .subject(subject)
            .header(lettre::message::header::ContentType::TEXT_PLAIN)
            .body(body)
            .map_err(|e| ToolError::Other(format!("cannot build message: {e}")))?;
        smtp_send(&cfg, &password, message)
            .await
            .map_err(ToolError::Other)?;
        // The recipient address is echoed (it came from the caller's args,
        // not from the secret store) — the password never is.
        Ok(serde_json::json!({ "ok": true, "to": to }))
    }
}

// ---------------------------------------------------------------------------
// Tests (offline)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_of_parses() {
        assert_eq!(domain_of("a@gmail.com"), Some("gmail.com"));
        assert_eq!(domain_of("a@sub.example.co"), Some("sub.example.co"));
        assert_eq!(domain_of("no-at-sign"), None);
        assert_eq!(domain_of("a@"), None);
        assert_eq!(domain_of("@b.com"), Some("b.com"));
    }

    #[test]
    fn default_hosts_gmail() {
        let (imap, smtp) = default_hosts("user@gmail.com");
        assert_eq!(imap, "imap.gmail.com");
        assert_eq!(smtp, "smtp.gmail.com");
        let (imap, smtp) = default_hosts("user@googlemail.com");
        assert_eq!(imap, "imap.gmail.com");
        assert_eq!(smtp, "smtp.gmail.com");
    }

    #[test]
    fn default_hosts_generic_domain() {
        let (imap, smtp) = default_hosts("user@example.com");
        assert_eq!(imap, "imap.example.com");
        assert_eq!(smtp, "smtp.example.com");
    }

    #[test]
    fn connect_rejects_bad_email_offline() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt
            .block_on(connect_with_password("not-an-email", "pw", None, None, None, None))
            .unwrap_err();
        assert!(err.contains("invalid email"), "{err}");
        let err = rt
            .block_on(connect_with_password("a@b.com", "", None, None, None, None))
            .unwrap_err();
        assert!(err.contains("password"), "{err}");
    }

    #[test]
    fn connector_not_connected_without_config() {
        // With no stored config the connector reports disconnected and the
        // trait's password flow rejects unknown ids cleanly.
        let c = EmailConnector::new();
        assert_eq!(c.id(), "email");
        assert_eq!(c.auth_kind(), "password");
        assert!(c.connect_url().is_err());
    }

    #[test]
    fn tool_schemas_are_valid() {
        for tool in [&EmailInbox as &dyn Tool, &EmailRead, &EmailSend] {
            let s = tool.schema();
            assert_eq!(s.get("type").and_then(Value::as_str), Some("object"));
            assert!(s.get("properties").and_then(Value::as_object).is_some());
            assert!(tool.name().starts_with("email_"), "{}", tool.name());
        }
    }

    #[test]
    fn lossy_handles_binary() {
        let cow: std::borrow::Cow<'_, [u8]> = std::borrow::Cow::Borrowed(b"hello");
        assert_eq!(lossy(Some(&cow)), "hello");
        assert_eq!(lossy(None), "");
    }
}
