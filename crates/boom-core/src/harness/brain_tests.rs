use super::*;
use async_trait::async_trait;
use crate::harness::types::{LlmResponse, Message, ToolSchema, Usage};
use serde_json::json;
use std::collections::VecDeque;
use std::sync::Mutex;

// -- fakes ----------------------------------------------------------

/// A fake ReActLoop-in-a-box: the factory ignores LoopSpec details and
/// hands out loops whose scripted LLM replies drive the turn.
struct ScriptLlm {
    replies: Mutex<VecDeque<LlmResponse>>,
    seen_system: Mutex<Vec<Option<String>>>,
}

#[async_trait]
impl crate::harness::types::LlmClient for ScriptLlm {
    async fn complete(&self, _m: &[Message]) -> Result<String, AgentError> {
        Ok(String::new())
    }
    async fn complete_with_tools(
        &self,
        messages: &[Message],
        _t: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        let sys = messages
            .iter()
            .find(|m| m.role == "system")
            .map(|m| m.content.clone());
        self.seen_system.lock().unwrap().push(sys);
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| AgentError::Llm("script exhausted".into()))
    }
}

struct NoopTools;
#[async_trait]
impl crate::harness::types::ToolExecutor for NoopTools {
    async fn execute(
        &self,
        call: &crate::harness::types::ToolCall,
    ) -> Result<crate::harness::types::ToolResult, AgentError> {
        Ok(crate::harness::types::ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            output: "noop".into(),
            is_error: false,
        })
    }
}

fn answer(text: &str) -> LlmResponse {
    LlmResponse {
        content: text.into(),
        thought: None,
        tool_calls: vec![],
        usage: Some(Usage { input_tokens: 1, output_tokens: 1 }),
        finish_reason: "stop".into(),
    }
}

fn brain_with(replies: Vec<LlmResponse>) -> (Brain, Arc<ScriptLlm>) {
    let llm = Arc::new(ScriptLlm {
        replies: Mutex::new(replies.into()),
        seen_system: Mutex::new(Vec::new()),
    });
    let llm2 = llm.clone();
    let factory: Arc<dyn Fn(&LoopSpec) -> ReActLoop + Send + Sync> =
        Arc::new(move |spec: &LoopSpec| {
            let cfg = crate::harness::HarnessConfig {
                system_prompt: spec.system_prompt.clone(),
                session_id: spec.session_id.clone(),
                ..Default::default()
            };
            ReActLoop::new(llm2.clone(), Arc::new(NoopTools), cfg, vec![])
        });
    (Brain::new(factory), llm)
}

fn default_opts() -> RunOptions {
    RunOptions { strategy: "auto".into(), ..Default::default() }
}

// -- router -----------------------------------------------------------

#[test]
fn explicit_strategy_wins() {
    assert_eq!(Brain::choose_strategy("anything", "dag").0, BrainStrategy::Dag);
    assert_eq!(Brain::choose_strategy("anything", "MASS").0, BrainStrategy::Mass);
    let (s, note) = Brain::choose_strategy("anything", "bogus");
    assert_eq!(s, BrainStrategy::React);
    assert!(note.unwrap().contains("unknown strategy"));
}

#[test]
fn auto_routes_dependency_hints_to_dag() {
    assert_eq!(Brain::choose_strategy("làm bước 1 rồi bước 2", "auto").0, BrainStrategy::Dag);
    assert_eq!(Brain::choose_strategy("first do this, then that", "auto").0, BrainStrategy::Dag);
    assert_eq!(Brain::choose_strategy("step 1 then step 2", "auto").0, BrainStrategy::Dag);
}

#[test]
fn auto_routes_lists_to_mass() {
    assert_eq!(
        Brain::choose_strategy("compare:\n1. speed\n2. price\n3. quality", "auto").0,
        BrainStrategy::Mass
    );
    assert_eq!(
        Brain::choose_strategy("- fast\n- cheap", "auto").0,
        BrainStrategy::Mass
    );
}

#[test]
fn auto_defaults_to_react() {
    assert_eq!(Brain::choose_strategy("what is the weather?", "auto").0, BrainStrategy::React);
}

#[test]
fn no_false_positive_on_then_inside_word() {
    // "strengthen" contains "then" but not as a word.
    assert_eq!(Brain::choose_strategy("strengthen the code", "auto").0, BrainStrategy::React);
}

// -- run_react ----------------------------------------------------------

#[tokio::test]
async fn run_react_returns_answer() {
    let (brain, _) = brain_with(vec![answer("hello from react")]);
    let r = brain.run("hi", default_opts()).await;
    assert_eq!(r.strategy, "react");
    assert_eq!(r.text, "hello from react");
    assert!(r.errors.is_empty());
}

// -- parse_plan ----------------------------------------------------------

#[test]
fn parse_plan_builds_nodes_with_deps() {
    let nodes = parse_plan(
        "1. Read the code\n2. Analyse the results (waits for 1)\n3. Write the fix (depends on 1, 2)",
    )
    .unwrap();
    assert_eq!(nodes.len(), 3);
    assert_eq!(nodes[0].dependencies, Vec::<String>::new());
    assert_eq!(nodes[1].dependencies, vec!["1"]);
    assert_eq!(nodes[2].dependencies, vec!["1", "2"]);
    assert_eq!(nodes[1].name, "Analyse the results");
}

#[test]
fn parse_plan_rejects_empty_and_bad_deps() {
    assert!(parse_plan("no numbered lines here").is_err());
    assert!(parse_plan("1. Do x (depends on 9)").is_err());
    assert!(parse_plan("1. Do x\n1. Do y").is_err());
}

// -- run_dag ---------------------------------------------------------------

#[tokio::test]
async fn run_dag_executes_nodes_in_order() {
    // planner answer + one answer per node (single-node plans use the
    // same factory; node ids become sub-sessions).
    let (brain, _) = brain_with(vec![
        answer("1. First thing\n2. Second thing (waits for 1)"),
        answer("node1 done"),
        answer("node2 done"),
    ]);
    let r = brain
        .run("do two things in order", RunOptions { strategy: "dag".into(), ..Default::default() })
        .await;
    assert_eq!(r.strategy, "dag");
    // Synthesis covers terminal nodes only (node 1 is depended upon);
    // both nodes' outputs are still recorded individually.
    assert_eq!(r.text, "[2] node2 done", "got: {}", r.text);
    assert_eq!(r.node_outputs["1"], json!("node1 done"));
    assert_eq!(r.node_outputs["2"], json!("node2 done"));
}

#[tokio::test]
async fn run_dag_falls_back_on_unparseable_plan() {
    let (brain, _) = brain_with(vec![
        answer("this is not a numbered list at all"),
        answer("fallback answer"),
    ]);
    let r = brain
        .run("do it", RunOptions { strategy: "dag".into(), ..Default::default() })
        .await;
    assert_eq!(r.strategy, "react");
    assert_eq!(r.text, "fallback answer");
    assert!(r.errors["fallback"].contains("unparseable"));
}

// -- run_mass ----------------------------------------------------------------

#[tokio::test]
async fn run_mass_fans_out_to_all_roles() {
    let replies: Vec<LlmResponse> = (0..6).map(|i| answer(&format!("out {i}"))).collect();
    let (brain, llm) = brain_with(replies);
    let r = brain
        .run(
            "compare:\n- a\n- b",
            RunOptions { strategy: "mass".into(), ..Default::default() },
        )
        .await;
    assert_eq!(r.strategy, "mass");
    assert_eq!(r.agent_outputs.len(), 6);
    assert!(r.text.contains("[coder]"));
    assert!(r.text.contains("[validator]"));
    // each specialist got its role system prompt
    let systems = llm.seen_system.lock().unwrap();
    assert!(systems.iter().any(|s| s.as_deref().unwrap_or("").contains("You are a coder")));
}

#[tokio::test]
async fn run_mass_reports_unknown_roles() {
    let (brain, _) = brain_with(vec![answer("x")]);
    let r = brain
        .run(
            "x",
            RunOptions {
                strategy: "mass".into(),
                roles: Some(vec!["coder".into(), "nope".into()]),
                ..Default::default()
            },
        )
        .await;
    assert!(r.errors.contains_key("role:nope"));
    assert!(r.agent_outputs.contains_key("coder"));
}

// -- roles ---------------------------------------------------------------------

#[test]
fn roles_lookup_is_case_insensitive() {
    assert_eq!(get_role("CODER").unwrap().name, "coder");
    assert_eq!(get_role("  validator ").unwrap().name, "validator");
    assert!(get_role("ghost").is_none());
    assert_eq!(list_roles().len(), 6);
}

// -- heuristic planner ------------------------------------------------------------

#[test]
fn heuristic_plan_test_intent_runs_command_verbatim() {
    let tools = ["shell_run".to_string(), "read_file".to_string()];
    let steps = plan_heuristic("chạy pytest -x tests/test_a.py", &tools);
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].tool, "shell_run");
    assert_eq!(steps[0].args["command"], json!("pytest -x tests/test_a.py"));
}

#[test]
fn heuristic_plan_fix_intent_reads_file_first() {
    let tools = ["read_file".to_string(), "shell_run".to_string()];
    let steps = plan_heuristic("fix bug in agent/src/loop.py", &tools);
    assert!(!steps.is_empty());
    assert_eq!(steps[0].tool, "read_file");
    assert_eq!(steps[0].args["path"], json!("agent/src/loop.py"));
}

#[test]
fn heuristic_plan_returns_empty_without_usable_tools() {
    let tools = ["unrelated_tool".to_string()];
    assert!(plan_heuristic("do something", &tools).is_empty());
    assert!(plan_heuristic("", &["shell_run".to_string()]).is_empty());
}

#[test]
fn parse_plan_json_filters_unknown_tools() {
    let tools = ["read_file".to_string()];
    let steps = parse_plan_json(
        r#"[{"tool": "read_file", "args": {"path": "x"}, "desc": "read"}, {"tool": "ghost", "args": {}, "desc": "nope"}]"#,
        &tools,
    );
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].tool, "read_file");
}

#[test]
fn extract_files_finds_paths() {
    let files = extract_files("fix bug in agent/src/loop.py and README.md");
    assert!(files.contains(&"agent/src/loop.py".to_string()));
    assert!(files.contains(&"README.md".to_string()));
}

#[test]
fn is_explicit_test_cmd_distinguishes_prose() {
    assert!(is_explicit_test_cmd("pytest -x"));
    assert!(is_explicit_test_cmd("pytest tests/a.py"));
    assert!(!is_explicit_test_cmd("pytest cho module x"));
    assert!(!is_explicit_test_cmd("hãy test giúp anh"));
}