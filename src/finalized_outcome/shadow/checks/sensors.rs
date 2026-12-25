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
        if success
            && matches!(id, "cargo-check" | "cargo-clippy" | "cargo-doc")
            && !cargo_built(&diagnostics)
        {
            return Ok(Err(Gap::InvalidReceipt));
        }
        let mut threshold = Value::Null;
        let verdict = if id == "cargo-test"
            && cargo_cases(command, &output, &diagnostics, success).is_none()
        {
            return Ok(Err(if success {
                Gap::InvalidReceipt
            } else {
                Gap::RunnerUnavailable
            }));
        } else if !success {
            if !violation(id, &output, &diagnostics, &status["exit_code"]) {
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
pub(super) fn violation(id: &str, output: &[u8], diagnostics: &[u8], code: &Value) -> bool {
    let stdout = String::from_utf8_lossy(output);
    match id {
        "cargo-test" => true, // completed failing libtest cases are checked by the caller
        "cargo-fmt" => {
            stdout.lines().any(|line| line.starts_with("Diff in "))
                && stdout.lines().any(|line| line.starts_with(['+', '-']))
        }
        "cargo-check" | "cargo-clippy" | "cargo-doc" => {
            code == 101 && compiler_error(diagnostics).is_some()
        }
        _ => false,
    }
}

// A warm cache still has Cargo's terminal record. A target filter that
// matches nothing emits the same record and exits zero, but built nothing.
pub(super) fn cargo_built(diagnostics: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(diagnostics) else {
        return false;
    };
    let mut finished = false;
    for line in text.lines().map(str::trim_start) {
        if line.starts_with("warning: target filter ") && line.contains("no targets matched") {
            return false;
        }
        finished |= line.starts_with("Finished ") && line.contains(" target(s) in ");
    }
    finished
}

// Require a single primary diagnostic. An unrelated warning's span followed
// by a build script failure, lack of disk space or a killed compiler is not
// a deterministic error in the reviewed source.
pub(super) struct CompilerError<'a> {
    pub(super) code: Option<&'a str>,
    pub(super) stem: &'a str,
    pub(super) line: &'a str,
}

pub(super) fn compiler_error(diagnostics: &[u8]) -> Option<CompilerError<'_>> {
    let text = std::str::from_utf8(diagnostics).ok()?;
    let mut lines = text.lines();
    while let Some(header) = lines.next() {
        let code = header
            .strip_prefix("error[E")
            .and_then(|rest| rest.split_once("]: "))
            .filter(|(n, msg)| {
                n.len() == 4 && n.bytes().all(|c| c.is_ascii_digit()) && !msg.is_empty()
            })
            .map(|(n, _)| n);
        if code.is_none() && header.strip_prefix("error: ").is_none_or(str::is_empty) {
            continue;
        }
        let mut block = lines.clone();
        let Some(location) = block
            .next()
            .and_then(|line| line.trim_start().strip_prefix("--> "))
        else {
            continue;
        };
        let Some((path, coords)) = location.rsplit_once(".rs:") else {
            continue;
        };
        let Some((row, col)) = coords.split_once(':') else {
            continue;
        };
        let positive =
            |s: &str| !s.is_empty() && !s.starts_with('0') && s.bytes().all(|c| c.is_ascii_digit());
        if !path.is_empty()
            && positive(row)
            && positive(col)
            && block.next().is_some_and(|s| s.trim() == "|")
        {
            return Some(CompilerError {
                code,
                stem: path,
                line: row,
            });
        }
    }
    None
}

pub(super) fn cargo_cases(
    command: &str,
    output: &[u8],
    diagnostics: &[u8],
    success: bool,
) -> Option<std::collections::BTreeSet<(String, String)>> {
    let argv = command
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let (Ok(stdout), Ok(stderr)) = (
        std::str::from_utf8(output),
        std::str::from_utf8(diagnostics),
    ) else {
        return None;
    };
    crate::proof::red_green::libtest_cases(stdout, success, stderr, &argv)
}
