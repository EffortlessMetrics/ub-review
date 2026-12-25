use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Gap, Observation, Run, Sources, ToolPolicy, Verdict, digest, rows};
use crate::tools::gate_receipt::{self, CountEvidence};

impl Run<'_> {
    pub(super) fn sensor(
        &self,
        sources: &mut Sources<'_>,
        policy: &ToolPolicy,
        selected: Option<&Value>,
    ) -> Result<Observation> {
        let id = policy.id.as_str();
        let Some(plan) = selected else {
            return Ok(Err(Gap::Missing));
        };
        let status = &self.sensors[id];
        let reference = format!("sensors/{id}/ub-review-sensor-status.json");
        ensure!(
            status["required"] == true
                && status["timeout_sec"] == plan["timeout_sec"]
                && status["gate"] == plan["gate"],
            "sensor receipt parameters differ"
        );
        if status["timed_out"] == true || status["status"] == "timed_out" {
            return Ok(Err(Gap::TimedOut));
        }
        if plan["run"] != true || status["status"] == "skipped" {
            return Ok(Err(Gap::Deferred));
        }
        let success = status["status"] == "ok";
        if (!success && status["status"] != "failed") || status["exit_code"].is_null() {
            return Ok(Err(Gap::AnalyzerUnavailable));
        }
        if !self.physical(&format!("sensor-{id}"), &reference, status, success) {
            return Ok(Err(Gap::InvalidReceipt));
        }
        let command = status["command"]
            .as_str()
            .context("missing sensor command")?;
        if !policy.enabled || !supported(id, &policy.command, command) {
            return Ok(Err(Gap::ExecutorMismatch));
        }
        let stdout = format!("sensors/{id}/stdout.txt");
        let stderr = format!("sensors/{id}/stderr.txt");
        let output = sources.raw(&stdout)?;
        let diagnostics = sources.raw(&stderr)?;
        let mut threshold = Value::Null;
        let verdict = if id == "cargo-test" && !cargo_cases(command, &output, &diagnostics, success)
        {
            return Ok(Err(if success {
                Gap::InvalidReceipt
            } else {
                Gap::RunnerUnavailable
            }));
        } else if !success {
            if !violation(id, &output, &diagnostics) {
                return Ok(Err(Gap::RunnerUnavailable));
            }
            Verdict::Violation
        } else if let Some(gate) = &policy.gate {
            let Some(limit) = gate.max_new_unsuppressed else {
                return Ok(Err(Gap::Unsupported));
            };
            let Some((count, complete)) = self.threshold(sources, id, status, limit)? else {
                return Ok(Err(Gap::AnalyzerUnavailable));
            };
            threshold = json!({"count":count, "complete":complete});
            if count > limit {
                Verdict::Violation
            } else {
                Verdict::Satisfied
            }
        } else {
            Verdict::Satisfied
        };
        let sha = digest(&json!({
            "sensor":id, "command":command, "exit_code":status["exit_code"],
            "stdout":sources.run[&stdout], "stderr":sources.run[&stderr], "threshold":threshold,
        }))?;
        Ok(Ok((sha, verdict)))
    }

    fn threshold(
        &self,
        sources: &mut Sources<'_>,
        id: &str,
        status: &Value,
        limit: u64,
    ) -> Result<Option<(u64, bool)>> {
        let path = format!("sensors/{id}/gate-decision.json");
        let matches: Vec<_> = rows(&self.gates["outcomes"])?
            .iter()
            .filter(|entry| entry["tool"] == id)
            .collect();
        let [entry] = matches.as_slice() else {
            anyhow::bail!("missing or duplicate threshold");
        };
        ensure!(
            entry["policy"] == status["gate"]
                && entry["required"] == true
                && entry["sensor_status"] == "ok"
                && entry["planned_run"] == true,
            "tool threshold policy mismatch"
        );
        let observed = if sources.present(&path)? {
            let raw = sources.raw(&path)?;
            if id == "ripr" {
                ensure!(
                    raw == sources.raw("sensors/ripr/stdout.txt")?,
                    "changed RIPR badge"
                );
            }
            std::str::from_utf8(&raw)
                .ok()
                .and_then(|text| gate_receipt::parse(text).ok())
        } else {
            None
        };
        let value = match observed {
            Some(CountEvidence::Complete(n)) => Some((n, true)),
            Some(CountEvidence::Incomplete(n)) if n > limit => Some((n, false)),
            _ => None,
        };
        if let Some((count, _)) = value {
            ensure!(
                entry["evaluated"] == true
                    && entry["metrics"]["new_unsuppressed"] == count
                    && entry["outcome"] == if count > limit { "failed" } else { "passed" },
                "incorrect tool threshold result"
            );
        } else {
            ensure!(
                entry["evaluated"] == false,
                "unproven threshold reported evaluated"
            );
        }
        Ok(value)
    }
}

fn supported(id: &str, program: &str, command: &str) -> bool {
    if command.split_whitespace().next() != Some(program) || command.ends_with(" --version") {
        return false;
    }
    match id {
        "cargo-fmt" => command == "cargo fmt --all --check",
        "cargo-check" => command == "cargo check --workspace --all-targets --locked",
        "cargo-test" => command == "cargo test --workspace --all-targets --locked",
        "cargo-clippy" => {
            command == "cargo clippy --workspace --all-targets --locked -- -D warnings"
        }
        "cargo-doc" => command == "cargo doc --workspace --no-deps --locked",
        "artifact-verifier" => {
            command == "python scripts/verify-bun-review-artifacts.py --self-test"
        }
        "ripr" => {
            command.contains(" check --root ")
                && command.contains(" --diff ")
                && command.ends_with(" --mode ready --format badge-json")
        }
        "tokmd" => command.starts_with("tokmd bundle analyze cockpit context --base "),
        "ast-grep" => command.starts_with("ast-grep scan --config "),
        "actionlint" => command.starts_with("actionlint -format "),
        "unsafe-review" => command.starts_with("unsafe-review first-pr --root "),
        "cargo-allow" => command.starts_with("cargo-allow check "),
        _ => false,
    }
}

// Exit 1/101 alone also describes a missing compiler, inaccessible scratch,
// lock contention and many other runner errors. Require a tool witness.
pub(super) fn violation(id: &str, output: &[u8], diagnostics: &[u8]) -> bool {
    let stdout = String::from_utf8_lossy(output);
    let stderr = String::from_utf8_lossy(diagnostics);
    match id {
        "cargo-test" => true, // completed failing libtest cases are checked by the caller
        "cargo-fmt" => {
            stdout.lines().any(|line| line.starts_with("Diff in "))
                && stdout.lines().any(|line| line.starts_with(['+', '-']))
        }
        "cargo-check" | "cargo-clippy" | "cargo-doc" => {
            stderr
                .lines()
                .any(|line| line.starts_with("error[E") || line.starts_with("error: "))
                && stderr
                    .lines()
                    .any(|line| line.trim_start().starts_with("--> ") && line.contains(".rs:"))
        }
        _ => false,
    }
}

pub(super) fn cargo_cases(command: &str, output: &[u8], diagnostics: &[u8], success: bool) -> bool {
    let argv = command
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let (Ok(stdout), Ok(stderr)) = (
        std::str::from_utf8(output),
        std::str::from_utf8(diagnostics),
    ) else {
        return false;
    };
    crate::proof::red_green::libtest_cases(stdout, success, stderr, &argv).is_some()
}
