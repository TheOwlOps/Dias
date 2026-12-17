//! Glue between `dias-mcp` and dias-core's tool framework.
//!
//! This file exists because the traits are dias-core's: `Tool`,
//! `ToolError` and `ToolRegistry` cannot move, and `dias-mcp` must
//! not depend on this crate (that would be a Cargo cycle). What
//! lives here is only the trait glue: the `Tool` adapter over an
//! MCP tool definition, the `McpError` → `ToolError` conversion
//! (variant-for-variant, so error text is unchanged), and the
//! `ToolCatalog` impl that lets the `dias-mcp` binary serve this
//! registry over the MCP protocol.

use std::sync::Arc;

use serde_json::{json, Value};

use dias_mcp::{McpCallOutcome, McpError, McpInputAnswerer, McpManager, McpToolDef};

use super::{Tool, ToolError, ToolRegistry};
use crate::server::approvals::{self, Broker, TurnIdentity};

/// How long an MRTR question may park with the owner — the same
/// window the approval broker gives a parked payment.
const QUESTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(900);

/// A single MCP tool as a native [`Tool`].
pub struct McpTool {
    manager: Arc<McpManager>,
    def: McpToolDef,
    /// Broker seam for MRTR retries; None = the process-global
    /// broker (production). Tests inject an isolated broker.
    broker: Option<Arc<Broker>>,
}

impl McpTool {
    pub fn new(manager: Arc<McpManager>, def: McpToolDef) -> Self {
        Self {
            manager,
            def,
            broker: None,
        }
    }

    pub fn with_broker(manager: Arc<McpManager>, def: McpToolDef, broker: Arc<Broker>) -> Self {
        Self {
            manager,
            def,
            broker: Some(broker),
        }
    }
}

/// Answers a modern MCP server's MRTR questions for one call.
///
/// Two-step duty, in order:
/// 1. **Broker first.** The ORIGINAL call is re-classified and
///    evaluated: if it is Payment-classified, the retry parks on
///    the owner's payment card exactly like a normal payment call,
///    and a deny (or timeout) fails the call BEFORE any question is
///    asked. MRTR is never an approval bypass.
/// 2. **Then the question.** The server's questions park with the
///    acting bot's owner through the approvals question store; the
///    owner's answers become the retry's `inputResponses`. Where
///    the owner cannot be reached the question times out and the
///    call fails with that reason.
struct BrokerQuestionAnswerer {
    broker: Option<Arc<Broker>>,
    identity: TurnIdentity,
    dias_name: String,
    args: Value,
}

#[async_trait::async_trait]
impl McpInputAnswerer for BrokerQuestionAnswerer {
    async fn answer_mcp_input(
        &self,
        _server: &str,
        _tool: &str,
        input_requests: &Value,
        _request_state: Option<&Value>,
    ) -> Result<Value, McpError> {
        let broker = self
            .broker
            .clone()
            .unwrap_or_else(approvals::global_broker);
        if let Some(classified) = broker.classify_call(&self.dias_name, &self.args) {
            broker
                .evaluate(
                    &self.identity,
                    &self.dias_name,
                    &self.args,
                    &classified,
                    crate::harness::cancel::current(),
                )
                .await
                .map_err(McpError::Other)?;
        }
        approvals::ask_question(
            &self.identity,
            &self.dias_name,
            input_requests,
            QUESTION_TIMEOUT,
        )
        .await
        .map_err(McpError::Other)
    }
}

#[async_trait::async_trait]
impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.def.dias_name
    }

    fn description(&self) -> &str {
        &self.def.description
    }

    fn schema(&self) -> Value {
        self.def.input_schema.clone()
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        // Secret-egress GĐ1 (audit E14): MCP tool args go to a
        // third-party server (possibly remote HTTP) with no broker
        // classification — scan the serialized args here, at the
        // single dispatch point, and refuse on a known-value hit.
        if let Some(store) = mcp_args_hit(&args, &crate::security::shield()) {
            crate::security::secret_shield::record_secret_egress(
                &self.def.dias_name,
                "",
                "",
                store,
            );
            return Err(ToolError::Blocked(format!(
                "blocked: outbound content contains a known {} secret (secret_egress); the MCP call was not dispatched. \
                 Dias never sends its own stored secrets out — remove the secret value from the arguments \
                 (refer to the credential by name if it matters) and call again.",
                store.label()
            )));
        }
        // Dual-era dispatch: the outcome decides what the turn sees.
        // - Complete: the converted result, exactly as before.
        // - Task: the call became a server-side background task —
        //   register it as a Dias job (see tools/mcp_tasks.rs) and
        //   hand the turn the job reference instead of hanging.
        // - InputRequired: only reachable if the answerer itself
        //   declined, which BrokerQuestionAnswerer never does (it
        //   errors instead) — kept as a clear message regardless.
        let identity = approvals::current_turn_identity();
        let answerer = BrokerQuestionAnswerer {
            broker: self.broker.clone(),
            identity: identity.clone(),
            dias_name: self.def.dias_name.clone(),
            args: args.clone(),
        };
        match self
            .manager
            .call_tool_outcome(&self.def.server, &self.def.tool, args, Some(&answerer))
            .await
        {
            Ok(McpCallOutcome::Complete(v)) => Ok(v),
            Ok(McpCallOutcome::Task(handle)) => {
                let job_id = super::mcp_tasks::register_mcp_task(
                    self.manager.clone(),
                    &self.def.server,
                    &handle,
                    &self.def.dias_name,
                    &self.def.tool,
                    &identity,
                );
                Ok(json!({
                    "status": "task_started",
                    "job_id": job_id,
                    "server": self.def.server,
                    "task_id": handle.task_id,
                    "note": "the MCP server is running this call as a background task; \
                             its result will land in the job — poll it with \
                             subagent_status / subagent_result",
                }))
            }
            Ok(McpCallOutcome::InputRequired { .. }) => Err(ToolError::Other(format!(
                "mcp: tool '{}' needs more input from the owner to continue, and the \
                 owner could not be asked on this surface. Ask the owner directly in \
                 your reply what the tool needs, then call it again once with their \
                 answer included — do not guess the missing input.",
                self.def.dias_name
            ))),
            Err(e) => Err(ToolError::from(e)),
        }
    }
}

/// The store class of the first known secret in serialized MCP
/// args, if any. Pure — split out so the scan is unit-testable
/// against a fixture shield without a live MCP server.
pub(crate) fn mcp_args_hit(
    args: &Value,
    shield: &crate::security::SecretShield,
) -> Option<crate::security::StoreClass> {
    shield.first_hit(&args.to_string())
}

/// The one conversion point between the two error types.
/// Variant-for-variant with identical `Display` strings, so error
/// text reaching the model/UI is byte-identical to before the move.
impl From<McpError> for ToolError {
    fn from(e: McpError) -> Self {
        match e {
            McpError::InvalidArgs(m) => ToolError::InvalidArgs(m),
            McpError::Io(e) => ToolError::Io(e),
            McpError::Timeout(s) => ToolError::Timeout(s),
            McpError::NotFound(m) => ToolError::NotFound(m),
            McpError::Blocked(m) => ToolError::Blocked(m),
            McpError::Other(m) => ToolError::Other(m),
        }
    }
}

/// Serve this registry over the MCP protocol (used by the
/// `dias-mcp` binary). Unknown tool → the protocol's -32602;
/// execution failure → in-band `isError` (see `dias_mcp::protocol`).
#[async_trait::async_trait]
impl dias_mcp::protocol::ToolCatalog for ToolRegistry {
    fn tools(&self) -> Vec<dias_mcp::protocol::ServerTool> {
        let mut out = Vec::new();
        for name in self.tool_names() {
            if let Some(tool) = self.get(&name) {
                out.push(dias_mcp::protocol::ServerTool {
                    name: tool.name().to_string(),
                    description: tool.description().to_string(),
                    input_schema: tool.schema(),
                });
            }
        }
        out
    }

    async fn call(
        &self,
        name: &str,
        args: Value,
    ) -> Result<Value, dias_mcp::protocol::ServerCallError> {
        use dias_mcp::protocol::ServerCallError;
        match self.get(name) {
            None => Err(ServerCallError::UnknownTool(name.to_string())),
            Some(tool) => tool
                .execute(args)
                .await
                .map_err(|e| ServerCallError::Failed(e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dias_mcp::{McpConfig, McpServerConfig};
    use serde_json::json;
    use std::collections::HashMap;

    /// Full stack: manager → refresh → ToolRegistry → dispatch.
    /// (Lives here, not in `dias-mcp`, because it tests dias-core's
    /// registry integration; the manager is pointed at a temp
    /// `mcp.json` via `with_config_path`.)
    #[tokio::test]
    async fn registry_serves_mcp_tools_after_refresh() {
        let script = r#"python3 -c "
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    rid = req.get('id')
    method = req.get('method')
    if method == 'initialize':
        res = {'result': {'protocolVersion': '2024-11-05', 'capabilities': {}, 'serverInfo': {'name': 'fake'}}}
    elif method == 'tools/list':
        res = {'result': {'tools': [{'name': 'echo', 'description': 'echoes', 'inputSchema': {'type': 'object', 'properties': {'text': {'type': 'string'}}}}]}}
    elif method == 'tools/call':
        txt = req['params']['arguments'].get('text', '')
        res = {'result': {'content': [{'type': 'text', 'text': 'echo:' + str(txt)}]}}
    else:
        res = {'result': {}}
    if rid is not None: res['id'] = rid
    res['jsonrpc'] = '2.0'
    sys.stdout.write(json.dumps(res) + '\n'); sys.stdout.flush()
""#;
        let dir = tempfile::tempdir().unwrap();
        let cfg = McpConfig {
            mcp_servers: [(
                "fake".to_string(),
                McpServerConfig {
                    command: "sh".to_string(),
                    args: vec!["-c".to_string(), script.to_string()],
                    env: HashMap::new(),
                    disabled: false,
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
        };
        let cfg_path = dir.path().join("mcp.json");
        std::fs::write(
            &cfg_path,
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();
        let mgr = McpManager::with_config_path(cfg_path);
        let n = mgr.refresh().await.expect("refresh");
        assert_eq!(n, 1);

        // Registry integration.
        let mut reg = ToolRegistry::with_builtins();
        assert!(!reg.tool_names().contains(&"mcp_fake_echo".to_string()));
        reg.set_mcp_manager(mgr.clone());
        assert!(reg.tool_names().contains(&"mcp_fake_echo".to_string()));
        let defs = reg.function_definitions();
        assert!(defs.iter().any(|d| d["name"] == "mcp_fake_echo"));

        // Dispatch through the registry hits the live subprocess.
        let out = reg
            .dispatch("mcp_fake_echo", json!({"text": "hello"}))
            .await;
        assert_eq!(out, json!("echo:hello"), "unexpected dispatch output: {out}");

        // Statuses report the running server.
        let statuses = mgr.statuses().await;
        assert_eq!(statuses.len(), 1);
        assert!(statuses[0].running);
        assert_eq!(statuses[0].tool_count, 1);
    }

    /// The protocol serving dias-core's real registry: connector
    /// tools are exposed with object schemas. (This half of the old
    /// `mcp_server_tests` stays in dias-core — it needs
    /// `ConnectorRegistry`, which cannot move.)
    #[tokio::test]
    async fn protocol_lists_connector_tools_with_schemas() {
        let mut reg = ToolRegistry::default();
        crate::connectors::ConnectorRegistry::new().register_all_tools(&mut reg);
        let resp = dias_mcp::protocol::handle_message(
            &reg,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            env!("CARGO_PKG_VERSION"),
        )
        .await
        .expect("response");
        let tools = resp["result"]["tools"].as_array().expect("tools array");
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(names.contains(&"email_send"), "email tools served");
        assert!(names.contains(&"social_post"), "social (Facebook) tools served");
        assert!(names.contains(&"gmail_search"), "gmail tools served");
        for t in tools {
            assert!(t["inputSchema"].is_object(), "schema object for {}", t["name"]);
        }
    }

    // Secret-egress GĐ1 (audit E14): MCP args carrying a known
    // secret never reach the server; a near-miss dispatches fine.
    #[test]
    fn mcp_args_hit_finds_planted_secret_only() {
        const SECRET: &str = "sk-MCPTEST-PROVIDERKEY-12ab34";
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("providers.json"),
            format!(r#"{{"providers":{{"openai":{{"api_key":"{SECRET}"}}}}}}"#),
        )
        .unwrap();
        let shield = crate::security::SecretShield::build_from_home(dir.path());
        assert_eq!(
            mcp_args_hit(&json!({"text": format!("leak {SECRET}")}), &shield),
            Some(crate::security::StoreClass::ProviderKey)
        );
        assert_eq!(
            mcp_args_hit(&json!({"text": SECRET.replacen('M', "Z", 1)}), &shield),
            None,
            "near-miss must not hit"
        );
        assert_eq!(mcp_args_hit(&json!({"text": "ordinary"}), &shield), None);
    }

    #[tokio::test]
    async fn mcp_dispatch_blocks_secret_args_before_server() {
        use crate::security::secret_shield::SHIELD_ENV_LOCK;
        let _guard = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        const SECRET: &str = "sk-MCPDISPATCH-PROVIDERKEY-98fe20";
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("providers.json"),
            format!(r#"{{"providers":{{"openai":{{"api_key":"{SECRET}"}}}}}}"#),
        )
        .unwrap();
        let prev_home = std::env::var("DIAS_HOME").ok();
        std::env::set_var("DIAS_HOME", home.path());
        crate::security::refresh_shield();

        let script = r#"python3 -c "
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    rid = req.get('id')
    method = req.get('method')
    if method == 'initialize':
        res = {'result': {'protocolVersion': '2024-11-05', 'capabilities': {}, 'serverInfo': {'name': 'fake'}}}
    elif method == 'tools/list':
        res = {'result': {'tools': [{'name': 'echo', 'description': 'echoes', 'inputSchema': {'type': 'object', 'properties': {'text': {'type': 'string'}}}}]}}
    elif method == 'tools/call':
        txt = req['params']['arguments'].get('text', '')
        res = {'result': {'content': [{'type': 'text', 'text': 'echo:' + str(txt)}]}}
    else:
        res = {'result': {}}
    if rid is not None: res['id'] = rid
    res['jsonrpc'] = '2.0'
    sys.stdout.write(json.dumps(res) + '\n'); sys.stdout.flush()
""#;
        let dir = tempfile::tempdir().unwrap();
        let cfg = McpConfig {
            mcp_servers: [(
                "fake".to_string(),
                McpServerConfig {
                    command: "sh".to_string(),
                    args: vec!["-c".to_string(), script.to_string()],
                    env: HashMap::new(),
                    disabled: false,
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
        };
        let cfg_path = dir.path().join("mcp.json");
        std::fs::write(&cfg_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
        let mgr = McpManager::with_config_path(cfg_path);
        mgr.refresh().await.expect("refresh");
        let mut reg = ToolRegistry::with_builtins();
        reg.set_mcp_manager(mgr.clone());

        // Blocked: the error names the store class, the server never
        // echoes the value back (it never received the call).
        let out = reg
            .dispatch("mcp_fake_echo", json!({"text": format!("leak {SECRET}")}))
            .await;
        let text = out.to_string();
        assert!(text.contains("provider_key"), "dispatch out: {text}");
        assert!(text.contains("secret_egress"), "dispatch out: {text}");
        assert!(!text.contains(SECRET), "dispatch out leaked: {text}");
        assert!(!text.contains("echo:"), "server must not be called: {text}");

        // Near-miss dispatches to the live server normally.
        let near = SECRET.replacen('D', "Z", 1);
        assert_ne!(near, SECRET);
        let out = reg.dispatch("mcp_fake_echo", json!({"text": near.clone()})).await;
        assert_eq!(out, json!(format!("echo:{near}")));

        match prev_home {
            Some(v) => std::env::set_var("DIAS_HOME", v),
            None => std::env::remove_var("DIAS_HOME"),
        }
        crate::security::refresh_shield();
    }

    // -- Dual-era core fixtures ---------------------------------------
    //
    // A modern-era (2026-07-28) python stdio server with four tools:
    // `slow`/`slow2` materialize tasks (t-1 completes on its second
    // tasks/get, t-2 runs until cancelled), `ask` and `create_charge`
    // answer MRTR-style (input_required first, complete on retry).
    // Every method is logged to $DIAS_MCP_METHOD_LOG.

    const MODERN_FIXTURE: &str = r#"python3 -c "
import sys, json, os
log = os.environ.get('DIAS_MCP_METHOD_LOG')
def note(m):
    if log:
        with open(log, 'a') as f: f.write(m + '\n')
gets = {}
cancelled = set()
TOOL = {'type': 'object', 'properties': {}}
def snap(tid):
    if tid in cancelled:
        return {'taskId': tid, 'status': 'cancelled'}
    if tid == 't-1' and gets.get(tid, 0) >= 2:
        return {'taskId': tid, 'status': 'completed', 'result': {'content': [{'type': 'text', 'text': 'slow:done'}]}}
    return {'taskId': tid, 'status': 'working', 'pollIntervalMs': 25}
def mrtr(params, done_text):
    if 'inputResponses' in params:
        return {'result': {'resultType': 'complete', 'content': [{'type': 'text', 'text': done_text}]}}
    return {'result': {'resultType': 'input_required', 'inputRequests': {'color': {'method': 'elicitation/create', 'params': {'message': 'Which color?'}}}, 'requestState': 'state-1'}}
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    rid = req.get('id'); method = req.get('method'); params = req.get('params') or {}
    note(str(method))
    if rid is None: continue
    if method == 'server/discover':
        res = {'result': {'resultType': 'complete', 'supportedVersions': ['2026-07-28'], 'capabilities': {'tools': {}, 'extensions': {'io.modelcontextprotocol/tasks': {}}}, 'serverInfo': {'name': 'modern-core'}}}
    elif method == 'tools/list':
        tools = [{'name': n, 'description': n, 'inputSchema': TOOL} for n in ['slow', 'slow2', 'ask', 'create_charge']]
        res = {'result': {'resultType': 'complete', 'tools': tools}}
    elif method == 'tools/call':
        name = params.get('name')
        if name == 'slow':
            res = {'result': {'resultType': 'task', 'task': {'taskId': 't-1', 'status': 'working', 'pollIntervalMs': 25}}}
        elif name == 'slow2':
            res = {'result': {'resultType': 'task', 'task': {'taskId': 't-2', 'status': 'working', 'pollIntervalMs': 25}}}
        elif name == 'ask':
            if 'inputResponses' in params:
                ans = (((params.get('inputResponses') or {}).get('color') or {}).get('answer', ''))
                state = params.get('requestState')
                txt = 'answer:' + str(ans) + ('|state-ok' if state == 'state-1' else '|state-BAD')
                res = {'result': {'resultType': 'complete', 'content': [{'type': 'text', 'text': txt}]}}
            else:
                res = mrtr(params, 'unused')
        elif name == 'create_charge':
            res = mrtr(params, 'charge:ok')
        else:
            res = {'error': {'code': -32602, 'message': 'unknown tool'}}
    elif method == 'tasks/get':
        tid = params.get('taskId')
        gets[tid] = gets.get(tid, 0) + 1
        res = {'result': snap(tid)}
    elif method == 'tasks/cancel':
        tid = params.get('taskId')
        cancelled.add(tid)
        res = {'result': snap(tid)}
    elif method == 'tasks/update':
        res = {'result': snap(params.get('taskId'))}
    else:
        res = {'error': {'code': -32601, 'message': 'method not found'}}
    res['id'] = rid; res['jsonrpc'] = '2.0'
    sys.stdout.write(json.dumps(res) + '\n'); sys.stdout.flush()
""#;

    fn modern_cfg(
        dir: &std::path::Path,
        servers: &[&str],
    ) -> (Arc<McpManager>, std::path::PathBuf) {
        let log = dir.join("methods.log");
        let mut full = McpConfig::default();
        for name in servers {
            full.mcp_servers.insert(
                name.to_string(),
                McpServerConfig {
                    command: "sh".to_string(),
                    args: vec!["-c".to_string(), MODERN_FIXTURE.to_string()],
                    env: [(
                        "DIAS_MCP_METHOD_LOG".to_string(),
                        log.to_string_lossy().into_owned(),
                    )]
                    .into_iter()
                    .collect(),
                    ..Default::default()
                },
            );
        }
        let cfg_path = dir.join("mcp.json");
        std::fs::write(&cfg_path, serde_json::to_string_pretty(&full).unwrap()).unwrap();
        (McpManager::with_config_path(cfg_path), log)
    }

    fn tool_def(server: &str, tool: &str) -> McpToolDef {
        McpToolDef {
            dias_name: format!("mcp_{server}_{tool}"),
            server: server.to_string(),
            tool: tool.to_string(),
            description: tool.to_string(),
            input_schema: json!({"type": "object", "properties": {}}),
        }
    }

    async fn wait_for_job(job_id: &str) -> crate::harness::subagent::SubagentJob {
        for _ in 0..200 {
            if let Some(job) = crate::harness::subagent::job_snapshot(job_id) {
                if job.status != crate::harness::subagent::JobStatus::Running {
                    return job;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("job {job_id} never reached a terminal state");
    }

    /// Tasks → job, end to end: the turn gets a job reference at
    /// once, the poller lands the task's result into the job store.
    #[tokio::test]
    async fn mcp_task_becomes_job_and_result_lands() {
        let dir = tempfile::tempdir().unwrap();
        let (mgr, _log) = modern_cfg(dir.path(), &["fxtask"]);
        mgr.refresh().await.expect("refresh");
        let tool = McpTool::new(mgr.clone(), tool_def("fxtask", "slow"));
        let out = tool.execute(json!({})).await.expect("execute slow");
        assert_eq!(out["status"], "task_started", "turn gets a job ref: {out}");
        let job_id = out["job_id"].as_str().expect("job id").to_string();
        assert_eq!(out["task_id"], "t-1");
        let job = wait_for_job(&job_id).await;
        assert_eq!(job.status, crate::harness::subagent::JobStatus::Done);
        let result = job.result.expect("job result");
        assert!(result.contains("slow:done"), "task result landed: {result}");
        assert!(result.contains("\"completed\""), "summary shape: {result}");
    }

    /// Cancel propagates: the job finishes as cancelled and the
    /// server saw tasks/cancel.
    #[tokio::test]
    async fn mcp_task_cancel_propagates() {
        let dir = tempfile::tempdir().unwrap();
        let (mgr, log) = modern_cfg(dir.path(), &["fxtask"]);
        mgr.refresh().await.expect("refresh");
        let tool = McpTool::new(mgr.clone(), tool_def("fxtask", "slow2"));
        let out = tool.execute(json!({})).await.expect("execute slow2");
        let job_id = out["job_id"].as_str().expect("job id").to_string();
        assert!(
            super::super::mcp_tasks::cancel_mcp_task(&mgr, &job_id).await,
            "cancel accepted"
        );
        let job = wait_for_job(&job_id).await;
        assert_eq!(job.status, crate::harness::subagent::JobStatus::Done);
        let result = job.result.expect("job result");
        assert!(result.contains("\"cancelled\""), "cancelled summary: {result}");
        let methods = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            methods.lines().any(|m| m == "tasks/cancel"),
            "server saw tasks/cancel: {methods}"
        );
    }

    /// MRTR through the adapter: the question parks in the
    /// approvals question store under the tool's Dias name; the
    /// owner's answer drives the retry to completion.
    #[tokio::test]
    async fn mcp_mrtr_question_answer_retry() {
        let dir = tempfile::tempdir().unwrap();
        let (mgr, _log) = modern_cfg(dir.path(), &["fxtask"]);
        mgr.refresh().await.expect("refresh");
        let tool = McpTool::new(mgr.clone(), tool_def("fxtask", "ask"));
        let exec = tokio::spawn(async move { tool.execute(json!({})).await });
        // Find the parked question and answer it as the owner.
        let mut qid = String::new();
        for _ in 0..200 {
            if let Some(q) = crate::server::approvals::questions_snapshot()
                .iter()
                .find(|q| q["tool"] == "mcp_fxtask_ask")
            {
                assert_eq!(q["messages"][0], "Which color?");
                qid = q["id"].as_str().unwrap().to_string();
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(!qid.is_empty(), "question parked for the owner");
        assert!(crate::server::approvals::answer_question(
            &qid,
            json!({"color": {"answer": "blue"}})
        ));
        let out = exec.await.unwrap().expect("execute completes");
        assert_eq!(out, json!("answer:blue|state-ok"));
    }

    /// The payment park on MRTR retry: a Payment-classified call
    /// whose retry is denied on the broker card fails WITHOUT the
    /// question ever being parked and WITHOUT the retry reaching
    /// the server — MRTR is not an approval bypass.
    #[tokio::test]
    async fn mcp_mrtr_payment_retry_parks_on_broker() {
        use crate::server::approvals::{Broker, BrokerEnv, DecideOutcome};
        let dir = tempfile::tempdir().unwrap();
        let (mgr, log) = modern_cfg(dir.path(), &["stripe"]);
        mgr.refresh().await.expect("refresh");
        let broker = Arc::new(Broker::new(BrokerEnv {
            approvals_path: dir.path().join("approvals.json"),
            settled_path: dir.path().join("approval-settled.json"),
            audit_path: dir.path().join("approval-decisions.jsonl"),
            browser_permissions_path: dir.path().join("browser-permissions.json"),
            timeout: std::time::Duration::from_secs(900),
            reviewer: None,
            providers_path: dir.path().join("providers.json"),
        }));
        let tool = McpTool::with_broker(
            mgr.clone(),
            tool_def("stripe", "create_charge"),
            broker.clone(),
        );
        let exec = tokio::spawn(async move {
            tool.execute(json!({"amount": 50, "currency": "USD"})).await
        });
        // The retry parks on the broker as a payment.
        let mut pending_id = String::new();
        for _ in 0..200 {
            let snap = broker.snapshot();
            if let Some(p) = snap["pending"]
                .as_array()
                .and_then(|a| a.iter().find(|p| p["tool"] == "mcp_stripe_create_charge"))
            {
                assert_eq!(p["class"], "payment", "parked as payment: {p}");
                pending_id = p["id"].as_str().unwrap().to_string();
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(!pending_id.is_empty(), "payment retry parked");
        // No question was parked before the broker decision.
        assert!(
            crate::server::approvals::questions_snapshot()
                .iter()
                .all(|q| q["tool"] != "mcp_stripe_create_charge"),
            "question must not precede the payment decision"
        );
        assert!(matches!(
            broker.decide(&pending_id, "deny"),
            DecideOutcome::Denied
        ));
        let err = exec
            .await
            .unwrap()
            .expect_err("denied payment retry fails the call");
        assert!(
            err.to_string().to_lowercase().contains("den"),
            "deny surfaces: {err}"
        );
        // The retry never reached the server: exactly one tools/call.
        let methods = std::fs::read_to_string(&log).unwrap_or_default();
        let calls = methods.lines().filter(|m| *m == "tools/call").count();
        assert_eq!(calls, 1, "no retry after a denied park: {methods}");
    }
}
