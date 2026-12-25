//! Human follow-up for verified proof attempts. These details never change
//! a verdict. No raw reason, diagnostic or command is shown.
use super::{Run, Sources, sensors};
use crate::{DiffContext, proof::BasePlusTestsSelection};
use serde_json::{Value, json};

pub(crate) struct Unproven {
    pub(crate) receipt: usize,
    pub(crate) problem: Problem,
}

pub(crate) enum Guidance {
    Unproven(Unproven),
    HeadFailure {
        receipt: usize,
        harness: String,
        case: String,
    },
    Compared {
        receipt: usize,
        harness: String,
        case: String,
    },
}

impl Guidance {
    pub(crate) fn unproven(receipt: usize, problem: Problem) -> Self {
        Self::Unproven(Unproven { receipt, problem })
    }
}

pub(crate) enum Problem {
    Mixed(String),
    NoCases,
    Compilation {
        code: Option<String>,
        location: Option<String>,
    },
    DifferentHarnesses,
    NoComparison,
    PassedOnBase,
    DifferentPasses {
        head: usize,
        base: usize,
        shared: usize,
    },
}

pub(super) struct Attempt<'a> {
    pub(super) proof: &'a Value,
    pub(super) receipt: usize,
    pub(super) command: &'a str,
    pub(super) timeout: u64,
    pub(super) selection: Option<&'a BasePlusTestsSelection>,
}

impl Run<'_> {
    pub(super) fn explain(
        &self,
        sources: &mut Sources<'_>,
        diff: &DiffContext,
        attempt: Attempt<'_>,
    ) -> Option<Problem> {
        let Attempt {
            proof,
            receipt,
            command,
            timeout,
            selection,
        } = attempt;
        let pid = proof["id"].as_str()?;
        let result = proof["result"].as_str()?;
        let spec = crate::focused_cargo_test_command_spec(command)?;
        let commands = proof["commands"].as_array()?;
        if proof["kind"] != "focused-red-green"
            || proof["test_patch_mode"] != "base-plus-tests"
            || !(1..=2).contains(&commands.len())
        {
            return None;
        }
        let mut head = None;
        for (offset, execution) in commands.iter().enumerate() {
            let side = ["head", "base-plus-tests"][offset];
            let id = format!("proof-command-{pid}-{side}");
            let task = self.tasks.get(id.as_str())?;
            let reference = format!("review/proof_receipts.json#/{receipt}/commands/{offset}");
            let observation = &task["observation"];
            if execution["side"] != side
                || execution["command"] != crate::test_parse::command_display(&spec.argv)
                || execution["env"] != json!({})
                || task["authority"] != "Required"
                || observation["path"] != reference
                || observation["proof"]
                    != json!({
                        "receipt_id":pid, "kind":"focused-red-green", "result":result, "side":side
                    })
                || ["status", "timed_out", "exit_code", "reason"]
                    .iter()
                    .any(|key| observation[*key] != execution[*key])
            {
                return None;
            }
            let prefix = format!("proof/{pid}/{side}");
            let output = sources.raw(&format!("{prefix}/stdout.txt")).ok()?;
            let errors = sources.raw(&format!("{prefix}/stderr.txt")).ok()?;
            if offset == 1 && result == "base_patch_failed" {
                let record = selection?;
                let refusal = record.refusal.as_deref()?;
                if record.base != self.identity.base_commit()
                    || record.head != self.revision.reviewed_commit
                    || record.patch_sha256.is_some()
                    || !output.is_empty()
                    || !errors.is_empty()
                    || execution["reason"] != format!("base+tests patch failed: {refusal}")
                    || execution["status"] != "skipped"
                    || execution["exit_code"] != Value::Null
                    || execution["timed_out"] != false
                    || proof["reason"] != execution["reason"]
                    || task["state"]["TerminallyDeclined"] != "Refused"
                    || task["process_started"] != false
                    || task["terminal_reason"] != execution["reason"]
                {
                    return None;
                }
                return display_path(record.mixed_path()?, diff).map(Problem::Mixed);
            }
            let passed = execution["status"] == "passed";
            if !self.physical(&id, &reference, execution, passed)
                || !(1..=timeout).contains(&execution["timeout_sec"].as_u64()?)
                || !passed && execution["status"] != "failed"
            {
                return None;
            }
            let cases = sensors::cargo_cases(command, &output, &errors, passed);
            if offset == 0 {
                if !passed {
                    return None;
                }
                if commands.len() == 1
                    && result == "test_execution_unproven"
                    && cases.is_none()
                    && empty_harness(&output)
                {
                    return Some(Problem::NoCases);
                }
                head = Some(cases?);
                continue;
            }
            let record = selection?;
            if record.base != self.identity.base_commit()
                || record.head != self.revision.reviewed_commit
                || record.refusal.is_some()
                || !complete_selection(record, diff)
            {
                return None;
            }
            let head = head.as_ref()?;
            return match result {
                "non_discriminating" if passed => {
                    let base = cases.as_ref()?;
                    let shared = head.intersection(base).count();
                    if head == base {
                        Some(Problem::PassedOnBase)
                    } else if shared > 0 {
                        Some(Problem::DifferentPasses {
                            head: head.len(),
                            base: base.len(),
                            shared,
                        })
                    } else {
                        None
                    }
                }
                "test_execution_unproven" if execution["exit_code"] == 101 && cases.is_none() => {
                    let Some(error) = sensors::compiler_error(&errors)
                        .filter(|_| compile_failed_before_tests(&output, &errors))
                    else {
                        return Some(Problem::NoComparison);
                    };
                    let path = format!("{}.rs", error.stem.replace('\\', "/"));
                    Some(Problem::Compilation {
                        code: error.code.map(|code| format!("E{code}")),
                        location: display_path(&path, diff).and_then(|path| {
                            let line: u32 = error.line.parse().ok()?;
                            Some(format!("{path}:{line}"))
                        }),
                    })
                }
                "test_execution_unproven" => {
                    let different = !passed
                        && cases.as_ref().is_some_and(|base| {
                            let names = head
                                .iter()
                                .map(|(_, name)| name)
                                .collect::<std::collections::BTreeSet<_>>();
                            base.is_disjoint(head)
                                && base.iter().any(|(_, name)| names.contains(name))
                        });
                    Some(if different {
                        Problem::DifferentHarnesses
                    } else {
                        Problem::NoComparison
                    })
                }
                _ => None,
            };
        }
        None
    }
}

// An attempted, non-refused comparison should account for every changed
// path exactly once, even when it applies no test patch.
fn complete_selection(record: &BasePlusTestsSelection, diff: &DiffContext) -> bool {
    let mut paths = diff
        .changed_files
        .iter()
        .collect::<std::collections::BTreeSet<_>>();
    let mut patch = false;
    for row in &record.files {
        if !paths.remove(&row.path) {
            return false;
        }
        match row.mode.as_str() {
            "excluded" if row.kept_hunks == 0 => {}
            "whole-file" | "legacy-path-filter" => patch = true,
            "hunk-split" if row.kept_hunks > 0 => patch = true,
            _ => return false,
        }
    }
    paths.is_empty() && record.patch_sha256.is_some() == patch
}

// Test programs can emit compiler diagnostics and even exit with Cargo's
// status 101. Require Cargo's own compile failure, before any test ran.
fn compile_failed_before_tests(output: &[u8], errors: &[u8]) -> bool {
    if !output.is_empty() {
        return false;
    }
    let Ok(text) = std::str::from_utf8(errors) else {
        return false;
    };
    let mut failed = false;
    for line in text.lines().map(str::trim_start) {
        if line.starts_with("Running ")
            || line.starts_with("Finished ")
            || line.starts_with("error: test failed")
            || line.starts_with("Doc-tests ")
        {
            return false;
        }
        failed |= line.starts_with("error: could not compile `") && line.contains(" due to ");
    }
    failed
}

// Render only bounded relative Rust paths in the exact admitted change.
// Preserve the receipt pointer if a diagnostic has no such location.
fn display_path(path: &str, diff: &DiffContext) -> Option<String> {
    (path.len() <= 128
        && path.ends_with(".rs")
        && path
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-/".contains(&c))
        && !path.split('/').any(|part| matches!(part, "" | "." | ".."))
        && diff.changed_files.iter().any(|changed| changed == path))
    .then(|| path.to_owned())
}

fn empty_harness(output: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(output) else {
        return false;
    };
    let mut count = 0;
    let mut done = 0;
    for line in text.lines().filter(|line| !line.is_empty()) {
        if line == "running 0 tests" && count == done {
            count += 1;
        } else if line.starts_with("test result: ok. 0 passed; 0 failed; 0 ignored;")
            && count == done + 1
        {
            done += 1;
        } else {
            return false;
        }
    }
    done > 0 && count == done
}
