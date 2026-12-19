use super::*;

/// Turn a registry dispatch result into model-facing text. String results
/// are used verbatim; anything else is compact JSON. `null` becomes empty.
fn stringify_output(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        _ => serde_json::to_string(v).unwrap_or_default(),
    }
}

/// True when the dispatch result is the registry's error envelope
/// (`{"error": ...}`) — i.e. an unknown tool or a tool-level failure.
fn is_error_envelope(v: &Value) -> bool {
    matches!(
        v,
        Value::Object(map) if map.get("error").is_some_and(|e| !e.is_null())
    )
}

/// Extract the message from an error envelope, for `Err` paths.
fn envelope_message(v: &Value) -> String {
    match v {
        Value::Object(map) => map
            .get("error")
            .map(stringify_output)
            .unwrap_or_else(|| "tool failed".to_string()),
        _ => stringify_output(v),
    }
}

/// Adapts the core [`tools::ToolRegistry`] to the harness's
/// [`htypes::ToolExecutor`] seam, so [`ReActLoop`][crate::harness::react::ReActLoop]
/// can drive the real built-in tools.
///
/// Tool-level failures (including unknown tools) are returned as
/// [`htypes::ToolResult`] with `is_error: true` — the harness contract
/// reserves `Err` for the executor itself breaking, which a pure in-memory
/// dispatch cannot do.
#[derive(Clone)]
pub struct RegistryToolExecutor {
    registry: Arc<tools::ToolRegistry>,
    /// Tools this turn must not run even if called (per-turn routing
    /// gates, e.g. `deep_research` on a quick-lookup turn). A blocked
    /// call returns an error envelope steering the model to the allowed
    /// alternative instead of executing.
    blocked: Vec<String>,
}

impl RegistryToolExecutor {
    pub fn new(registry: Arc<tools::ToolRegistry>) -> Self {
        Self {
            registry,
            blocked: Vec::new(),
        }
    }

    pub fn with_blocked(mut self, blocked: Vec<String>) -> Self {
        self.blocked = blocked;
        self
    }
}

#[async_trait]
impl htypes::ToolExecutor for RegistryToolExecutor {
    async fn execute(&self, call: &htypes::ToolCall) -> Result<htypes::ToolResult, htypes::AgentError> {
        if self.blocked.iter().any(|b| b == &call.name) {
            let out = serde_json::json!({
                "error": format!(
                    "'{}' is disabled for this turn by the search router (quick lookup). Use web_search / web_fetch instead.",
                    call.name
                )
            });
            return Ok(htypes::ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                output: stringify_output(&out),
                is_error: true,
            });
        }
        let out = self
            .registry
            .dispatch(&call.name, call.arguments.clone())
            .await;
        Ok(htypes::ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            output: stringify_output(&out),
            is_error: is_error_envelope(&out),
        })
    }
}

// ---------------------------------------------------------------------------
// 3. tools::ToolRegistry -> server::state::ToolRegistry
// ---------------------------------------------------------------------------

/// Adapts the core [`tools::ToolRegistry`] to the server's
/// [`sstate::ToolRegistry`] trait, so `/api/tools` and `/api/tools/run`
/// expose the real built-in tools instead of the empty default.
///
/// The `group` in [`sstate::ToolInfo`] is the toolset name the tool was
/// registered under (`"file"`, `"terminal"`, `"web"`, `"data"`, `"system"`,
/// or `""` for ad-hoc registrations).
#[derive(Clone)]
pub struct ServerToolRegistry {
    registry: Arc<tools::ToolRegistry>,
    /// tool name -> toolset name, resolved once at construction.
    groups: Arc<std::collections::HashMap<String, String>>,
}

impl ServerToolRegistry {
    pub fn new(registry: Arc<tools::ToolRegistry>) -> Self {
        let mut groups = std::collections::HashMap::new();
        for toolset in registry.toolset_names() {
            for name in registry.tools_in_toolset(&toolset) {
                groups.entry(name).or_insert(toolset.clone());
            }
        }
        Self {
            registry,
            groups: Arc::new(groups),
        }
    }

    /// The underlying core registry.
    pub fn inner(&self) -> &tools::ToolRegistry {
        &self.registry
    }
}

impl sstate::ToolRegistry for ServerToolRegistry {
    fn list_tools(&self) -> Vec<sstate::ToolInfo> {
        self.registry
            .tool_names()
            .into_iter()
            .filter_map(|name| {
                let tool = self.registry.get(&name)?;
                Some(sstate::ToolInfo {
                    group: self.groups.get(&name).cloned().unwrap_or_default(),
                    name,
                    description: tool.description().to_string(),
                })
            })
            .collect()
    }

    fn run_tool(
        &self,
        name: &str,
        args: &Map<String, Value>,
    ) -> sstate::BoxFuture<'_, Result<String, String>> {
        let registry = self.registry.clone();
        let name = name.to_string();
        let args = Value::Object(args.clone());
        Box::pin(async move {
            let out = registry.dispatch(&name, args).await;
            if is_error_envelope(&out) {
                Err(envelope_message(&out))
            } else {
                Ok(stringify_output(&out))
            }
        })
    }
}

// ---------------------------------------------------------------------------
// 4. WiredHarness: server::state::Harness over the real loop + tools
// ---------------------------------------------------------------------------

/// Build the tool schemas for one turn, honoring the bot's tool filter
/// ([`sstate::BotTools`]) — the server-side equivalent of Python's
/// `_resolve_bot_context` tool pruning.
/// Check that a tool's parameters schema is valid JSON Schema for LLM APIs.
/// Returns `true` when the schema has `"type": "object"` and all properties
/// use valid JSON Schema types. Invalid schemas cause 400 errors from
/// providers (e.g. "Invalid value at 'request.tools[N].parameters'").
pub(super) fn is_valid_tool_schema(schema: &serde_json::Value) -> bool {
    const VALID_TYPES: &[&str] = &[
        "string", "number", "integer", "boolean", "array", "object", "null",
    ];
    let obj = match schema.as_object() {
        Some(o) => o,
        None => return false,
    };
    if obj.get("type").and_then(|v| v.as_str()) != Some("object") {
        return false;
    }
    let props = match obj.get("properties") {
        Some(p) => match p.as_object() {
            Some(m) => m,
            None => return false,
        },
        None => return false,
    };
    for (_pname, pspec) in props {
        let pobj = match pspec.as_object() {
            Some(o) => o,
            None => return false,
        };
        match pobj.get("type").and_then(|v| v.as_str()) {
            Some(t) if VALID_TYPES.contains(&t) => {}
            _ => return false,
        }
    }
    true
}

pub(crate) fn schemas_for_registry(
    registry: &tools::ToolRegistry,
    filter: &sstate::BotTools,
) -> Vec<htypes::ToolSchema> {
    schemas_for_names(registry, filter, registry.tool_names().into_iter())
}

fn schemas_for_names(
    registry: &tools::ToolRegistry,
    filter: &sstate::BotTools,
    names: impl Iterator<Item = String>,
) -> Vec<htypes::ToolSchema> {
    names
        .filter_map(|name| {
            if !filter.allows(&name) {
                return None;
            }
            let tool = registry.get(&name)?;
            let parameters = tool.schema();
            // Defense in depth: never send an invalid schema to the LLM —
            // one bad tool breaks the entire request (HTTP 400).
            if !is_valid_tool_schema(&parameters) {
                eprintln!(
                    "[dias-core] WARNING: tool '{name}' has an invalid parameters schema, skipping it for this turn"
                );
                return None;
            }
            Some(htypes::ToolSchema {
                name,
                description: tool.description().to_string(),
                parameters,
            })
        })
        .collect()
}

/// A fixed, scoped panel bypasses the full catalog index and session discoveries.
pub(super) fn skydive_schemas(
    registry: &tools::ToolRegistry,
    filter: &sstate::BotTools,
    teach: bool,
) -> Vec<htypes::ToolSchema> {
    const PANEL: &[&str] = &[
        "desktop_ui_tree", "desktop_windows", "desktop_click_element",
        "desktop_type", "desktop_drag", "desktop_clipboard",
    ];
    let names = if teach { &PANEL[..2] } else { PANEL };
    schemas_for_names(registry, filter, names.iter().map(|s| s.to_string()))
}

pub(super) fn turn_seed_names(discovered: Vec<String>, computer_signal: bool) -> Vec<String> {
    if !computer_signal {
        return discovered;
    }
    let mut names = discovered;
    for name in crate::tools::browser::BROWSER_TOOL_NAMES {
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names
}
