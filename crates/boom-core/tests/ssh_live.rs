//! Live SSH acceptance tests against the local OpenSSH fixture
//! (two scratch sshd instances — see
//! `~/workspace/boom-ts-bridges/ssh-feature/fixture/`).
//!
//! Gated: without `BOOM_SSH_FIXTURE_DIR` set, the test prints a skip
//! notice and passes, so the normal suite stays green on machines
//! without the fixture. Run with:
//!
//!   BOOM_SSH_FIXTURE_DIR=~/workspace/boom-ts-bridges/ssh-feature/fixture \
//!     cargo test -p boom-core --test ssh_live -- --nocapture --test-threads=1
//!
//! Everything runs inside ONE test function, sequentially: the
//! fixture is shared mutable state (sshd instances get restarted,
//! host keys regenerated) and `BOOM_HOME` is process-global.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use boom_core::ssh::hosts::{
    create_host, get_host, trust_host_key, HostDraft, SecretFacts, SshAuthKind, SshShell,
};
use boom_core::ssh::{authorize_host, diagnose, service, SshErrorKind};
use boom_core::storage::Storage;

fn fixture_dir() -> Option<PathBuf> {
    std::env::var_os("BOOM_SSH_FIXTURE_DIR").map(PathBuf::from)
}

fn sh(script: &str) {
    let out = Command::new("bash")
        .arg("-c")
        .arg(script)
        .output()
        .expect("run fixture script");
    assert!(
        out.status.success(),
        "script failed: {script}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn creds(fix: &Path) -> (String, String) {
    let text = std::fs::read_to_string(fix.join("fixture-creds.txt")).expect("fixture creds");
    let get = |k: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")))
            .unwrap_or("")
            .trim()
            .to_string()
    };
    (get("user"), get("password"))
}

fn draft(label: &str, port: u16, auth: SshAuthKind, user: &str) -> HostDraft {
    HostDraft {
        label: Some(label.to_string()),
        hostname: Some("127.0.0.1".to_string()),
        port: Some(port),
        username: Some(user.to_string()),
        auth: Some(auth),
        shell: Some(SshShell::Auto),
        enabled: Some(true),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ssh_live_acceptance() {
    let Some(fix) = fixture_dir() else {
        eprintln!("BOOM_SSH_FIXTURE_DIR not set — skipping live SSH acceptance");
        return;
    };
    // Fresh BOOM_HOME for the whole run.
    let home = tempfile::tempdir().expect("temp home");
    std::env::set_var("BOOM_HOME", home.path());
    sh(&format!("bash {}/setup-fixture.sh", fix.display()));
    sh(&format!("bash {}/start-fixture.sh", fix.display()));
    let (user, password) = creds(&fix);
    let client_key = std::fs::read_to_string(fix.join("client_key")).expect("client key");

    let storage = Storage::open_default().expect("open storage");
    let svc = service();

    // -- Host A: key auth on 22021 --------------------------------
    let mut facts_a = SecretFacts::default();
    let (_k, fp) = boom_core::ssh::hosts::parse_private_key(&client_key, None).expect("parse key");
    facts_a.has_secret = true;
    facts_a.key_fingerprint = Some(fp);
    let host_a = create_host(&storage, &draft("fixa", 22021, SshAuthKind::Key, &user), facts_a)
        .expect("create host A");
    boom_core::ssh::store_host_secret(&host_a.id, &client_key).expect("store key");

    // -- Host B: password auth on 22022 ---------------------------
    let mut facts_b = SecretFacts::default();
    facts_b.has_secret = true;
    let host_b = create_host(
        &storage,
        &draft("fixb", 22022, SshAuthKind::Password, &user),
        facts_b,
    )
    .expect("create host B");
    boom_core::ssh::store_host_secret(&host_b.id, &password).expect("store password");

    // 1. Key-auth exec round-trip + TOFU recording.
    let out = svc
        .exec(&storage, &host_a, "echo hello-$((6*7))", Duration::from_secs(30))
        .await
        .expect("key-auth exec");
    assert_eq!(out.exit_code, Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("hello-42"));
    let a_after = get_host(&storage, &host_a.id).unwrap();
    let tofu_fp = a_after
        .host_key_fingerprint
        .clone()
        .expect("TOFU fingerprint recorded after first exec");
    assert!(tofu_fp.starts_with("SHA256:"), "fingerprint shape: {tofu_fp}");

    // 2. Password-auth exec round-trip.
    let out = svc
        .exec(&storage, &host_b, "echo via-password", Duration::from_secs(30))
        .await
        .expect("password-auth exec");
    assert!(String::from_utf8_lossy(&out.stdout).contains("via-password"));

    // 3. Jump host: B reached through A.
    let mut d = draft("fixb-jump", 22022, SshAuthKind::Password, &user);
    d.jump_host_id = Some(Some(host_a.id.clone()));
    let mut facts_j = SecretFacts::default();
    facts_j.has_secret = true;
    let host_j = create_host(&storage, &d, facts_j).expect("create jump host");
    boom_core::ssh::store_host_secret(&host_j.id, &password).expect("store jump password");
    let out = svc
        .exec(&storage, &host_j, "echo via-jump", Duration::from_secs(30))
        .await
        .expect("jump exec");
    assert!(String::from_utf8_lossy(&out.stdout).contains("via-jump"));

    // 4. SFTP upload + download round-trip with content equality.
    let payload: Vec<u8> = (0..8192u32).map(|i| (i % 251) as u8).collect();
    let remote = "/tmp/boom-ssh-roundtrip.bin";
    svc.upload_bytes(&storage, &host_a, remote, &payload)
        .await
        .expect("sftp upload");
    let back = svc
        .download_bytes(&storage, &host_a, remote)
        .await
        .expect("sftp download");
    assert_eq!(back, payload, "SFTP round-trip content equality");

    // 5. Pooled connection survives a server-side restart: kill A,
    // restart A, the next exec reconnects transparently.
    sh(&format!(
        "kill $(cat {}/a/sshd.pid); sleep 0.5",
        fix.display()
    ));
    sh(&format!(
        "/usr/sbin/sshd -f {}/a/sshd_config -E {}/a/sshd.log",
        fix.display(),
        fix.display()
    ));
    let out = svc
        .exec(&storage, &host_a, "echo after-restart", Duration::from_secs(30))
        .await
        .expect("exec after server restart (transparent reconnect)");
    assert!(String::from_utf8_lossy(&out.stdout).contains("after-restart"));

    // 6. Host-key change after TOFU → refusal with the mismatch
    // error; then the owner trust flow makes it work again.
    sh(&format!(
        "kill $(cat {0}/b/sshd.pid) 2>/dev/null; sleep 0.5; \
         mv {0}/b/ssh_host_ed25519_key {0}/b/ssh_host_ed25519_key.orig; \
         rm -f {0}/b/ssh_host_ed25519_key.pub; \
         ssh-keygen -t ed25519 -N '' -f {0}/b/ssh_host_ed25519_key >/dev/null; \
         /usr/sbin/sshd -f {0}/b/sshd_config -E {0}/b/sshd.log",
        fix.display()
    ));
    svc.invalidate(&host_b.id).await;
    let err = svc
        .exec(&storage, &host_b, "echo should-fail", Duration::from_secs(30))
        .await
        .expect_err("changed host key must be refused");
    assert_eq!(err.kind, SshErrorKind::HostKeyMismatch, "got: {err:?}");
    let presented = err.presented_fingerprint.clone().expect("presented fp");
    let host_b_now = trust_host_key(&storage, &host_b.id, &presented, None).expect("trust new key");
    let out = svc
        .exec(&storage, &host_b_now, "echo after-trust", Duration::from_secs(30))
        .await
        .expect("exec after trusting the new key");
    assert!(String::from_utf8_lossy(&out.stdout).contains("after-trust"));
    // Restore the original B host key for later runs.
    sh(&format!(
        "kill $(cat {0}/b/sshd.pid) 2>/dev/null; sleep 0.5; \
         mv {0}/b/ssh_host_ed25519_key.orig {0}/b/ssh_host_ed25519_key; \
         ssh-keygen -y -f {0}/b/ssh_host_ed25519_key > {0}/b/ssh_host_ed25519_key.pub; \
         /usr/sbin/sshd -f {0}/b/sshd_config -E {0}/b/sshd.log",
        fix.display()
    ));

    // 7. Staged diagnostics on a healthy host: all stages pass,
    // facts persisted (shell detected).
    let report = diagnose(&storage, &host_a).await;
    assert!(report.ok, "diag report: {report:?}");
    assert!(report.stages.iter().all(|s| s.ok), "stages: {:?}", report.stages);
    assert_eq!(report.detected_shell.as_deref(), Some("sh"));

    // 8. Staged diagnostics on a broken host names the TCP stage.
    let mut d = draft("broken", 22999, SshAuthKind::Password, &user);
    d.hostname = Some("127.0.0.1".to_string());
    let mut facts_x = SecretFacts::default();
    facts_x.has_secret = true;
    let broken = create_host(&storage, &d, facts_x).expect("create broken host");
    boom_core::ssh::store_host_secret(&broken.id, &password).unwrap();
    let report = diagnose(&storage, &broken).await;
    assert!(!report.ok);
    let tcp_stage = report
        .stages
        .iter()
        .find(|s| s.stage == "tcp")
        .expect("a tcp stage is reported");
    assert!(!tcp_stage.ok, "tcp stage must fail: {tcp_stage:?}");
    assert_eq!(tcp_stage.kind.as_deref(), Some("connection_refused"));

    // 9. ssh-config import produces a working host entry.
    let cfg_dir = tempfile::tempdir().expect("cfg dir");
    let cfg = cfg_dir.path().join("config");
    std::fs::write(
        &cfg,
        format!(
            "Host imported-a\n  HostName 127.0.0.1\n  Port 22021\n  User {user}\n  IdentityFile {}\n\nHost imported-b\n  HostName 127.0.0.1\n  Port 22022\n  User {user}\n  ProxyJump imported-a\n",
            fix.join("client_key").display()
        ),
    )
    .unwrap();
    let import = boom_core::ssh::config_import::import_config(&storage, &cfg).expect("import");
    assert_eq!(import.created.len(), 2, "warnings: {:?}", import.warnings);
    let imported_b = import
        .created
        .iter()
        .find(|h| h.label == "imported-b")
        .expect("imported-b created");
    assert!(imported_b.jump_host_id.is_some(), "ProxyJump wired");
    let imported_a = import
        .created
        .iter()
        .find(|h| h.label == "imported-a")
        .expect("imported-a created");
    let out = svc
        .exec(&storage, imported_a, "echo via-import", Duration::from_secs(30))
        .await
        .expect("exec on imported host");
    assert!(String::from_utf8_lossy(&out.stdout).contains("via-import"));

    // 10. Bot gating: a bot without the host enabled is refused; a
    // bot with it enabled passes authorization.
    use boom_core::server::state::{NewBot, Storage as ApiStorage};
    use boom_core::storage::server_storage::SqliteStorage;
    let api = SqliteStorage::open_default().expect("api storage");
    let bot = api
        .create_bot(NewBot {
            name: "SshGateBot".to_string(),
            description: String::new(),
            system_prompt: "test".to_string(),
            avatar_emoji: "🤖".to_string(),
            avatar_variant: None,
            avatar_color: None,
            allowed_tools: None,
            denied_tools: None,
            channel_bindings: None,
            skill_names: Vec::new(),
            provider_id: None,
            model: None,
            template_key: None,
        })
        .expect("create bot");
    let err = authorize_host(&storage, "fixa", Some(&bot.id)).expect_err("bot not enabled");
    assert_eq!(err.kind, SshErrorKind::HostNotEnabledForBot, "got {err:?}");
    // Enable fixa for the bot via the update patch path.
    let patch: serde_json::Map<String, serde_json::Value> =
        serde_json::from_value(serde_json::json!({ "ssh_host_ids": [host_a.id] }))
            .expect("patch map");
    api.update_bot(&bot.id, &patch).expect("patch bot ssh_host_ids");
    let ok = authorize_host(&storage, "fixa", Some(&bot.id)).expect("bot enabled now");
    assert_eq!(ok.id, host_a.id);
    // The no-bot owner context may use any book-enabled host.
    authorize_host(&storage, "fixa", None).expect("owner context");
}
