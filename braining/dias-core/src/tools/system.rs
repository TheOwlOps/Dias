//! System tools: environment variables, current time, UUID generation.

use async_trait::async_trait;
use serde_json::Value;

use super::{opt_str, req_str, schema_of, Tool, ToolError};

// ---------------------------------------------------------------------------
// env_get
// ---------------------------------------------------------------------------

pub struct EnvGet;
#[async_trait]
impl Tool for EnvGet {
    fn name(&self) -> &str {
        "env_get"
    }
    fn description(&self) -> &str {
        "Check whether one environment variable is set, by name. Returns ONLY whether it is \
         present (`present: true/false`) — the value is intentionally NEVER returned, because \
         environment values routinely carry secrets (API keys, tokens, proxy credentials) that \
         must not enter the conversation. Use it to answer \"is X configured?\" — never to read \
         a value; there is no way to read a value. Returns `present: false` when unset (never \
         throws). `name` is required."
    }
    fn schema(&self) -> Value {
        schema_of(&[("name", "string", "Variable name")], &["name"])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let name = req_str(&args, "name")?;
        // Presence ONLY (secret-egress Phase 0, audit I2): the value is
        // never read into the result — not even its length, which would
        // be a side channel. `var_os` distinguishes "set" from "unset"
        // without inspecting the value.
        let present = std::env::var_os(&name).is_some();
        Ok(serde_json::json!({"present": present, "name": name}))
    }
}

// ---------------------------------------------------------------------------
// env_list
// ---------------------------------------------------------------------------

pub struct EnvList;
#[async_trait]
impl Tool for EnvList {
    fn name(&self) -> &str {
        "env_list"
    }
    fn description(&self) -> &str {
        "List environment variable NAMES only, optionally filtered by a name prefix. Values are \
         intentionally NEVER returned by this tool (or by `env_get`) — environment values \
         routinely carry secrets that must not enter the conversation. A legacy `include_values` \
         argument is accepted for compatibility but always ignored. Use this to discover what \
         configuration exists, and `env_get` to check whether a specific variable is set. \
         `prefix` is optional."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[("prefix", "string", "Only list variables starting with this prefix")],
            &[],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let prefix = opt_str(&args, "prefix", "");
        // `include_values` is deliberately NOT honoured (secret-egress
        // Phase 0, audit I2): values never leave the process through
        // this tool, whatever the caller asks for. The argument is
        // accepted-and-ignored so older callers don't error.
        let _ = args.get("include_values");
        let mut names: Vec<String> = std::env::vars()
            .map(|(k, _)| k)
            .filter(|k| k.starts_with(prefix))
            .collect();
        names.sort();
        names.dedup();
        Ok(serde_json::json!({
            "names": names,
            "count": names.len(),
        }))
    }
}

// ---------------------------------------------------------------------------
// date_now
// ---------------------------------------------------------------------------

pub struct DateNow;
#[async_trait]
impl Tool for DateNow {
    fn name(&self) -> &str {
        "date_now"
    }
    fn description(&self) -> &str {
        "Get the current local date and time (weekday, date, time and UTC offset, plus \
         Unix/UTC forms). This is the ONLY tool for checking the clock — never use the \
         shell to learn the date or time. Usually unnecessary: your turn context already \
         states the current local date and time. Use it for timestamps in filenames, to \
         reason about recency, or when a long turn may have outlived the context line. \
         Read-only, no approval needed. Takes no parameters."
    }
    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }
    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        let now = chrono::Utc::now();
        let local = chrono::Local::now();
        Ok(serde_json::json!({
            "unix": now.timestamp(),
            "unix_ms": now.timestamp_millis(),
            "utc_iso8601": now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "local": local.to_rfc2822(),
            // Answer-shaped fields: the weekday used to be buried in
            // the RFC2822 `local` string ("Sat, 7 Nov 2026 …"), which
            // is exactly the fact clock questions ask for — surface it
            // (and the date/time/offset) as named fields.
            "weekday": local.format("%A").to_string(),
            "local_date": local.format("%Y-%m-%d").to_string(),
            "local_time": local.format("%H:%M:%S").to_string(),
            "utc_offset": local.format("%:z").to_string(),
        }))
    }
}

// ---------------------------------------------------------------------------
// uuid_new
// ---------------------------------------------------------------------------

pub struct UuidNew;
#[async_trait]
impl Tool for UuidNew {
    fn name(&self) -> &str {
        "uuid_new"
    }
    fn description(&self) -> &str {
        "Generate a random UUID v4 string. Use for unique IDs (filenames, request IDs, dedup keys). \
         Do NOT use for security tokens (use a proper CSPRNG flow instead). Takes no parameters."
    }
    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }
    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        Ok(serde_json::json!({
            "uuid": uuid::Uuid::new_v4().to_string(),
        }))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    async fn run<T: Tool>(tool: T, args: Value) -> Result<Value, ToolError> {
        tool.execute(args).await
    }

    #[tokio::test]
    async fn env_roundtrip() {
        std::env::set_var("DIAS_TEST_VAR_XYZ", "123");
        let out = run(EnvGet, serde_json::json!({"name": "DIAS_TEST_VAR_XYZ"}))
            .await
            .unwrap();
        assert_eq!(out["present"], true);
        // Presence only: no value field (and no length side channel).
        assert!(out.get("value").is_none(), "env_get must not return a value: {out}");

        let out = run(EnvGet, serde_json::json!({"name": "DIAS_DEFINITELY_MISSING_XYZ"}))
            .await
            .unwrap();
        assert_eq!(out["present"], false);

        let out = run(EnvList, serde_json::json!({"prefix": "DIAS_TEST_VAR_"}))
            .await
            .unwrap();
        assert!(out["names"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n == "DIAS_TEST_VAR_XYZ"));
        std::env::remove_var("DIAS_TEST_VAR_XYZ");
    }

    /// Phase 0 (audit I2): a planted secret value must appear NOWHERE in
    /// either env tool's serialized output — including via the legacy
    /// `include_values: true` request, which is now ignored.
    #[tokio::test]
    async fn env_tools_never_return_values() {
        const PLANT: &str = "PLANTED-SECRET-VALUE-9f2c7d-distinctive";
        std::env::set_var("DIAS_TEST_SECRET_PLANT_GD0", PLANT);

        let out = run(EnvGet, serde_json::json!({"name": "DIAS_TEST_SECRET_PLANT_GD0"}))
            .await
            .unwrap();
        assert_eq!(out["present"], true, "presence checks must keep working");
        assert!(
            !serde_json::to_string(&out).unwrap().contains(PLANT),
            "env_get leaked the value: {out}"
        );

        let out = run(
            EnvList,
            serde_json::json!({"prefix": "DIAS_TEST_SECRET_PLANT_", "include_values": true}),
        )
        .await
        .unwrap();
        assert!(out["names"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n == "DIAS_TEST_SECRET_PLANT_GD0"));
        assert!(out.get("values").is_none(), "env_list must not return values: {out}");
        assert!(
            !serde_json::to_string(&out).unwrap().contains(PLANT),
            "env_list leaked the value: {out}"
        );

        // Unset var still reports absent through both shapes.
        let out = run(EnvGet, serde_json::json!({"name": "DIAS_TEST_SECRET_PLANT_GD0_UNSET"}))
            .await
            .unwrap();
        assert_eq!(out["present"], false);
        std::env::remove_var("DIAS_TEST_SECRET_PLANT_GD0");
    }

    #[tokio::test]
    async fn date_is_sane() {
        let out = run(DateNow, serde_json::json!({})).await.unwrap();
        let unix = out["unix"].as_i64().unwrap();
        assert!(unix > 1_700_000_000, "timestamp looks wrong: {unix}");
        assert!(out["utc_iso8601"].as_str().unwrap().ends_with('Z'));
    }

    #[tokio::test]
    async fn date_now_surfaces_weekday_date_time_and_offset() {
        // Bracket the call so a midnight/minute crossing mid-test
        // cannot flake the comparison.
        let before = chrono::Local::now();
        let out = run(DateNow, serde_json::json!({})).await.unwrap();
        let after = chrono::Local::now();
        let matches = |dt: chrono::DateTime<chrono::Local>| {
            out["weekday"] == dt.format("%A").to_string()
                && out["local_date"] == dt.format("%Y-%m-%d").to_string()
                && out["utc_offset"] == dt.format("%:z").to_string()
        };
        assert!(
            matches(before) || matches(after),
            "answer-shaped fields must agree with the local clock: {out}"
        );
        // local_time is HH:MM:SS shaped.
        let lt = out["local_time"].as_str().unwrap();
        assert_eq!(lt.len(), 8, "local_time: {lt}");
        assert_eq!(lt.as_bytes()[2], b':', "local_time: {lt}");
    }

    #[tokio::test]
    async fn uuid_is_v4_shaped() {
        let out = run(UuidNew, serde_json::json!({})).await.unwrap();
        let s = out["uuid"].as_str().unwrap();
        let parsed: uuid::Uuid = s.parse().expect("must parse as UUID");
        assert_eq!(parsed.get_version(), Some(uuid::Version::Random));
        assert_eq!(s.len(), 36);
    }
}

// ---------------------------------------------------------------------------
// machine_info
// ---------------------------------------------------------------------------

pub struct MachineInfo;
#[async_trait]
impl Tool for MachineInfo {
    fn name(&self) -> &str {
        "machine_info"
    }
    fn description(&self) -> &str {
        "Report YOUR machine: the private workspace folder where your file and shell tools are \
         jailed, plus any folders the user has granted you outside it. Call this before touching \
         files when you are unsure where you may read or write. Paths outside the workspace and \
         the granted folders are blocked — ask the user to grant a folder (bot panel → Granted \
         folders) instead of working around the block."
    }
    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }
    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        let (workspace, grants) = super::fs::current_machine();
        Ok(serde_json::json!({
            "workspace": workspace.to_string_lossy(),
            "granted_folders": grants.iter().map(|g| g.to_string_lossy().into_owned()).collect::<Vec<_>>(),
            "note": "File and shell tools only work inside the workspace and the granted folders.",
        }))
    }
}
