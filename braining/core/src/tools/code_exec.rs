//! `code_exec` — Sandboxed Code Interpreter for data analysis, math,
//! charting, and quick scripting inside the calling bot's workspace jail.
//!
//! Supports `python`, `javascript` (Node), and `shell` (PowerShell on
//! Windows / `sh` on Unix). Automatically snapshots workspace files
//! before and after execution so charts (`.png`, `.svg`, `.html`) or
//! tables (`.csv`, `.json`, `.xlsx`, `.pdf`) produced by the script are
//! surfaced immediately in `artifacts`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::process::Command;

use super::fs::resolve_safe;
use super::{hide_console_window, now_millis, opt_str, opt_u64, req_str, which_in_path, Tool, ToolError};

const MAX_OUTPUT_CHARS: usize = 20_000;
const MAX_CODE_CHARS: usize = 100_000;

fn snapshot_workspace_files(root: &Path) -> HashMap<PathBuf, (u64, u128)> {
    let mut map = HashMap::new();
    fn walk(dir: &Path, root: &Path, depth: usize, out: &mut HashMap<PathBuf, (u64, u128)>) {
        if depth > 3 || out.len() > 500 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with('.') || n == "_code_exec" || n == "node_modules")
                .unwrap_or(false)
            {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if meta.is_dir() {
                    walk(&p, root, depth + 1, out);
                } else if meta.is_file() {
                    let mtime = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_millis())
                        .unwrap_or(0);
                    if let Ok(rel) = p.strip_prefix(root) {
                        out.insert(rel.to_path_buf(), (meta.len(), mtime));
                    }
                }
            }
        }
    }
    walk(root, root, 0, &mut map);
    map
}

fn resolve_runtime(language: &str) -> Result<(String, Vec<String>, &'static str), ToolError> {
    match language {
        "python" | "py" => {
            #[cfg(windows)]
            let bin = if which_in_path("python") {
                "python".to_string()
            } else {
                "py".to_string()
            };
            #[cfg(not(windows))]
            let bin = if which_in_path("python3") {
                "python3".to_string()
            } else {
                "python".to_string()
            };
            Ok((bin, Vec::new(), "py"))
        }
        "javascript" | "js" | "node" => {
            let bin = dias_mcp::node_runtime::node_exe_path()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| "node".to_string());
            Ok((bin, Vec::new(), "mjs"))
        }
        "shell" | "powershell" | "bash" | "sh" => {
            #[cfg(windows)]
            {
                Ok((
                    "powershell".to_string(),
                    vec![
                        "-NoProfile".into(),
                        "-NonInteractive".into(),
                        "-ExecutionPolicy".into(),
                        "Bypass".into(),
                        "-File".into(),
                    ],
                    "ps1",
                ))
            }
            #[cfg(not(windows))]
            {
                Ok(("sh".to_string(), Vec::new(), "sh"))
            }
        }
        other => Err(ToolError::InvalidArgs(format!(
            "unsupported language '{other}' (use 'python', 'javascript', or 'shell')"
        ))),
    }
}

fn docker_host_path(path: &Path) -> String {
    let s = path.display().to_string();
    #[cfg(windows)]
    {
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return stripped.to_string();
        }
    }
    s
}

pub struct CodeExec;

#[async_trait]
impl Tool for CodeExec {
    fn name(&self) -> &str {
        "code_exec"
    }

    fn description(&self) -> &str {
        "Run a self-contained `python`, `javascript` (Node), or `shell` code snippet inside the \
         bot's sandboxed workspace and return structured `stdout`, `stderr`, `exit_code`, \
         `duration_ms`, plus any newly created or modified workspace `artifacts` (charts, CSVs, \
         JSON, HTML, PDFs). Ideal for data analysis, math verification, chart generation, and \
         batch transforms."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "language": {
                    "type": "string",
                    "enum": ["python", "javascript", "shell"],
                    "description": "Runtime language (default 'python')."
                },
                "code": {
                    "type": "string",
                    "description": "Source code to execute in the bot workspace."
                },
                "timeout_secs": {
                    "type": "integer",
                    "description": "Execution timeout in seconds (default 30, max 120)."
                },
                "sandbox": {
                    "type": "string",
                    "enum": ["host", "docker", "auto"],
                    "description": "Isolation mode: 'host' (default workspace jail), 'docker' (isolated container with external internet enabled by default), or 'auto' (use Docker when available, else host jail)."
                },
                "network": {
                    "type": "boolean",
                    "description": "Allow outbound internet access when sandbox runs in Docker (default true; set false for strict --network=none isolation)."
                }
            },
            "required": ["code"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let language = opt_str(&args, "language", "python").trim().to_lowercase();
        let code = req_str(&args, "code")?;
        if code.trim().is_empty() || code.len() > MAX_CODE_CHARS {
            return Err(ToolError::InvalidArgs(format!(
                "code must be 1..={MAX_CODE_CHARS} bytes"
            )));
        }
        let timeout_secs = opt_u64(&args, "timeout_secs", 30).clamp(1, 120);
        let sandbox_req = opt_str(&args, "sandbox", "host").trim().to_lowercase();
        let allow_network = args
            .get("network")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let (bin, prefix_args, ext) = resolve_runtime(&language)?;

        // Always execute inside the bot's jailed workspace root.
        let workspace_root = resolve_safe(".")?;
        let scratch_dir = workspace_root.join("_code_exec");
        std::fs::create_dir_all(&scratch_dir)?;
        let script_name = format!("run_{}_{}.{ext}", now_millis(), std::process::id());
        let script_path = scratch_dir.join(&script_name);
        std::fs::write(&script_path, &code)?;

        let docker_available = if sandbox_req == "docker" || sandbox_req == "auto" {
            which_in_path("docker")
        } else {
            false
        };
        if sandbox_req == "docker" && !docker_available {
            let _ = std::fs::remove_file(&script_path);
            return Err(ToolError::Other(
                "sandbox='docker' requested, but `docker` CLI is not installed on PATH".into(),
            ));
        }
        let use_docker = docker_available && matches!(language.as_str(), "python" | "py" | "javascript" | "js" | "node" | "shell" | "bash" | "sh");

        let before = snapshot_workspace_files(&workspace_root);
        let started = Instant::now();

        let mut cmd = if use_docker {
            let (image, inner_bin) = match language.as_str() {
                "python" | "py" => ("python:3.12-slim", "python3"),
                "javascript" | "js" | "node" => ("node:22-slim", "node"),
                _ => ("alpine:3.20", "sh"),
            };
            let mount = format!("{}:/work", docker_host_path(&workspace_root));
            let mut c = Command::new("docker");
            hide_console_window(&mut c);
            c.args(["run", "--rm"]);
            if !allow_network {
                c.arg("--network=none");
            }
            c.args([
                "--memory=512m",
                "--cpus=1",
                "--pids-limit=64",
                "-v",
                &mount,
                "-w",
                "/work",
                image,
                inner_bin,
                &format!("_code_exec/{script_name}"),
            ]);
            c
        } else {
            let mut c = Command::new(&bin);
            hide_console_window(&mut c);
            c.current_dir(&workspace_root);
            for a in &prefix_args {
                c.arg(a);
            }
            c.arg(&script_path);
            c.env("MPLBACKEND", "Agg");
            c.env("PYTHONIOENCODING", "utf-8");
            c
        };

        let run_result = tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output()).await;
        let duration_ms = started.elapsed().as_millis() as u64;
        let _ = std::fs::remove_file(&script_path);

        let output = match run_result {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => {
                return Err(ToolError::Other(format!(
                    "failed to spawn runtime '{}' for {language}: {e}",
                    if use_docker { "docker" } else { &bin }
                )));
            }
            Err(_) => {
                return Err(ToolError::Timeout(timeout_secs));
            }
        };

        let after = snapshot_workspace_files(&workspace_root);
        let mut artifacts: Vec<Value> = Vec::new();
        for (rel, (size, mtime)) in &after {
            let changed = match before.get(rel) {
                None => true,
                Some((old_sz, old_mt)) => old_sz != size || old_mt != mtime,
            };
            if changed {
                artifacts.push(json!({
                    "path": rel.to_string_lossy().replace('\\', "/"),
                    "bytes": size,
                }));
            }
        }
        artifacts.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));

        let shield = crate::security::secret_shield::shield();
        let raw_stdout = String::from_utf8_lossy(&output.stdout);
        let raw_stderr = String::from_utf8_lossy(&output.stderr);
        let (stdout, _) = shield.redact(&raw_stdout.chars().take(MAX_OUTPUT_CHARS).collect::<String>());
        let (stderr, _) = shield.redact(&raw_stderr.chars().take(MAX_OUTPUT_CHARS).collect::<String>());

        Ok(json!({
            "language": language,
            "sandbox_used": if use_docker { "docker" } else { "host" },
            "network_enabled": if use_docker { allow_network } else { true },
            "exit_code": output.status.code().unwrap_or(-1),
            "success": output.status.success(),
            "duration_ms": duration_ms,
            "stdout": stdout,
            "stderr": stderr,
            "stdout_truncated": raw_stdout.chars().count() > MAX_OUTPUT_CHARS,
            "stderr_truncated": raw_stderr.chars().count() > MAX_OUTPUT_CHARS,
            "artifacts": artifacts,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn code_exec_runs_javascript_and_discovers_created_artifacts() {
        let dir = std::env::temp_dir().join(format!("dias-code-exec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let res = crate::tools::fs::with_fs_jail(dir.clone(), async {
            CodeExec
                .execute(json!({
                    "language": "javascript",
                    "code": "import fs from 'node:fs'; fs.writeFileSync('summary.json', JSON.stringify({ok: true, sum: 40 + 2})); console.log('answer=42');",
                    "timeout_secs": 15
                }))
                .await
        })
        .await
        .unwrap();

        assert_eq!(res["success"], true);
        assert_eq!(res["exit_code"], 0);
        assert!(res["stdout"].as_str().unwrap().contains("answer=42"));
        let arts = res["artifacts"].as_array().unwrap();
        assert!(
            arts.iter().any(|a| a["path"] == "summary.json"),
            "artifacts={arts:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn code_exec_rejects_unknown_language() {
        let err = CodeExec
            .execute(json!({ "language": "cobol", "code": "DISPLAY 'HI'." }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unsupported language"));
    }

    #[tokio::test]
    #[ignore = "live Docker sandbox verification"]
    async fn live_docker_code_exec_sandbox() {
        let dir = std::env::temp_dir().join(format!("dias-code-docker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let res = crate::tools::fs::with_fs_jail(dir.clone(), async {
            CodeExec
                .execute(json!({
                    "language": "shell",
                    "sandbox": "docker",
                    "code": "uname -s > docker_proof.txt\necho \"from_docker=$(cat docker_proof.txt)\"\nwget -qO- -T 10 http://example.com | grep -o '<title>.*</title>' | head -n 1\n",
                    "timeout_secs": 30
                }))
                .await
        })
        .await
        .expect("live docker code_exec");

        assert_eq!(res["sandbox_used"], "docker", "res={res}");
        assert_eq!(res["network_enabled"], true, "res={res}");
        assert_eq!(res["success"], true, "res={res}");
        let stdout = res["stdout"].as_str().unwrap_or("");
        assert!(stdout.contains("from_docker=Linux"), "res={res}");
        assert!(stdout.contains("<title>Example Domain</title>"), "outbound internet failed: res={res}");
        let arts = res["artifacts"].as_array().unwrap();
        assert!(arts.iter().any(|a| a["path"] == "docker_proof.txt"), "artifacts={arts:?}");
        println!("[live docker code_exec] sandbox=docker network=true stdout={} artifacts={:?} OK", stdout.trim().replace('\n', " | "), arts);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
