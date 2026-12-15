use super::*;

#[test]
fn secret_structs_debug_redacts_tokens() {
    let extra = ExtraCreds {
        client_id: Some("cid".to_string()),
        client_secret: Some("shh-client-secret".to_string()),
    };
    let dbg = format!("{extra:?}");
    assert!(!dbg.contains("shh-client-secret"), "leak: {dbg}");
    assert!(dbg.contains("cid"));

    let tok = StoredToken {
        access_token: "shh-access".to_string(),
        refresh_token: Some("shh-refresh".to_string()),
        expires_at: 123,
        extra,
    };
    let dbg = format!("{tok:?}");
    assert!(!dbg.contains("shh-access"), "leak: {dbg}");
    assert!(!dbg.contains("shh-refresh"), "leak: {dbg}");
    assert!(dbg.contains("123"));

    let resp = TokenResponse {
        access_token: "shh-resp-access".to_string(),
        refresh_token: None,
        expires_in: Some(3600),
        error: None,
        error_description: None,
    };
    let dbg = format!("{resp:?}");
    assert!(!dbg.contains("shh-resp-access"), "leak: {dbg}");
    assert!(dbg.contains("3600"));
}

/// Unique temp DIAS_HOME per test, serialized on the process-global
/// [`crate::connectors::TEST_ENV_LOCK`].
async fn temp_dias_home(tag: &str) -> (tokio::sync::MutexGuard<'static, ()>, tempfile::TempDir) {
    let guard = crate::connectors::TEST_ENV_LOCK.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    env::set_var("DIAS_HOME", dir.path());
    env::set_var("DIAS_GOOGLE_CLIENT_ID", "test-client-id.apps.googleusercontent.com");
    env::set_var("DIAS_GOOGLE_CLIENT_SECRET", "test-client-secret");
    let _ = tag;
    (guard, dir)
}

fn fresh_connector() -> GDriveConnector {
    GDriveConnector {
        client: GDriveClient::disconnected(),
    }
}

#[tokio::test]
async fn connect_url_shape() {
    let (_guard, _tmp) = temp_dias_home("url").await;
    let c = GDriveConnector {
        client: GDriveClient::disconnected(),
    };
    let url = c.connect_url().expect("connect_url");
    assert!(url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"));
    assert!(url.contains("client_id=test-client-id.apps.googleusercontent.com"));
    assert!(url.contains("response_type=code"));
    assert!(url.contains("access_type=offline"));
    assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A18793%2Foauth%2Fcallback"));
    // Scopes are percent-encoded but the Drive scope host must be present.
    assert!(url.contains("www.googleapis.com%2Fauth%2Fdrive.readonly"));
    assert!(url.contains("www.googleapis.com%2Fauth%2Fdrive.file"));
}

#[tokio::test]
async fn connect_url_fails_honestly_without_creds() {
    let (_guard, _tmp) = temp_dias_home("nocreds").await;
    env::remove_var("DIAS_GOOGLE_CLIENT_ID");
    env::remove_var("DIAS_GOOGLE_CLIENT_SECRET");
    let c = GDriveConnector {
        client: GDriveClient::disconnected(),
    };
    let err = c.connect_url().unwrap_err();
    assert!(err.contains("DIAS_GOOGLE_CLIENT_ID"));

    // ...and the token file's `extra` works as a fallback source
    // (checked while the env vars are still removed).
    write_stored(&StoredToken {
        access_token: "acc".into(),
        refresh_token: None,
        expires_at: 0,
        extra: ExtraCreds {
            client_id: Some("file-client-id".into()),
            client_secret: Some("file-client-secret".into()),
        },
    })
    .expect("write token");
    let (id, secret) = resolve_client_creds().expect("extra fallback");
    assert_eq!(id, "file-client-id");
    assert_eq!(secret, "file-client-secret");
    remove_stored().expect("cleanup");

    // restore for other tests
    env::set_var("DIAS_GOOGLE_CLIENT_ID", "test-client-id.apps.googleusercontent.com");
    env::set_var("DIAS_GOOGLE_CLIENT_SECRET", "test-client-secret");
}

#[tokio::test]
async fn tools_fail_honestly_when_disconnected() {
    let (_guard, _tmp) = temp_dias_home("fresh").await;
    let c = fresh_connector();
    assert!(!c.is_connected());
    let mut reg = ToolRegistry::default();
    c.register_tools(&mut reg);
    for name in ["gdrive_list", "gdrive_download", "gdrive_upload"] {
        assert!(reg.get(name).is_some(), "tool {name} registered");
    }
    let err = reg
        .get("gdrive_list")
        .unwrap()
        .execute(json!({}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not connected"), "list: {err}");
    let err = reg
        .get("gdrive_download")
        .unwrap()
        .execute(json!({"file_id": "abc"}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not connected"), "download: {err}");
    // Upload reaches the token check after the path guard; use a real file
    // inside DIAS_HOME so the failure is the honest "not connected".
    let dias = dias_home().unwrap();
    std::fs::create_dir_all(&dias).unwrap();
    let src = dias.join("probe.txt");
    std::fs::write(&src, b"hi").unwrap();
    let err = reg
        .get("gdrive_upload")
        .unwrap()
        .execute(json!({"path": src.to_string_lossy()}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not connected"), "upload: {err}");
}

#[test]
fn schemas_are_valid() {
    let c = fresh_connector();
    let mut reg = ToolRegistry::default();
    c.register_tools(&mut reg);

    let list = reg.get("gdrive_list").unwrap().schema();
    assert_eq!(list["type"], "object");
    assert_eq!(list["properties"]["query"]["type"], "string");
    assert_eq!(list["properties"]["page_size"]["type"], "integer");
    assert!(list["required"].as_array().unwrap().is_empty());
    assert_eq!(list["additionalProperties"], false);

    let dl = reg.get("gdrive_download").unwrap().schema();
    assert_eq!(dl["properties"]["file_id"]["type"], "string");
    assert_eq!(dl["properties"]["dest_path"]["type"], "string");
    assert_eq!(dl["required"], json!(["file_id"]));

    let up = reg.get("gdrive_upload").unwrap().schema();
    assert_eq!(up["properties"]["path"]["type"], "string");
    assert_eq!(up["properties"]["name"]["type"], "string");
    assert_eq!(up["properties"]["folder_id"]["type"], "string");
    assert_eq!(up["required"], json!(["path"]));

    assert_eq!(reg.get("gdrive_list").unwrap().name(), "gdrive_list");
    assert!(!reg.get("gdrive_list").unwrap().description().is_empty());
}

#[test]
fn size_limits_enforced() {
    // Boundary: exactly the limit passes, one byte over fails.
    assert!(check_limit(MAX_DOWNLOAD_BYTES, MAX_DOWNLOAD_BYTES, "file").is_ok());
    let err = check_limit(MAX_DOWNLOAD_BYTES + 1, MAX_DOWNLOAD_BYTES, "file").unwrap_err();
    assert!(err.to_string().contains("too large"));
    assert!(check_limit(MAX_INLINE_BYTES, MAX_INLINE_BYTES, "inline file").is_ok());
    assert!(check_limit(MAX_INLINE_BYTES + 1, MAX_INLINE_BYTES, "inline file").is_err());
    assert!(check_limit(MAX_UPLOAD_BYTES, MAX_UPLOAD_BYTES, "upload file").is_ok());
    assert!(check_limit(MAX_UPLOAD_BYTES + 1, MAX_UPLOAD_BYTES, "upload file").is_err());
    // Zero-length files are fine.
    assert!(check_limit(0, MAX_UPLOAD_BYTES, "upload file").is_ok());
}

#[tokio::test]
async fn path_guard() {
    let (_guard, tmp) = temp_dias_home("guard").await;
    let dias = tmp.path().canonicalize().unwrap();

    // Inside DIAS_HOME (relative) → accepted.
    let p = guard_dest_path("downloads/report.pdf").expect("relative inside dias");
    assert!(p.starts_with(&dias));
    assert!(p.ends_with("downloads/report.pdf"));

    // Absolute inside DIAS_HOME → accepted.
    let abs = dias.join("a").join("b.txt");
    let p = guard_dest_path(abs.to_str().unwrap()).expect("absolute inside dias");
    assert!(p.starts_with(&dias));

    // Outside DIAS_HOME → refused.
    for evil in [
        "/etc/passwd",
        "/tmp/evil.txt",
        "../escape.txt", // relative ".." → rejected outright
        "sub/../../etc/x",
        ".",
        "..",
        "",
    ] {
        let err = guard_dest_path(evil).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("outside") || msg.contains("..") || msg.contains("empty") || msg.contains("file name"),
            "evil={evil} msg={msg}"
        );
    }

    // Absolute path that only *looks* prefixed ("/tmp/dias2") must not pass.
    let sibling = tmp.path().parent().unwrap().join(format!(
        "{}-sibling",
        tmp.path().file_name().unwrap().to_string_lossy()
    ));
    let err = guard_dest_path(sibling.join("x").to_str().unwrap()).unwrap_err();
    assert!(err.to_string().contains("outside"));
}

#[tokio::test]
async fn path_guard_allows_extra_dirs() {
    let (_guard, tmp) = temp_dias_home("extra").await;
    let extra = tempfile::tempdir().unwrap();
    env::set_var("DIAS_GDRIVE_ALLOWED_DIRS", extra.path());
    let p = guard_dest_path(extra.path().join("ok.bin").to_str().unwrap())
        .expect("extra allowed dir");
    assert!(p.starts_with(extra.path().canonicalize().unwrap()));
    env::remove_var("DIAS_GDRIVE_ALLOWED_DIRS");
    let _ = tmp;
}

#[test]
fn debug_redacts_secrets() {
    let client = GDriveClient::new(ClientState {
        access_token: Some("ya29.super-secret-token".into()),
        refresh_token: Some("1//refresh-secret-xyz".into()),
        expires_at: 9999999999,
        client_id: "id-secret".into(),
        client_secret: "shhh-client-secret".into(),
        connected: true,
    });
    let dbg = format!("{client:?}");
    for secret in [
        "ya29.super-secret-token",
        "1//refresh-secret-xyz",
        "id-secret",
        "shhh-client-secret",
    ] {
        assert!(!dbg.contains(secret), "leaked: {secret}");
    }
    assert!(dbg.contains("<redacted>"));
}

#[tokio::test]
async fn token_roundtrip_and_perms() {
    let (_guard, _tmp) = temp_dias_home("token").await;
    let tok = StoredToken {
        access_token: "acc".into(),
        refresh_token: Some("ref".into()),
        expires_at: 12345,
        extra: ExtraCreds {
            client_id: Some("cid".into()),
            client_secret: Some("csec".into()),
        },
    };
    write_stored(&tok).expect("write");
    let back = read_stored().expect("read").expect("present");
    assert_eq!(back.access_token, "acc");
    assert_eq!(back.refresh_token.as_deref(), Some("ref"));
    assert_eq!(back.extra.client_id.as_deref(), Some("cid"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(token_path().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "token file must be 0600");
    }

    remove_stored().expect("remove");
    assert!(read_stored().expect("read").is_none());
}

#[test]
fn multipart_body_shape() {
    let meta = json!({"name": "a.txt"});
    let body = build_multipart_body(&meta, b"hello", "BND");
    let s = String::from_utf8(body).unwrap();
    assert!(s.starts_with("--BND\r\n"));
    assert!(s.contains("Content-Type: application/json; charset=UTF-8"));
    assert!(s.contains(r#""name":"a.txt""#));
    assert!(s.contains("Content-Type: application/octet-stream"));
    assert!(s.contains("hello"));
    assert!(s.ends_with("--BND--\r\n"));
}

#[test]
fn connector_identity() {
    let c = fresh_connector();
    // Trait methods are exercised through the trait object path the
    // framework uses; call the inherent-facing parts directly.
    assert_eq!(c.id(), "gdrive");
    assert_eq!(c.name(), "Google Drive");
    assert_eq!(c.auth_kind(), "oauth2");
    assert!(!c.description().is_empty());
    assert!(!c.is_connected());
}

#[test]
fn pct_encode_basics() {
    assert_eq!(pct_encode("trashed=false"), "trashed%3Dfalse");
    assert_eq!(pct_encode("a b"), "a%20b");
    assert_eq!(pct_encode("abc-_.~"), "abc-_.~");
}