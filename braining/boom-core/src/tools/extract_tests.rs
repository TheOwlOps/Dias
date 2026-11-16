use super::*;
use serde_json::json;
use std::sync::Mutex;

/// A caller that replays scripted answers and records its prompts.
struct ScriptedCaller {
    answers: Mutex<Vec<Result<String, ToolError>>>,
    prompts: Mutex<Vec<String>>,
}

impl ScriptedCaller {
    fn new(answers: Vec<Result<String, ToolError>>) -> Self {
        Self {
            answers: Mutex::new(answers),
            prompts: Mutex::new(Vec::new()),
        }
    }
    fn calls(&self) -> usize {
        self.prompts.lock().unwrap().len()
    }
}

#[async_trait]
impl ExtractionCaller for ScriptedCaller {
    async fn complete(&self, _system: &str, user: &str) -> Result<String, ToolError> {
        self.prompts.lock().unwrap().push(user.to_string());
        let mut answers = self.answers.lock().unwrap();
        if answers.is_empty() {
            return Err(ToolError::Other("script exhausted".to_string()));
        }
        answers.remove(0)
    }
    fn model_label(&self) -> String {
        "scripted/test-model".to_string()
    }
}

const SCHEMA: &str = r#"{"type":"object","properties":{
    "title":{"type":"string"},
    "price":{"type":"number","minimum":0}
},"required":["title","price"],"additionalProperties":false}"#;

fn schema() -> Value {
    serde_json::from_str(SCHEMA).unwrap()
}

#[tokio::test]
async fn valid_first_answer_passes_in_one_attempt() {
    let caller = ScriptedCaller::new(vec![Ok(r#"{"title":"Widget","price":9.5}"#.to_string())]);
    let out = extract_json("https://x.example/p", "page body", &schema(), &caller)
        .await
        .unwrap();
    assert_eq!(out.attempts, 1);
    assert_eq!(out.model, "scripted/test-model");
    assert_eq!(out.data["title"], "Widget");
    assert_eq!(out.data["price"], 9.5);
    assert!(!out.input_truncated);
    assert_eq!(caller.calls(), 1);
}

#[tokio::test]
async fn invalid_first_answer_is_repaired_once() {
    let caller = ScriptedCaller::new(vec![
        // Missing required `price` → validation failure → repair.
        Ok(r#"{"title":"Widget"}"#.to_string()),
        Ok(r#"{"title":"Widget","price":3}"#.to_string()),
    ]);
    let out = extract_json("https://x.example/p", "page body", &schema(), &caller)
        .await
        .unwrap();
    assert_eq!(out.attempts, 2);
    assert_eq!(out.data["price"], 3);
    // The repair prompt quotes the problem back to the model.
    let prompts = caller.prompts.lock().unwrap();
    assert!(prompts[1].contains("missing required property 'price'"), "prompt: {}", prompts[1]);
}

#[tokio::test]
async fn unparseable_first_answer_also_earns_the_repair() {
    let caller = ScriptedCaller::new(vec![
        Ok("Sure! Here is the data you wanted:".to_string()),
        Ok(r#"{"title":"Widget","price":1}"#.to_string()),
    ]);
    let out = extract_json("https://x.example/p", "page body", &schema(), &caller)
        .await
        .unwrap();
    assert_eq!(out.attempts, 2);
}

#[tokio::test]
async fn still_invalid_after_repair_is_an_honest_error() {
    let caller = ScriptedCaller::new(vec![
        Ok(r#"{"title":"Widget","price":-2}"#.to_string()),
        Ok(r#"{"title":"Widget","price":-1}"#.to_string()),
    ]);
    let err = extract_json("https://x.example/p", "page body", &schema(), &caller)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("did not validate"), "err: {err}");
    assert!(err.to_string().contains("below the minimum"), "err: {err}");
    assert_eq!(caller.calls(), 2, "exactly one repair retry, never a loop");
}

#[tokio::test]
async fn transport_failure_propagates_without_repair() {
    let caller = ScriptedCaller::new(vec![Err(ToolError::Other("provider down".to_string()))]);
    let err = extract_json("https://x.example/p", "page body", &schema(), &caller)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("provider down"), "err: {err}");
    assert_eq!(caller.calls(), 1);
}

#[tokio::test]
async fn oversized_schema_is_rejected_before_any_call() {
    let caller = ScriptedCaller::new(vec![]);
    let big = json!({"type": "string", "description": "x".repeat(MAX_EXTRACTION_INPUT_CHARS)});
    let err = extract_json("https://x.example/p", "page body", &big, &caller)
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "err: {err}");
    assert_eq!(caller.calls(), 0);
}

#[tokio::test]
async fn long_content_is_capped_and_disclosed() {
    let caller = ScriptedCaller::new(vec![Ok(r#"{"title":"Widget","price":1}"#.to_string())]);
    let content = "x".repeat(MAX_EXTRACTION_INPUT_CHARS + 500);
    let out = extract_json("https://x.example/p", &content, &schema(), &caller)
        .await
        .unwrap();
    assert!(out.input_truncated);
}

#[test]
fn parse_model_json_shapes() {
    assert_eq!(parse_model_json(r#"{"a":1}"#).unwrap(), json!({"a": 1}));
    assert_eq!(
        parse_model_json("```json\n{\"a\":1}\n```").unwrap(),
        json!({"a": 1})
    );
    assert_eq!(
        parse_model_json("Here you go: {\"a\":1} — done").unwrap(),
        json!({"a": 1})
    );
    assert_eq!(parse_model_json("[1, 2, 3]").unwrap(), json!([1, 2, 3]));
    assert!(parse_model_json("no json here").is_err());
    assert!(parse_model_json("").is_err());
}
