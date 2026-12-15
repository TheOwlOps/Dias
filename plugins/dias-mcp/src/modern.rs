//! MCP spec 2026-07-28 ("modern" era) wire helpers for the client.
//!
//! The modern era removes the `initialize` handshake and protocol
//! sessions: every request describes itself through a `_meta`
//! envelope, servers advertise themselves through `server/discover`,
//! and every result carries a `resultType` discriminator —
//! `"complete"`, `"input_required"` (MRTR: the server needs answers
//! before the call can proceed) or `"task"` (the Tasks extension
//! materialized a background task instead of a result).
//!
//! Everything in this module is pure (values in, values out) so the
//! era engine in `client.rs` stays transport code and the parsing
//! rules are unit-testable without a server. Field-name handling is
//! deliberately liberal where the spec's own documents vary in
//! presentation (e.g. the discover result's version list): the era
//! verdict never hinges on one guessed spelling when an alias is
//! unambiguous.

use serde_json::{json, Map, Value};

/// The modern protocol revision this client speaks.
pub const MODERN_PROTOCOL_VERSION: &str = "2026-07-28";
/// The legacy revision Dias's client has always offered in
/// `initialize` (kept byte-identical for legacy servers).
pub const LEGACY_PROTOCOL_VERSION: &str = "2024-11-05";

/// `_meta` keys (per-request envelope, modern era).
pub const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
pub const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
pub const META_CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";

/// Extension identifiers declared in the capabilities `extensions` map.
pub const TASKS_EXTENSION_ID: &str = "io.modelcontextprotocol/tasks";
pub const UI_EXTENSION_ID: &str = "io.modelcontextprotocol/ui";

/// JSON-RPC error codes (2026-07-28 renumbering; the spec-reserved
/// range is -32020..=-32099, carved out by the error-code allocation
/// policy in the 2026-07-28 changelog).
pub const ERR_HEADER_MISMATCH: i64 = -32020;
pub const ERR_MISSING_REQUIRED_CLIENT_CAPABILITY: i64 = -32021;
pub const ERR_UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;

/// Which protocol era a connection speaks. Determined once per
/// connection by the discover probe (or an era-cache hint) and fixed
/// for the connection's lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpEra {
    /// 2025-11-25 and earlier: `initialize` handshake + sessions.
    Legacy,
    /// 2026-07-28: stateless per-request `_meta`, `resultType`.
    Modern,
}

/// The client's modern capabilities object: the extensions map is
/// how Tasks support is signalled (empty object = supported, no
/// settings are defined for it). No other capabilities are claimed —
/// MRTR answers ride ordinary retries, not a capability.
fn client_capabilities() -> Value {
    json!({
        "extensions": {
            TASKS_EXTENSION_ID: {},
        },
    })
}

/// The `_meta` envelope every modern request carries.
pub fn modern_meta(client_version: &str) -> Value {
    json!({
        META_PROTOCOL_VERSION: MODERN_PROTOCOL_VERSION,
        META_CLIENT_CAPABILITIES: client_capabilities(),
        META_CLIENT_INFO: {"name": "dias", "version": client_version},
    })
}

/// Return `params` with the modern `_meta` envelope merged in.
/// Existing `_meta` keys are preserved except the three reserved
/// ones, which are always (re)asserted — a caller-supplied protocol
/// version must never disagree with the connection's era. Non-object
/// params are wrapped (`{"value": …}` is not a shape any of Dias's
/// calls produce; the wrap keeps the function total).
pub fn with_modern_meta(params: &Value, client_version: &str) -> Value {
    let mut obj: Map<String, Value> = match params.as_object() {
        Some(o) => o.clone(),
        None => {
            let mut m = Map::new();
            m.insert("value".to_string(), params.clone());
            m
        }
    };
    let mut meta: Map<String, Value> = obj
        .get("_meta")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(env) = modern_meta(client_version).as_object() {
        for (k, v) in env {
            meta.insert(k.clone(), v.clone());
        }
    }
    obj.insert("_meta".to_string(), Value::Object(meta));
    Value::Object(obj)
}

/// What a `server/discover` result told us.
#[derive(Clone, Debug, PartialEq)]
pub struct DiscoverInfo {
    /// Protocol versions the server advertises, as listed.
    pub versions: Vec<String>,
    /// The server's capabilities object (`{}` when absent).
    pub capabilities: Value,
    /// True when any advertised version is the modern revision or
    /// later (ISO date strings order lexicographically).
    pub supports_modern: bool,
}

/// Parse a `server/discover` result. `None` when the value carries
/// no version list at all — the shape a legacy server (or a Dias
/// test fixture) produces when it treats the unknown method as a
/// no-op `{}`; that is the era probe's legacy signal, distinct from
/// a discover answer that lists only old versions.
pub fn parse_discover_result(result: &Value) -> Option<DiscoverInfo> {
    let versions = string_list(
        result
            .get("supportedVersions")
            .or_else(|| result.get("protocolVersions"))
            .or_else(|| result.get("versions")),
    )?;
    let supports_modern = versions
        .iter()
        .any(|v| v.as_str() >= MODERN_PROTOCOL_VERSION);
    Some(DiscoverInfo {
        versions,
        capabilities: result
            .get("capabilities")
            .cloned()
            .unwrap_or_else(|| json!({})),
        supports_modern,
    })
}

/// The version list a `-32022 UnsupportedProtocolVersion` error
/// carries in its `data` (`supported` per the spec; aliases accepted).
pub fn supported_versions_from_error_data(data: Option<&Value>) -> Vec<String> {
    let Some(data) = data else {
        return Vec::new();
    };
    string_list(
        data.get("supported")
            .or_else(|| data.get("supportedVersions"))
            .or_else(|| data.get("protocolVersions")),
    )
    .unwrap_or_default()
}

fn string_list(v: Option<&Value>) -> Option<Vec<String>> {
    let arr = v?.as_array()?;
    let out: Vec<String> = arr
        .iter()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect();
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Does a capabilities object advertise the Tasks extension? The
/// extensions map lives inside the capabilities object
/// (`capabilities.extensions`); a top-level `extensions` sibling is
/// accepted defensively.
pub fn capabilities_advertise_tasks(capabilities: &Value) -> bool {
    let has = |v: Option<&Value>| {
        v.and_then(Value::as_object)
            .map(|o| o.contains_key(TASKS_EXTENSION_ID))
            .unwrap_or(false)
    };
    has(capabilities.get("extensions")) || has(Some(capabilities))
}

/// A task handle, as returned by a `tools/call` that the server
/// materialized into a background task (`CreateTaskResult`).
#[derive(Clone, Debug, PartialEq)]
pub struct McpTaskHandle {
    pub task_id: String,
    /// Server-reported status at creation (`working` normally).
    pub status: String,
    /// Server-suggested poll cadence, when provided.
    pub poll_interval_ms: Option<u64>,
    /// Task time-to-live (`null`/absent = unlimited).
    pub ttl_ms: Option<i64>,
}

/// One `tasks/get` snapshot of a task.
#[derive(Clone, Debug, PartialEq)]
pub struct McpTaskSnapshot {
    pub task_id: String,
    /// `working` | `input_required` | `completed` | `failed` | `cancelled`.
    pub status: String,
    pub status_message: Option<String>,
    pub poll_interval_ms: Option<u64>,
    /// On `completed`: what the original request would have returned.
    pub result: Option<Value>,
    /// On `failed`: the JSON-RPC error object.
    pub error: Option<Value>,
    /// On `input_required`: the MRTR requests awaiting answers.
    pub input_requests: Option<Value>,
    /// The opaque state the client must echo on `tasks/update`.
    pub request_state: Option<Value>,
}

fn task_fields(result: &Value) -> Option<&Map<String, Value>> {
    // A task arrives either as the result itself or wrapped in a
    // `task` member (CreateTaskResult). Accept both.
    if let Some(t) = result.get("task").and_then(Value::as_object) {
        return Some(t);
    }
    result.as_object()
}

fn parse_task_common(result: &Value) -> Option<(String, String, Option<u64>, Option<i64>)> {
    let obj = task_fields(result)?;
    let task_id = obj.get("taskId")?.as_str()?.to_string();
    if task_id.is_empty() {
        return None;
    }
    let status = obj
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("working")
        .to_string();
    let poll_interval_ms = obj.get("pollIntervalMs").and_then(Value::as_u64);
    let ttl_ms = obj.get("ttlMs").and_then(Value::as_i64);
    Some((task_id, status, poll_interval_ms, ttl_ms))
}

/// Parse a `CreateTaskResult` (`resultType: "task"`). `None` when
/// the shape is not a usable handle — the caller then treats the
/// result as an ordinary (if odd) completion rather than hanging.
pub fn parse_task_handle(result: &Value) -> Option<McpTaskHandle> {
    let (task_id, status, poll_interval_ms, ttl_ms) = parse_task_common(result)?;
    Some(McpTaskHandle {
        task_id,
        status,
        poll_interval_ms,
        ttl_ms,
    })
}

/// Parse a `tasks/get` result into a snapshot.
pub fn parse_task_snapshot(result: &Value) -> Option<McpTaskSnapshot> {
    let (task_id, status, poll_interval_ms, _ttl) = parse_task_common(result)?;
    let obj = task_fields(result)?;
    Some(McpTaskSnapshot {
        task_id,
        status,
        status_message: obj
            .get("statusMessage")
            .and_then(Value::as_str)
            .map(str::to_string),
        poll_interval_ms,
        result: obj.get("result").cloned(),
        error: obj.get("error").cloned(),
        input_requests: obj.get("inputRequests").cloned(),
        request_state: obj.get("requestState").cloned(),
    })
}

/// One validated `x-mcp-header` binding (SEP-2243): a root property
/// of a tool's `inputSchema` whose primitive argument value is
/// mirrored into the `Mcp-Param-{name}` HTTP header on `tools/call`
/// over Streamable HTTP.
#[derive(Clone, Debug, PartialEq)]
pub struct McpHeaderBinding {
    /// The inputSchema property name (a root property — the only
    /// statically reachable position this client mirrors from).
    pub property: String,
    /// The full header name, `Mcp-Param-` + the annotation value.
    pub header: String,
}

/// HTTP field-name token characters (RFC 9110 §5.1 `tchar`).
fn is_http_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// Validate the `x-mcp-header` annotations in one tool's
/// `inputSchema` and return the bindings. Per SEP-2243 a Streamable
/// HTTP client MUST reject a tool definition whose annotations
/// violate the constraints (the caller excludes the tool and logs
/// why); other transports MAY ignore the annotations entirely, so
/// this is only consulted for HTTP servers.
///
/// Constraints enforced, on root `properties` (the statically
/// reachable positions): the annotation value is a non-empty HTTP
/// token without control characters; values are case-insensitively
/// unique within the schema; the annotated property's declared
/// `type` is one of the permitted primitives (`string`, `integer`,
/// `boolean` — `number` is NOT permitted).
pub fn x_mcp_header_bindings(input_schema: &Value) -> Result<Vec<McpHeaderBinding>, String> {
    let mut out: Vec<McpHeaderBinding> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let Some(props) = input_schema
        .get("properties")
        .and_then(Value::as_object)
    else {
        return Ok(out);
    };
    for (prop, pschema) in props {
        let Some(anno) = pschema.get("x-mcp-header") else {
            continue;
        };
        let name = anno
            .as_str()
            .ok_or_else(|| format!("property '{prop}': x-mcp-header value is not a string"))?;
        if !is_http_token(name) {
            return Err(format!(
                "property '{prop}': x-mcp-header value '{name}' is not a valid HTTP token"
            ));
        }
        let lowered = name.to_lowercase();
        if seen.contains(&lowered) {
            return Err(format!(
                "x-mcp-header value '{name}' is used more than once (case-insensitive)"
            ));
        }
        seen.push(lowered);
        match pschema.get("type").and_then(Value::as_str) {
            Some("string") | Some("integer") | Some("boolean") => {}
            other => {
                return Err(format!(
                    "property '{prop}': x-mcp-header requires a primitive type \
                     (string, integer, boolean), found {}",
                    other.unwrap_or("<none>")
                ))
            }
        }
        out.push(McpHeaderBinding {
            property: prop.clone(),
            header: format!("Mcp-Param-{name}"),
        });
    }
    Ok(out)
}

/// The `Mcp-Param-*` headers one `tools/call` must carry: for each
/// binding, when the caller supplied a primitive value for the
/// property, mirror it (the argument ALSO stays in the JSON body —
/// the header is a mirror for intermediaries, not a move). Values
/// that are not primitive at runtime (schema drift) are skipped,
/// never stringified into a header — a header built from an object
/// would be garbage and a possible injection vector; CR/LF in a
/// string value likewise disqualifies it.
pub fn x_mcp_param_headers(input_schema: &Value, arguments: &Value) -> Vec<(String, String)> {
    let Ok(bindings) = x_mcp_header_bindings(input_schema) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for b in bindings {
        let Some(v) = arguments.get(&b.property) else {
            continue;
        };
        let text = match v {
            Value::String(s) if !s.contains(['\r', '\n']) => s.clone(),
            Value::Bool(bv) => bv.to_string(),
            Value::Number(n) => match n.as_i64() {
                Some(i) => i.to_string(),
                None => continue,
            },
            _ => continue,
        };
        out.push((b.header, text));
    }
    out
}

/// The discriminated shape of one RPC result in the modern era.
/// Legacy results (no `resultType`) discriminate as `Complete` —
/// the spec's own rule for older servers.
#[derive(Clone, Debug, PartialEq)]
pub enum CallResult {
    /// `resultType` absent or `"complete"` (or an unrecognized
    /// value: unknown discriminators degrade to a plain result
    /// rather than a hang — the value is still the server's answer).
    Complete,
    /// MRTR: the server needs answers before the call proceeds.
    InputRequired {
        /// The requests to answer, keyed as the server keyed them.
        input_requests: Value,
        /// Opaque state to echo back on the retry.
        request_state: Option<Value>,
    },
    /// The server materialized a background task.
    Task(McpTaskHandle),
}

/// Discriminate one RPC result by its `resultType`.
pub fn discriminate_result(result: &Value) -> CallResult {
    match result.get("resultType").and_then(Value::as_str) {
        Some("input_required") => CallResult::InputRequired {
            input_requests: result
                .get("inputRequests")
                .cloned()
                .unwrap_or_else(|| json!({})),
            request_state: result.get("requestState").cloned(),
        },
        Some("task") => match parse_task_handle(result) {
            Some(h) => CallResult::Task(h),
            None => CallResult::Complete,
        },
        _ => CallResult::Complete,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_envelope_carries_version_capabilities_and_identity() {
        let meta = modern_meta("1.2.3");
        assert_eq!(meta[META_PROTOCOL_VERSION], "2026-07-28");
        assert_eq!(
            meta[META_CLIENT_CAPABILITIES]["extensions"][TASKS_EXTENSION_ID],
            json!({})
        );
        assert_eq!(meta[META_CLIENT_INFO]["name"], "dias");
        assert_eq!(meta[META_CLIENT_INFO]["version"], "1.2.3");
    }

    #[test]
    fn with_modern_meta_merges_and_reasserts_reserved_keys() {
        let params = json!({"name": "echo", "_meta": {"custom": 1, META_PROTOCOL_VERSION: "1999-01-01"}});
        let out = with_modern_meta(&params, "9.9");
        assert_eq!(out["name"], "echo");
        assert_eq!(out["_meta"]["custom"], 1, "caller meta preserved");
        assert_eq!(
            out["_meta"][META_PROTOCOL_VERSION], "2026-07-28",
            "reserved key reasserted"
        );
    }

    #[test]
    fn discover_parse_accepts_supported_versions() {
        let info = parse_discover_result(&json!({
            "supportedVersions": ["2026-07-28"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "modern"},
        }))
        .expect("discover result");
        assert!(info.supports_modern);
        assert_eq!(info.capabilities, json!({"tools": {}}));
    }

    #[test]
    fn discover_parse_older_only_is_not_modern() {
        let info = parse_discover_result(&json!({"protocolVersions": ["2025-11-25"]}))
            .expect("discover result");
        assert!(!info.supports_modern);
    }

    #[test]
    fn discover_parse_empty_object_is_none() {
        // The legacy-fixture shape: unknown method answered `{}`.
        assert!(parse_discover_result(&json!({})).is_none());
        assert!(parse_discover_result(&json!({"tools": []})).is_none());
    }

    #[test]
    fn error_data_supported_list() {
        let v = supported_versions_from_error_data(Some(&json!({"supported": ["2026-07-28"]})));
        assert_eq!(v, vec!["2026-07-28".to_string()]);
        assert!(supported_versions_from_error_data(None).is_empty());
        assert!(supported_versions_from_error_data(Some(&json!({}))).is_empty());
    }

    #[test]
    fn tasks_capability_detection() {
        let caps = json!({"tools": {}, "extensions": {TASKS_EXTENSION_ID: {}}});
        assert!(capabilities_advertise_tasks(&caps));
        assert!(!capabilities_advertise_tasks(&json!({"tools": {}})));
        assert!(!capabilities_advertise_tasks(&json!({})));
    }

    #[test]
    fn discriminate_complete_and_legacy() {
        assert_eq!(discriminate_result(&json!({"content": []})), CallResult::Complete);
        assert_eq!(
            discriminate_result(&json!({"resultType": "complete", "content": []})),
            CallResult::Complete
        );
        assert_eq!(
            discriminate_result(&json!({"resultType": "something_new"})),
            CallResult::Complete
        );
    }

    #[test]
    fn discriminate_input_required() {
        let r = discriminate_result(&json!({
            "resultType": "input_required",
            "inputRequests": {"q1": {"method": "elicitation/create", "params": {"message": "color?"}}},
            "requestState": "opaque-1",
        }));
        match r {
            CallResult::InputRequired { input_requests, request_state } => {
                assert_eq!(input_requests["q1"]["method"], "elicitation/create");
                assert_eq!(request_state, Some(json!("opaque-1")));
            }
            other => panic!("expected InputRequired, got {other:?}"),
        }
    }

    #[test]
    fn discriminate_task_handle_wrapped_and_bare() {
        let wrapped = discriminate_result(&json!({
            "resultType": "task",
            "task": {"taskId": "t-1", "status": "working", "pollIntervalMs": 250, "ttlMs": null},
        }));
        match wrapped {
            CallResult::Task(h) => {
                assert_eq!(h.task_id, "t-1");
                assert_eq!(h.poll_interval_ms, Some(250));
                assert_eq!(h.ttl_ms, None);
            }
            other => panic!("expected Task, got {other:?}"),
        }
        // A task discriminator without a usable id degrades to Complete.
        assert_eq!(
            discriminate_result(&json!({"resultType": "task", "task": {"status": "working"}})),
            CallResult::Complete
        );
    }

    #[test]
    fn x_mcp_header_bindings_validate_and_mirror() {
        let schema = json!({
            "type": "object",
            "properties": {
                "region": {"type": "string", "x-mcp-header": "Region"},
                "retries": {"type": "integer", "x-mcp-header": "Retries"},
                "force": {"type": "boolean", "x-mcp-header": "Force"},
                "plain": {"type": "string"},
            },
        });
        let bindings = x_mcp_header_bindings(&schema).expect("valid annotations");
        assert_eq!(bindings.len(), 3);
        let mut headers = x_mcp_param_headers(
            &schema,
            &json!({"region": "eu-west", "retries": 3, "force": false, "plain": "x"}),
        );
        headers.sort();
        assert_eq!(
            headers,
            vec![
                ("Mcp-Param-Force".to_string(), "false".to_string()),
                ("Mcp-Param-Region".to_string(), "eu-west".to_string()),
                ("Mcp-Param-Retries".to_string(), "3".to_string()),
            ]
        );
        // Missing arguments mirror nothing; a non-primitive runtime
        // value is skipped, never stringified.
        assert!(x_mcp_param_headers(&schema, &json!({})).is_empty());
        assert!(x_mcp_param_headers(&schema, &json!({"region": {"x": 1}})).is_empty());
        // A CRLF-bearing string must never reach a header line.
        assert!(x_mcp_param_headers(&schema, &json!({"region": "a\r\nInjected: 1"})).is_empty());
    }

    #[test]
    fn x_mcp_header_bindings_reject_violations() {
        let case = |props: Value| {
            x_mcp_header_bindings(&json!({"type": "object", "properties": props}))
        };
        // `number` is explicitly not a permitted primitive.
        assert!(case(json!({"r": {"type": "number", "x-mcp-header": "R"}})).is_err());
        // Non-primitive / undeclared types.
        assert!(case(json!({"r": {"type": "object", "x-mcp-header": "R"}})).is_err());
        assert!(case(json!({"r": {"x-mcp-header": "R"}})).is_err());
        // Empty and non-token values.
        assert!(case(json!({"r": {"type": "string", "x-mcp-header": ""}})).is_err());
        assert!(case(json!({"r": {"type": "string", "x-mcp-header": "Bad Name"}})).is_err());
        assert!(case(json!({"r": {"type": "string", "x-mcp-header": 7}})).is_err());
        // Case-insensitive duplicates.
        assert!(case(json!({
            "a": {"type": "string", "x-mcp-header": "Region"},
            "b": {"type": "string", "x-mcp-header": "REGION"},
        }))
        .is_err());
        // No annotations at all is fine and binds nothing.
        assert_eq!(
            case(json!({"a": {"type": "string"}})).expect("no annotations"),
            Vec::new()
        );
    }

    #[test]
    fn task_snapshot_terminal_shapes() {
        let snap = parse_task_snapshot(&json!({
            "taskId": "t-9",
            "status": "completed",
            "result": {"content": [{"type": "text", "text": "done"}]},
        }))
        .expect("snapshot");
        assert_eq!(snap.status, "completed");
        assert_eq!(snap.result.unwrap()["content"][0]["text"], "done");

        let snap = parse_task_snapshot(&json!({
            "task": {"taskId": "t-10", "status": "input_required",
                     "inputRequests": {"a": {"method": "elicitation/create"}},
                     "requestState": "st"},
        }))
        .expect("snapshot");
        assert_eq!(snap.status, "input_required");
        assert!(snap.input_requests.is_some());
        assert_eq!(snap.request_state, Some(json!("st")));
    }
}
