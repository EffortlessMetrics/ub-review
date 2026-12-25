use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::comparison::Comparison;
use super::{
    BTreeMap, DiffContext, Gap, Observation, Run, Sources, Verdict, digest, identifier, rows,
    sensors,
};

const LANE: &str = "intelligent-ci-policy";

fn includes(values: &Value, name: &str) -> bool {
    values
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item == name))
}

impl Run<'_> {
    pub(super) fn proof(
        &mut self,
        sources: &mut Sources<'_>,
        policy: &str,
        command: &str,
        cost: &str,
        timeout: u64,
        diff: &DiffContext,
    ) -> Result<Observation> {
        // IDs attached by model proposals and a shared receipt's first owner
        // cannot stand in for the configured consumer of this exact command.
        let selected: Vec<_> = rows(&self.requests)?
            .iter()
            .filter(|r| {
                r["lane"] == LANE && r["required"] == true && includes(&r["requested_by"], policy)
            })
            .collect();
        if selected.is_empty() {
            return Ok(Err(Gap::Missing));
        }
        let [request] = selected.as_slice() else {
            anyhow::bail!("duplicate policy consumer");
        };
        ensure!(
            request["command"] == command
                && request["cost"] == cost
                && request["timeout_sec"] == timeout
                && includes(&request["requested_by"], LANE),
            "policy request changed"
        );
        let id = identifier(&request["id"])?;
        let task = self
            .tasks
            .get(format!("proof-request-{id}").as_str())
            .context("policy task missing")?;
        ensure!(
            task["authority"] == "Required" && task["source"] == "Required",
            "invalid policy task authority"
        );
        let candidates: Vec<_> = rows(&self.proofs)?
            .iter()
            .enumerate()
            .filter(|(_, proof)| includes(&proof["request_ids"], id))
            .collect();
        if candidates.is_empty() {
            return Ok(Err(match request["status"].as_str() {
                Some("invalid" | "unsupported") => Gap::Unsupported,
                Some("deferred" | "skipped_profile" | "skipped_budget") => Gap::Deferred,
                _ => Gap::Missing,
            }));
        }
        let [(index, proof)] = candidates.as_slice() else {
            return Ok(Err(Gap::InvalidReceipt));
        };
        let pid = identifier(&proof["id"])?;
        ensure!(
            proof["revision"] == json!(self.revision)
                && proof["base"] == self.plan["base"]
                && proof["head"] == self.plan["head"]
                && includes(&proof["requested_by"], policy)
                && includes(&proof["requested_by"], LANE),
            "invalid proof binding"
        );
        let registered = rows(&self.history["rounds"])?
            .iter()
            .filter_map(|round| round["decisions"].as_array())
            .flatten()
            .any(|row| {
                row["required"] == true
                    && row["task_id"] == pid
                    && row["kind"] == proof["kind"]
                    && includes(&row["request_ids"], id)
            });
        let recorded = rows(&self.terminal["candidates"])?.iter().any(|row| {
            row["id"] == pid
                && row["kind"] == proof["kind"]
                && includes(&row["request_ids"], id)
                && row["receipt_state"] == "receipt_recorded"
        });
        if !registered || !recorded {
            return Ok(Err(Gap::Missing));
        }
        let commands = rows(&proof["commands"])?;
        // Capture every attempted side, including compiler errors and
        // non-discriminating comparisons which cannot earn proof credit.
        let mut comparison = Comparison::default();
        for execution in commands {
            let side = execution["side"].as_str().context("missing proof side")?;
            ensure!(
                matches!(side, "head" | "base-plus-tests"),
                "unsupported policy proof side"
            );
            let prefix = format!("proof/{pid}/{side}");
            for stream in ["stdout", "stderr"] {
                let path = format!("{prefix}/{stream}.txt");
                ensure!(
                    execution[stream]
                        .as_str()
                        .is_some_and(|s| s.replace('\\', "/") == path),
                    "unexpected proof stream path"
                );
                sources.raw(&path)?;
            }
            comparison.capture(sources, pid, side, execution)?;
        }
        let result = proof["result"].as_str().context("invalid result")?;
        let verdict = match result {
            "head_passed" if commands.len() == 1 && proof["test_patch_mode"] == "head-only" => {
                Verdict::Satisfied
            }
            "discriminating"
                if commands.len() == 2
                    && proof["kind"] == "focused-red-green"
                    && proof["test_patch_mode"] == "base-plus-tests" =>
            {
                Verdict::Satisfied
            }
            "head_failed" if commands.len() == 1 => Verdict::Violation,
            "timed_out" => return Ok(Err(Gap::TimedOut)),
            "skipped_profile" | "skipped_budget" => return Ok(Err(Gap::Deferred)),
            "test_execution_unproven" | "non_discriminating" | "base_patch_failed" => {
                // An explanation never upgrades this attempt to evidence.
                if cost == "focused-test"
                    && request["status"] != "satisfied"
                    && task["state"]["TerminallyDeclined"] == "Superseded"
                    && let Some(problem) = self.explain(
                        sources,
                        diff,
                        super::guidance::Attempt {
                            proof,
                            receipt: *index,
                            command,
                            timeout,
                            selection: comparison.selection.as_ref(),
                        },
                    )
                {
                    self.guidance.insert(
                        policy.to_owned(),
                        super::Guidance::unproven(*index, problem),
                    );
                }
                return Ok(Err(Gap::InvalidReceipt));
            }
            _ => return Ok(Err(Gap::RunnerUnavailable)),
        };
        if (request["status"] == "satisfied") != (verdict == Verdict::Satisfied)
            || task["state"]["TerminallyDeclined"] != "Superseded"
        {
            return Ok(Err(Gap::InvalidReceipt));
        }
        let spec = crate::focused_cargo_test_command_spec(command);
        let test = cost == "focused-test" && spec.is_some();
        let build = cost == "focused-build" && crate::focused_build_command_spec(command).is_some();
        if !(test
            && matches!(
                proof["kind"].as_str(),
                Some("focused-red-green" | "focused-head")
            )
            || build && proof["kind"] == "focused-build")
        {
            return Ok(Err(Gap::Unsupported));
        }
        // The receipt is the broker's escaped display. Compare it with a
        // fresh rendering of the approved argv, never with raw shell text.
        let argv = command
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let display = crate::test_parse::command_display(&argv);
        let mut receipt = BTreeMap::new();
        for (offset, execution) in commands.iter().enumerate() {
            let side = execution["side"].as_str().context("missing command side")?;
            let head = side == "head";
            let success = head && verdict == Verdict::Satisfied;
            if (!head && (side != "base-plus-tests" || result != "discriminating"))
                || receipt.contains_key(side)
                || execution["command"] != display
                || execution["env"] != json!({})
                || execution["timeout_sec"]
                    .as_u64()
                    .is_none_or(|n| n == 0 || n > timeout)
            {
                return Ok(Err(Gap::ExecutorMismatch));
            }
            let reference = format!("review/proof_receipts.json#/{index}/commands/{offset}");
            let task_id = format!("proof-command-{pid}-{side}");
            let binding =
                json!({"receipt_id":pid, "kind":proof["kind"], "result":result, "side":side});
            if !self.physical(&task_id, &reference, execution, success)
                || execution["status"] != if success { "passed" } else { "failed" }
                || self.tasks[task_id.as_str()]["observation"]["proof"] != binding
            {
                return Ok(Err(Gap::InvalidReceipt));
            }
            let prefix = format!("proof/{pid}/{side}");
            let stdout = format!("{prefix}/stdout.txt");
            let stderr = format!("{prefix}/stderr.txt");
            let output = sources.raw(&stdout)?;
            let diagnostics = sources.raw(&stderr)?;
            if test {
                let Some(cases) = sensors::cargo_cases(command, &output, &diagnostics, success)
                else {
                    return Ok(Err(Gap::InvalidReceipt));
                };
                comparison.witness(side, cases);
            }
            if build
                && success
                && matches!(argv[1].as_str(), "build" | "check" | "doc")
                && !sensors::cargo_built(&diagnostics)
            {
                return Ok(Err(Gap::InvalidReceipt));
            }
            if build && !success {
                let violation = match argv[1].as_str() {
                    "build" | "check" | "doc" => sensors::violation(
                        "cargo-check",
                        &output,
                        &diagnostics,
                        &execution["exit_code"],
                    ),
                    "xtask" => execution["exit_code"] == 1 && expired_exception(&diagnostics),
                    _ => false,
                };
                if !violation {
                    return Ok(Err(Gap::RunnerUnavailable));
                }
            }
            receipt.insert(
                side,
                json!({
                    "command":command, "exit_code":execution["exit_code"],
                    "stdout":sources.run[&stdout], "stderr":sources.run[&stderr],
                    "cargo_test_inputs_sha256":execution["cargo_test_inputs_sha256"]
                }),
            );
        }
        if !receipt.contains_key("head") {
            return Ok(Err(Gap::InvalidReceipt));
        }
        let exact_case = spec
            .as_ref()
            .and_then(|spec| comparison.exact_test(spec, result));
        if result == "discriminating" {
            comparison.verify(self, diff, &spec.context("missing comparison command")?)?;
        }
        if let Some((harness, case)) = exact_case {
            let receipt = *index;
            let hint = if verdict == Verdict::Violation {
                super::Guidance::HeadFailure {
                    receipt,
                    harness,
                    case,
                }
            } else {
                super::Guidance::Compared {
                    receipt,
                    harness,
                    case,
                }
            };
            self.guidance.insert(policy.to_owned(), hint);
        }
        Ok(Ok((
            digest(&json!({"result":result, "commands":receipt}))?,
            verdict,
        )))
    }
}

// An expired exception is a deterministic policy violation. Cargo setup
// errors, an overdue review warning and an unqualified exit 1 are not.
fn expired_exception(diagnostics: &[u8]) -> bool {
    let Ok(stderr) = std::str::from_utf8(diagnostics) else {
        return false;
    };
    let Some(error) = stderr
        .lines()
        .last()
        .and_then(|line| line.strip_prefix("error: "))
    else {
        return false;
    };
    let Some((path, detail)) = error.split_once(" exception `") else {
        return false;
    };
    let Some((id, expiry)) = detail.split_once("` `expires` (") else {
        return false;
    };
    let Some(date) = expiry.strip_suffix(") is before the evaluation date") else {
        return false;
    };
    let invoked = stderr.lines().any(|line| {
        line.trim_start()
            .strip_prefix("Running `")
            .and_then(|line| line.strip_suffix(" policy-check`"))
            .is_some_and(|path| path.replace('\\', "/").ends_with("/xtask"))
    });
    invoked
        && std::path::Path::new(&path.replace('\\', "/")).ends_with("policy/allow.toml")
        && !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && date.len() == 10
        && !date.starts_with("0000")
        && date.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        })
        && time::Date::parse(date, &time::format_description::well_known::Iso8601::DATE).is_ok()
}

#[cfg(test)]
mod tests {
    use super::expired_exception;

    #[test]
    fn only_a_terminal_expired_policy_diagnostic_proves_a_violation() {
        let error = "error: /repo/policy/allow.toml exception `sample` `expires` (2026-12-22) is before the evaluation date";
        let observed = format!("     Running `target/debug/xtask policy-check`\n{error}\n");
        assert!(expired_exception(observed.as_bytes()));
        assert!(!expired_exception(error.as_bytes()));
        for other in [
            observed.replace("error:", "warning:"),
            observed.replace("expires", "review_after"),
            observed.replace("2026-12-22", "2026-02-31"),
            observed.replace("2026-12-22", "2026-W51-3"),
            observed.replace("2026-12-22", "0000-12-22"),
            observed.replace("policy/allow.toml", "other/allow.toml"),
            observed.replace("xtask policy-check", "xtask help"),
            format!("{observed}error: runner unavailable"),
        ] {
            assert!(!expired_exception(other.as_bytes()));
        }
    }
}
