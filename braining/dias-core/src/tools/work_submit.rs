//! `work_submit` — the structured submission channel of a work
//! contract (see `crate::server::work_contract`).
//!
//! When a bot receives a DM assignment WITH a contract, its turn
//! runs inside an [`ActiveWork`] scope the DM executor installed.
//! The recipient finishes by calling this tool with its status,
//! the contract's result fields, and evidence pointers. The
//! executor reads the recorded submission when the turn ends and
//! runs the deterministic gate over it: declared conditions are
//! measured by the core (files, command exit codes, field
//! presence) — the submission's claims are never the measurement.
//!
//! Outside a contracted turn the tool refuses, exactly like
//! `dm_bot` outside a bot turn: there is nothing to submit to.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde_json::Value;

use super::{req_str, schema_of, Tool, ToolError};
use crate::server::work_contract::{WorkSubmission, ACTIVE_WORK};

pub struct WorkSubmit;

#[async_trait]
impl Tool for WorkSubmit {
    fn name(&self) -> &str {
        "work_submit"
    }

    fn description(&self) -> &str {
        "Submit the result of a WORK CONTRACT assignment (a bot-to-bot DM that arrived with a \
         contract block). Call this as your FINAL action of the assignment turn: status \"done\" \
         with every result field the contract names and one evidence pointer per done-when \
         condition, or status \"cannot_complete\" with the honest reason in the note. \
         The core verifies your submission BY MACHINE when your turn ends — files are checked \
         on disk, check commands are re-run, fields are read from this submission. A free-text \
         reply is NOT a submission and fails the gate. Only works inside a contracted \
         assignment turn."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "status",
                    "string",
                    "\"done\" when every done-when condition holds, or \"cannot_complete\" when the work genuinely cannot be finished",
                ),
                (
                    "result",
                    "object",
                    "The contract's result fields as an object: one entry per field named in the contract's result schema",
                ),
                (
                    "evidence",
                    "array",
                    "One evidence pointer per done-when condition (file path, command output, or result reference)",
                ),
                (
                    "note",
                    "string",
                    "Optional note — for \"cannot_complete\", the honest reason (required in spirit: an unexplained cannot_complete escalates as-is)",
                ),
            ],
            &["status"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let status = req_str(&args, "status")?;
        if status != "done" && status != "cannot_complete" {
            return Err(ToolError::InvalidArgs(format!(
                "status must be \"done\" or \"cannot_complete\", got \"{status}\""
            )));
        }
        let result: BTreeMap<String, Value> = match args.get("result") {
            None | Some(Value::Null) => BTreeMap::new(),
            Some(Value::Object(map)) => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            Some(_) => {
                return Err(ToolError::InvalidArgs(
                    "result must be an object with one entry per contract result field"
                        .to_string(),
                ))
            }
        };
        let evidence: Vec<String> = match args.get("evidence") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect(),
            Some(_) => {
                return Err(ToolError::InvalidArgs(
                    "evidence must be an array of pointer strings".to_string(),
                ))
            }
        };
        let note = args
            .get("note")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let submission = WorkSubmission {
            status: status.to_string(),
            result,
            evidence,
            note,
        };
        // Last call wins inside one turn: a bot that notices a
        // mistake mid-turn may correct its submission before the
        // turn ends; the gate measures the final one.
        let recorded = ACTIVE_WORK
            .try_with(|active| {
                if let Ok(mut slot) = active.slot.lock() {
                    *slot = Some(submission);
                }
            })
            .is_ok();
        if !recorded {
            return Err(ToolError::InvalidArgs(
                "work_submit is only available inside a contracted bot-to-bot assignment — \
                 this turn has no active work contract."
                    .to_string(),
            ));
        }
        Ok(serde_json::json!({
            "ok": true,
            "recorded": true,
            "note": "Submission recorded. Machine verification runs when your turn ends: \
                     declared conditions are measured by the core, not taken from this \
                     submission. If verification fails you will get the exact gap list \
                     back for a repair turn.",
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::work_contract::ActiveWork;
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn refuses_outside_a_contracted_turn() {
        let err = WorkSubmit
            .execute(serde_json::json!({"status": "done"}))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("no active work contract"),
            "err: {err}"
        );
    }

    #[tokio::test]
    async fn records_into_the_active_slot() {
        let slot = Arc::new(Mutex::new(None));
        let active = ActiveWork {
            contract_id: "wc_test".to_string(),
            slot: slot.clone(),
        };
        let out = ACTIVE_WORK
            .scope(active, async {
                WorkSubmit
                    .execute(serde_json::json!({
                        "status": "done",
                        "result": {"summary": "wrote it"},
                        "evidence": ["proof.txt"],
                    }))
                    .await
            })
            .await
            .unwrap();
        assert_eq!(out["recorded"], serde_json::json!(true));
        let stored = slot.lock().unwrap().clone().unwrap();
        assert_eq!(stored.status, "done");
        assert_eq!(
            stored.result.get("summary"),
            Some(&serde_json::json!("wrote it"))
        );
        assert_eq!(stored.evidence, vec!["proof.txt".to_string()]);
    }

    #[tokio::test]
    async fn rejects_bad_status_and_bad_result_shape() {
        let slot = Arc::new(Mutex::new(None));
        let active = ActiveWork {
            contract_id: "wc_test".to_string(),
            slot,
        };
        let (bad_status, bad_result) = ACTIVE_WORK
            .scope(active, async {
                let a = WorkSubmit
                    .execute(serde_json::json!({"status": "mostly done"}))
                    .await;
                let b = WorkSubmit
                    .execute(serde_json::json!({"status": "done", "result": "text"}))
                    .await;
                (a, b)
            })
            .await;
        assert!(bad_status.is_err());
        assert!(bad_result.is_err());
    }
}
