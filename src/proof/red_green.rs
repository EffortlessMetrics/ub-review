//! Focused proof execution: HEAD-only and base+tests red/green command
//! receipts under the broker runtime budget.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::task_ledger::TaskNonExecutionDisposition;
use crate::*;

mod inputs;
pub(crate) use inputs::recorded::RecordedInputs;

/// Cargo returns 101 for both compilation errors and failing tests, and
/// returns zero when a filter selected nothing. Keep the process outcome in
/// the command receipt. A test verdict additionally requires completed cases.
pub(crate) enum CargoWitness {
    NotApplicable,
    Unproven,
    Cases(BTreeSet<(String, String)>),
}

impl CargoWitness {
    fn read(out: &Path, spec: &ProofCommandSpec, command: &ProofCommandReceipt) -> Self {
        if !matches!(spec.argv.as_slice(), [program, subcommand, ..] if program == "cargo" && subcommand == "test")
            || !matches!(command.status.as_str(), "passed" | "failed")
            || (command.status == "failed" && command.exit_code.is_none())
            || command.timed_out
        {
            return Self::NotApplicable;
        }
        if (command.status == "passed") != (command.exit_code == Some(0)) {
            return Self::Unproven;
        }
        // This is the broker's own bounded stream, not an arbitrary path
        // supplied by a model or a recorded packet.
        let Some(cases) = std::fs::read(out.join(&command.stdout))
            .ok()
            .and_then(|bytes| {
                libtest_cases(
                    std::str::from_utf8(&bytes).ok()?,
                    command.status == "passed",
                    &std::fs::read_to_string(out.join(&command.stderr)).ok()?,
                    &spec.argv,
                )
            })
        else {
            return Self::Unproven;
        };
        Self::Cases(cases)
    }

    fn unproven(&self) -> bool {
        matches!(self, Self::Unproven)
    }

    pub(crate) fn comparable_to(&self, head: &Self) -> bool {
        match (self, head) {
            (Self::Cases(base), Self::Cases(head)) => !base.is_disjoint(head),
            (Self::NotApplicable, _) => true,
            _ => false,
        }
    }

    /// The executable decides whether a dependency comparison is needed,
    /// independent of how Cargo selected it or which input actually changed.
    pub(crate) fn integration_root(&self) -> Option<&str> {
        let Self::Cases(cases) = self else {
            return None;
        };
        cases.iter().map(|(path, _)| path.as_str()).find(|path| {
            // Cargo accepts custom test paths with arbitrary extensions.
            // Unsupported binaries still need a witness and cannot earn credit.
            !path.starts_with("unittests ") && !path.starts_with("Doc-tests ")
        })
    }

    pub(crate) fn only_harness(&self, target: &str) -> bool {
        matches!(self, Self::Cases(cases) if !cases.is_empty() && cases.iter().all(|(name, _)| name == target))
    }

    /// A bare test attribute can be an imported proc macro. Never admit
    /// a newly isolated function by spelling alone for a unit comparison.
    /// Integration commands have a separate two-sided production-input
    /// inventory which must exclude every transplanted path.
    pub(super) fn permits_inserted_test(&self, file: &str, name: &str) -> bool {
        let Self::Cases(cases) = self else {
            return false;
        };
        if let Some(target) = self.integration_root() {
            return self.only_harness(target);
        }
        let harness = format!("unittests {file}");
        // A broad filter could also pass a control that calls the new
        // function. If only the baseline aliases #[test], a failure of
        // that control would otherwise count as a matching case.
        cases.len() == 1 && cases.contains(&(harness, name.to_owned()))
    }

    /// Recheck the sole changed module against the observed case before
    /// narrowing the patch, independently of the filter supplied by the caller.
    pub(super) fn observed_module<'a>(
        &self,
        target: &str,
        diff: &'a DiffContext,
    ) -> Option<&'a str> {
        let Self::Cases(cases) = self else {
            return None;
        };
        let (observed, case) = cases.first()?;
        if cases.len() != 1 || observed != target {
            return None;
        }
        module_path(target, case, diff)
    }

    pub(crate) fn changed_test_module<'a>(
        &self,
        spec: &ProofCommandSpec,
        diff: &'a DiffContext,
    ) -> Option<&'a str> {
        let (target, case, module) = named_test_module(spec, diff)?;
        let Self::Cases(cases) = self else {
            return None;
        };
        (cases.len() == 1 && cases.contains(&(target, case.to_owned()))).then_some(module)
    }

    /// Only an observed, single root integration harness permits limiting
    /// the test transplant to tests/. Neither a request label nor a filter
    /// proves which binary Cargo actually ran.
    pub(crate) fn changed_integration_test<'a>(
        &'a self,
        head: &ProofCommandSpec,
        base: &ProofCommandSpec,
        diff: &DiffContext,
    ) -> Option<&'a str> {
        let Self::Cases(cases) = self else {
            return None;
        };
        if head.argv != base.argv || head.env != base.env {
            return None;
        }
        let target = changed_integration_target(head, diff)?;
        let (path, _) = cases.first()?;
        (path == target && cases.iter().all(|(harness, _)| harness == path)).then_some(path)
    }
}

// A filter, package selector or feature flag can also run an integration
// test. No Cargo invocation may opt out of the run's checkout admission.
fn is_cargo_test(spec: &ProofCommandSpec) -> bool {
    matches!(spec.argv.as_slice(), [cargo, test, ..] if cargo == "cargo" && test == "test")
}

// Keep the module case narrow: one offline, locked target, one exact case,
// and one changed test-tree path. Require its actual dep-info separately.
fn named_test_module<'s, 'd>(
    spec: &'s ProofCommandSpec,
    diff: &'d DiffContext,
) -> Option<(String, &'s str, &'d str)> {
    let argv: Vec<_> = spec.argv.iter().map(String::as_str).collect();
    let [
        "cargo",
        "test",
        flags @ ..,
        "--test",
        name,
        case,
        "--",
        "--exact",
    ] = argv.as_slice()
    else {
        return None;
    };
    if !spec.env.is_empty()
        || !matches!(flags, ["--locked", "--offline"] | ["--offline", "--locked"])
        || name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return None;
    }
    let target = format!("tests/{name}.rs");
    let module = module_path(&target, case, diff)?;
    Some((target, *case, module))
}

fn module_path<'a>(target: &str, case: &str, diff: &'a DiffContext) -> Option<&'a str> {
    let prefix = target.strip_suffix(".rs")?;
    let (module, function) = case.split_once("::")?;
    for item in [module, function] {
        if !item.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            || !item.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return None;
        }
    }
    let mut paths = diff.changed_files.iter().filter(|path| {
        path.starts_with("tests/") || path.starts_with("test/") || path.starts_with("fixtures/")
    });
    let path = paths.next()?;
    (paths.next().is_none() && *path == format!("{prefix}/{module}.rs")).then_some(path)
}

fn changed_integration_target<'a>(
    spec: &ProofCommandSpec,
    diff: &'a DiffContext,
) -> Option<&'a str> {
    let [cargo, test, rest @ ..] = spec.argv.as_slice() else {
        return None;
    };
    if cargo != "cargo" || test != "test" {
        return None;
    }
    let mut args = rest.iter().map(String::as_str);
    let mut target = None;
    while let Some(arg) = args.next() {
        match arg {
            "--offline" | "--locked" | "--frozen" => (),
            "--test" if target.is_none() => target = Some(args.next()?),
            "--" => break,
            arg if arg.starts_with("--test=") && target.is_none() => {
                target = arg.strip_prefix("--test=");
            }
            arg if !arg.starts_with('-') => (),
            _ => return None,
        }
    }
    let target = target?;
    if target.is_empty()
        || !target
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return None;
    }
    let name = format!("tests/{target}.rs");
    diff.changed_files
        .iter()
        .find(|p| **p == name)
        .map(String::as_str)
}

// Parse standard uncolored libtest output conservatively. Cargo may run
// multiple harnesses, some of which match zero tests. Require a completed
// harness and an actual case consistent with the exit status. Decline credit
// for incomplete output, an unsupported harness, or a zero/ignored-only run.
pub(crate) fn libtest_cases(
    output: &str,
    success: bool,
    diagnostics: &str,
    argv: &[String],
) -> Option<BTreeSet<(String, String)>> {
    libtest_cases_for_harnesses(
        output,
        success,
        argv,
        diagnostics.lines().filter_map(cargo_harness_label),
    )
}

// Focused proofs compare the original labels across builds. Only a
// single workspace sensor can supply disambiguated unit harnesses.
pub(crate) fn libtest_cases_for_harnesses<'a>(
    output: &str,
    success: bool,
    argv: &[String],
    mut harnesses: impl Iterator<Item = &'a str>,
) -> Option<BTreeSet<(String, String)>> {
    let filter = focused_cargo_test_filter_name(argv);
    let exact = argv.iter().any(|arg| arg == "--exact");
    let mut seen = BTreeSet::new();
    let mut cases = BTreeSet::new();
    let mut expected = None;
    let mut passed = Vec::new();
    let mut failed = Vec::new();
    for line in output.lines() {
        if let Some(count) = line.strip_prefix("running ").and_then(|line| {
            line.strip_suffix(" tests")
                .or_else(|| line.strip_suffix(" test"))
        }) {
            if expected.is_some() {
                return None;
            }
            expected = Some(libtest_count(count)?);
        } else if let Some(row) = line.strip_prefix("test result: ") {
            let (verdict, counts) = row.split_once(". ")?;
            let mut fields = counts.split("; ");
            let mut count = |suffix| libtest_count(fields.next()?.strip_suffix(suffix)?);
            let n_passed = count(" passed")?;
            let n_failed = count(" failed")?;
            let ignored = count(" ignored")?;
            let measured = count(" measured")?;
            count(" filtered out")?;
            let elapsed = fields
                .next()?
                .strip_prefix("finished in ")?
                .strip_suffix('s')?;
            if fields.next().is_some()
                || !libtest_seconds(elapsed)
                || n_passed != passed.len()
                || n_failed != failed.len()
                || expected.take()?
                    != n_passed
                        .checked_add(n_failed)?
                        .checked_add(ignored)?
                        .checked_add(measured)?
                || verdict != if n_failed == 0 { "ok" } else { "FAILED" }
                || (success && n_failed != 0)
            {
                return None;
            }
            let harness = harnesses.next()?;
            if !seen.insert(harness) {
                return None;
            }
            cases.extend(
                if success { &passed } else { &failed }
                    .iter()
                    .map(|name: &&str| (harness.to_owned(), (*name).to_owned())),
            );
            passed.clear();
            failed.clear();
        } else if expected.is_some()
            && let Some((name, verdict)) = line
                .strip_prefix("test ")
                .and_then(|line| line.rsplit_once(" ... "))
            && !name.trim().is_empty()
        {
            let name = name.strip_suffix(" - should panic").unwrap_or(name);
            if matches!(verdict, "ok" | "FAILED")
                && filter.as_deref().is_some_and(|requested| {
                    if exact {
                        name != requested
                    } else {
                        !name.contains(requested)
                    }
                })
            {
                return None;
            }
            match verdict {
                "ok" => passed.push(name),
                "FAILED" => failed.push(name),
                _ => {}
            }
        }
    }
    (expected.is_none() && !cases.is_empty() && harnesses.next().is_none()).then_some(cases)
}

// Cargo identifies the executable on stderr before libtest writes its own
// report on stdout. The path in parentheses includes a build-specific hash.
// The displayed target label and case name must agree on both sides.
fn cargo_harness_label(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let label = if let Some(row) = line.strip_prefix("Running ") {
        row.strip_suffix(')')?.rsplit_once(" (")?.0
    } else if line.starts_with("Doc-tests ") {
        line
    } else {
        return None;
    };
    (!label.trim().is_empty()).then_some(label)
}

fn libtest_count(text: &str) -> Option<usize> {
    if text.len() > 20 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn libtest_seconds(text: &str) -> bool {
    let digits = |value: &str| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
    let decimal = match text.split_once('.') {
        Some((integer, fraction)) => digits(integer) && digits(fraction),
        None => digits(text),
    };
    decimal && text.parse::<f64>().is_ok_and(f64::is_finite)
}

fn missing_test_reason(command: &ProofCommandReceipt) -> String {
    format!(
        "{} Cargo test did not establish a matching completed case. Check the filter and build diagnostics in {} and {}.",
        command.side, command.stdout, command.stderr
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "tracked in policy/allow.toml#clippy-too-many-arguments-artifact-writers"
)]
pub(crate) fn run_focused_red_green_proof_tasks_with_runner<F, G>(
    root: &Path,
    out: &Path,
    diff: &DiffContext,
    profile: &Profile,
    args: &RunArgs,
    budget: ProofBudget,
    tasks: Vec<FocusedTestTask>,
    task_ledger: Option<&ProofTaskLedger>,
    execution_phase: ProofExecutionPhase,
    mut runner: F,
    mut prepare_base_plus_tests: G,
) -> Result<ProofBrokerResult>
where
    F: FnMut(
        &Path,
        &[String],
        &BTreeMap<String, String>,
        u64,
        &Path,
        &Path,
        &mut dyn FnMut(CommandProcessObservation),
    ) -> Result<CommandStatus>,
    G: FnMut(&Path, &Path, BasePlusTestsRequest<'_>) -> Result<PathBuf>,
{
    let mut receipts = Vec::new();
    let mut leases = Vec::new();
    let mut executed_tasks = 0_usize;
    let mut executed_files = BTreeSet::new();
    let mut spent_seconds = 0_u64;
    let lease_budget = proof_lease_budget(profile)?;
    for task in tasks {
        let task_timeout_sec = focused_test_task_command_timeout(&task, budget);
        if args.dry_run {
            leases.push(focused_test_resource_lease(
                &task,
                budget,
                lease_budget,
                "skipped_profile",
                "dry-run; resource broker did not grant a proof lease",
            ));
            if let Some(ledger) = task_ledger {
                ledger.decline_command(
                    &ProofCommandTask::focused_test(
                        &task,
                        "head",
                        task_timeout_sec,
                        execution_phase,
                    ),
                    TaskNonExecutionDisposition::Refused,
                    "dry-run; proof broker did not execute focused tests",
                )?;
            }
            receipts.push(skipped_focused_proof_receipt(
                out,
                diff,
                &task,
                "skipped_profile",
                "dry-run; proof broker did not execute focused tests",
            )?);
            continue;
        }
        // A run admission covers impact tasks as well as comparisons.
        // A standalone caller still needs the checkout check to narrow
        // the transplant to a changed integration target.
        let head_spec = proof_task_command_spec(&task, "head");
        let refusal = if profile.limits.tests == 0 {
            Some("profile allows zero focused test leases".to_owned())
        } else if changed_integration_target(&head_spec, diff).is_some()
            || named_test_module(&head_spec, diff).is_some()
            || (task_ledger
                .and_then(ProofTaskLedger::admitted_base)
                .is_some()
                && is_cargo_test(&head_spec))
        {
            inputs::require_reviewed_inputs(root, &diff.head, task_ledger)
                .err()
                .map(|error| format!("unverified Cargo test checkout: {error:#}"))
        } else {
            None
        };
        if let Some(reason) = refusal {
            leases.push(focused_test_resource_lease(
                &task,
                budget,
                lease_budget,
                "absent",
                &reason,
            ));
            if let Some(ledger) = task_ledger {
                ledger.decline_command(
                    &ProofCommandTask::focused_test(
                        &task,
                        "head",
                        task_timeout_sec,
                        execution_phase,
                    ),
                    TaskNonExecutionDisposition::Refused,
                    &reason,
                )?;
            }
            receipts.push(skipped_focused_proof_receipt(
                out,
                diff,
                &task,
                "skipped_profile",
                &reason,
            )?);
            continue;
        }
        if !focused_proof_budget_allows_next(
            executed_tasks,
            &executed_files,
            &task.file,
            spent_seconds,
            task_timeout_sec,
            task.mode.command_count(),
            budget,
        ) {
            leases.push(focused_test_resource_lease(
                &task,
                budget,
                lease_budget,
                "exhausted",
                "focused red/green proof lease budget exhausted by runtime profile",
            ));
            if let Some(ledger) = task_ledger {
                ledger.decline_command(
                    &ProofCommandTask::focused_test(
                        &task,
                        "head",
                        task_timeout_sec,
                        execution_phase,
                    ),
                    TaskNonExecutionDisposition::BudgetDeferred,
                    "focused red/green proof lease budget exhausted by runtime profile",
                )?;
            }
            receipts.push(skipped_focused_proof_receipt(
                out,
                diff,
                &task,
                "skipped_budget",
                "focused red/green proof lease budget exhausted by runtime profile",
            )?);
            continue;
        }
        executed_files.insert(task.file.clone());
        let lease = focused_test_resource_lease(
            &task,
            budget,
            lease_budget,
            "granted",
            "focused red/green proof lease granted by runtime profile",
        );
        let receipt = match task.mode {
            FocusedProofMode::HeadOnly => {
                let head = run_proof_command_receipt_for_task(
                    root,
                    out,
                    &task,
                    "head",
                    &head_spec,
                    task_timeout_sec,
                    &lease,
                    task_ledger,
                    execution_phase,
                    &mut runner,
                )?;
                let witness = CargoWitness::read(out, &head_spec, &head);
                let result = match head.status.as_str() {
                    _ if witness.unproven() => "test_execution_unproven",
                    "passed" => "head_passed",
                    "failed" if head.exit_code.is_some() => "head_failed",
                    "failed" => "terminated_without_exit_code",
                    "timed_out" => "timed_out",
                    _ => "skipped_profile",
                };
                let reason = if witness.unproven() {
                    missing_test_reason(&head)
                } else {
                    format!("HEAD proof {}: {}", head.status, head.reason)
                };
                focused_head_receipt(diff, &task, vec![head], result.to_owned(), reason)
            }
            FocusedProofMode::RedGreen => run_focused_red_green_proof_task(
                root,
                out,
                diff,
                &task,
                task_timeout_sec,
                &lease,
                task_ledger,
                execution_phase,
                &mut runner,
                &mut prepare_base_plus_tests,
            )?,
        };
        spent_seconds = spent_seconds.saturating_add(
            focused_proof_receipt_spent_seconds(&receipt).unwrap_or(lease.timeout_sec),
        );
        leases.push(lease);
        receipts.push(receipt);
        executed_tasks += 1;
    }
    Ok(ProofBrokerResult {
        proof_receipts: receipts,
        resource_leases: leases,
        ..ProofBrokerResult::default()
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "lease is an execution precondition for the proof command; keeping it explicit pins the no-lease-no-command broker contract"
)]
pub(crate) fn run_focused_red_green_proof_task<F, G>(
    root: &Path,
    out: &Path,
    diff: &DiffContext,
    task: &FocusedTestTask,
    timeout_sec: u64,
    lease: &ResourceLease,
    task_ledger: Option<&ProofTaskLedger>,
    execution_phase: ProofExecutionPhase,
    runner: &mut F,
    prepare_base_plus_tests: &mut G,
) -> Result<ProofReceipt>
where
    F: FnMut(
        &Path,
        &[String],
        &BTreeMap<String, String>,
        u64,
        &Path,
        &Path,
        &mut dyn FnMut(CommandProcessObservation),
    ) -> Result<CommandStatus>,
    G: FnMut(&Path, &Path, BasePlusTestsRequest<'_>) -> Result<PathBuf>,
{
    run_focused_red_green_proof_task_with_cleanup(
        root,
        out,
        diff,
        task,
        timeout_sec,
        lease,
        task_ledger,
        execution_phase,
        runner,
        &mut |root, out, request| {
            // rustc needs a UTF-8 checkout and Cargo adds its target directory
            // to the library search path. Either setup error can look like a
            // failed assertion, so check the physical path before launching.
            let spec = proof_task_command_spec(task, "base-plus-tests");
            if spec.argv.first().is_some_and(|program| program == "cargo") {
                let worktrees = out.join("proof-worktrees");
                let parent = if worktrees.try_exists()? {
                    &worktrees
                } else {
                    out
                };
                let checkout_parent = parent.canonicalize()?;
                checkout_parent.to_str().context(
                    "Cargo needs a UTF-8 base checkout. Retry with an absolute --out in a UTF-8 directory.",
                )?;
                std::env::join_paths([checkout_parent]).context(
                    "Cargo cannot add this checkout to its library search path. Retry with an absolute --out that contains no path list separator (such as ':' on Unix).",
                )?;
            }
            prepare_base_plus_tests(root, out, request)
        },
        &mut cleanup_base_plus_tests_worktree,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "lease is an execution precondition for the proof command; keeping it explicit pins the no-lease-no-command broker contract"
)]
fn run_focused_red_green_proof_task_with_cleanup<F, G, H>(
    root: &Path,
    out: &Path,
    diff: &DiffContext,
    task: &FocusedTestTask,
    timeout_sec: u64,
    lease: &ResourceLease,
    task_ledger: Option<&ProofTaskLedger>,
    execution_phase: ProofExecutionPhase,
    runner: &mut F,
    prepare_base_plus_tests: &mut G,
    cleanup_base_plus_tests: &mut H,
) -> Result<ProofReceipt>
where
    F: FnMut(
        &Path,
        &[String],
        &BTreeMap<String, String>,
        u64,
        &Path,
        &Path,
        &mut dyn FnMut(CommandProcessObservation),
    ) -> Result<CommandStatus>,
    G: FnMut(&Path, &Path, BasePlusTestsRequest<'_>) -> Result<PathBuf>,
    H: FnMut(&Path, &Path) -> Result<()>,
{
    let head_spec = proof_task_command_spec(task, "head");
    let head_tree = if is_cargo_test(&head_spec) {
        let reviewed = task_ledger.map_or(diff.head.as_str(), ProofTaskLedger::reviewed_commit);
        inputs::snapshot(root, Some(reviewed))
    } else {
        None
    };
    let mut head = run_proof_command_receipt_for_task(
        root,
        out,
        task,
        "head",
        &head_spec,
        timeout_sec,
        lease,
        task_ledger,
        execution_phase,
        runner,
    )?;
    let head_witness = CargoWitness::read(out, &head_spec, &head);
    if head_witness.unproven() {
        let reason = missing_test_reason(&head);
        return Ok(focused_red_green_receipt(
            diff,
            task,
            vec![head],
            "test_execution_unproven".to_owned(),
            reason,
        ));
    }
    let head_status = head.status.clone();
    if head_status != "passed" {
        let result = match head_status.as_str() {
            "timed_out" => "timed_out",
            "failed" if head.exit_code.is_some() => "head_failed",
            "failed" => "terminated_without_exit_code",
            _ => "skipped_profile",
        };
        let reason = format!("HEAD proof {}: {}", head.status, head.reason);
        return Ok(focused_red_green_receipt(
            diff,
            task,
            vec![head],
            result.to_owned(),
            reason,
        ));
    }

    let base_spec = proof_task_command_spec(task, "base-plus-tests");
    let cargo_integration = head_witness.integration_root();
    let allow_test_tree_only = head_witness
        .changed_integration_test(&head_spec, &base_spec, diff)
        .is_some()
        || (head_spec.argv == base_spec.argv
            && head_spec.env == base_spec.env
            && head_witness
                .changed_test_module(&head_spec, diff)
                .is_some_and(|module| {
                    cargo_integration.is_some_and(|target| {
                        inputs::compiled_module(
                            root,
                            target,
                            &out.join(&head.stderr),
                            head_tree.as_deref(),
                            module,
                        )
                    })
                }));
    // The head command can outlive a fetch or branch update. Never resolve
    // mutable labels again when choosing the patch or the actual base.
    let pinned = task_ledger
        .and_then(|ledger| Some((ledger.admitted_base()?, ledger.reviewed_commit())))
        .filter(|&(base, head)| diff.base != base || diff.head != head)
        .map(|(base, head)| DiffContext {
            base: base.to_owned(),
            head: head.to_owned(),
            ..diff.clone()
        });
    let request = BasePlusTestsRequest {
        diff: pinned.as_ref().unwrap_or(diff),
        proof_id: Some(&task.id),
        cargo_integration,
        allow_test_tree_only,
        head_witness: Some(&head_witness),
    };
    let base_root = match prepare_base_plus_tests(root, out, request) {
        Ok(path) => path,
        Err(error) => {
            let mut commands = vec![head];
            let patch_reason = format!("base+tests patch failed: {error:#}");
            if let Some(ledger) = task_ledger {
                ledger.decline_command(
                    &ProofCommandTask::focused_test(
                        task,
                        "base-plus-tests",
                        timeout_sec,
                        execution_phase,
                    ),
                    TaskNonExecutionDisposition::Refused,
                    &patch_reason,
                )?;
            }
            commands.push(skipped_proof_command_receipt(
                out,
                task,
                "base-plus-tests",
                &base_spec,
                "skipped",
                patch_reason.clone(),
            )?);
            return Ok(focused_red_green_receipt(
                diff,
                task,
                commands,
                "base_patch_failed".to_owned(),
                patch_reason,
            ));
        }
    };
    let head_inputs = request.cargo_integration.map(|target| {
        inputs::capture(
            root,
            target,
            &out.join(&head.stderr),
            head_tree.as_deref(),
            false,
            &mut head.cargo_test_inputs_sha256,
        )
    });
    let base_tree = request
        .cargo_integration
        .and_then(|_| inputs::snapshot(&base_root, None));
    let mut base_inputs = None;
    let mut base_digest = None;
    // Read dep-info only after child completion and before the temporary
    // checkout disappears. Failure to read evidence must not block cleanup.
    let mut cleanup = || {
        if let Some(target) = request.cargo_integration {
            let stderr = out
                .join(super::command::proof_command_directory(
                    &task.id,
                    "base-plus-tests",
                ))
                .join("stderr.txt");
            base_inputs = Some(inputs::capture(
                &base_root,
                target,
                &stderr,
                base_tree.as_deref(),
                true,
                &mut base_digest,
            ));
        }
        cleanup_base_plus_tests(root, &base_root)
    };
    let mut base = run_proof_command_receipt_for_task_with_cleanup(
        &base_root,
        out,
        task,
        "base-plus-tests",
        &base_spec,
        timeout_sec,
        lease,
        task_ledger,
        execution_phase,
        Some(&mut cleanup),
        runner,
    )?;
    base.cargo_test_inputs_sha256 = base_digest;
    let base_witness = CargoWitness::read(out, &base_spec, &base);
    let input_failure = head_inputs.and_then(|head| inputs::check(head, base_inputs).err());
    let ambiguous = matches!(base_witness, CargoWitness::Cases(_))
        && cargo_integration.is_some_and(|target| {
            !head_witness.only_harness(target) || !base_witness.only_harness(target)
        });
    let (result, reason) = match (base.status.as_str(), input_failure) {
        _ if ambiguous || !base_witness.comparable_to(&head_witness) => (
            "test_execution_unproven".to_owned(),
            missing_test_reason(&base),
        ),
        ("passed" | "failed", Some(error)) if base.exit_code.is_some() => (
            "test_execution_unproven".to_owned(),
            format!("Cargo test inputs unproven: {error:#}"),
        ),
        ("failed", _) if base.exit_code.is_some() => (
            "discriminating".to_owned(),
            format!("HEAD passed; base+tests failed: {}", base.reason),
        ),
        ("failed", _) => (
            "terminated_without_exit_code".to_owned(),
            format!(
                "HEAD passed; base+tests terminated without an exit code: {}",
                base.reason
            ),
        ),
        ("passed", _) => (
            "non_discriminating".to_owned(),
            "HEAD and base+tests both passed".to_owned(),
        ),
        ("timed_out", _) => (
            "timed_out".to_owned(),
            format!("base+tests timed out: {}", base.reason),
        ),
        _ => (
            "skipped_profile".to_owned(),
            format!("base+tests proof unavailable: {}", base.reason),
        ),
    };
    Ok(focused_red_green_receipt(
        diff,
        task,
        vec![head, base],
        result,
        reason,
    ))
}

#[cfg(test)]
pub(crate) fn libtest_fixture_output(success: bool) -> &'static str {
    if success { tests::PASS } else { tests::FAIL }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_ledger::TaskEvent;
    #[cfg(unix)]
    use crate::task_ledger::TaskTerminalDisposition;
    use crate::tests::{LIBTEST_FIXTURE_STDERR, run_test_command, test_diff, test_run_args};
    use anyhow::ensure;
    use std::fs;
    use std::time::Instant;

    /// A change in the shape this repository itself has: the production fix and
    /// the new unit test live in the same `src/*.rs` file, the test inside a
    /// `#[cfg(test)] mod tests` block.
    const BASE_SOURCE: &str = "pub fn classify(value: u8) -> &'static str {\n    if value > 10 {\n        \"high\"\n    } else {\n        \"low\"\n    }\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn classifies_high() {\n        assert_eq!(classify(11), \"high\");\n    }\n}\n";
    const HEAD_SOURCE: &str = "pub fn classify(value: u8) -> &'static str {\n    if value >= 10 {\n        \"high\"\n    } else {\n        \"low\"\n    }\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn classifies_high() {\n        assert_eq!(classify(11), \"high\");\n    }\n\n    #[test]\n    fn classifies_boundary() {\n        assert_eq!(classify(10), \"high\");\n    }\n}\n";

    fn same_file_fix_and_test_repo(root: &Path) -> Result<DiffContext> {
        run_test_command(root, "git", &["init", "--initial-branch=main"])?;
        run_test_command(
            root,
            "git",
            &["config", "user.email", "ub-review@example.invalid"],
        )?;
        run_test_command(root, "git", &["config", "user.name", "UB Review Test"])?;
        fs::create_dir_all(root.join("src"))?;
        fs::write(root.join("src/lib.rs"), BASE_SOURCE)?;
        run_test_command(root, "git", &["add", "-A"])?;
        run_test_command(
            root,
            "git",
            &["-c", "commit.gpgsign=false", "commit", "-m", "base"],
        )?;
        let base = git_text_owned(root, &["rev-parse".to_owned(), "HEAD".to_owned()])?
            .trim()
            .to_owned();
        fs::write(root.join("src/lib.rs"), HEAD_SOURCE)?;
        run_test_command(root, "git", &["add", "-A"])?;
        run_test_command(
            root,
            "git",
            &["-c", "commit.gpgsign=false", "commit", "-m", "head"],
        )?;
        let head = git_text_owned(root, &["rev-parse".to_owned(), "HEAD".to_owned()])?
            .trim()
            .to_owned();
        Ok(DiffContext {
            base,
            head,
            changed_files: vec!["src/lib.rs".to_owned()],
            patch: String::new(),
            flags: DiffFlags {
                source_changed: true,
                rust_changed: true,
                rust_tests_changed: true,
                ..DiffFlags::default()
            },
            diff_class: DiffClass::SourceUb,
        })
    }

    pub(super) const PASS: &str = "running 1 test\ntest classifies_boundary ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";
    pub(super) const FAIL: &str = "running 1 test\ntest classifies_boundary ... FAILED\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";
    const EMPTY: &str = "running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.00s\n";

    #[test]
    fn each_summary_belongs_to_the_corresponding_cargo_harness() {
        let diagnostics = "warning: control\n Running tests/a.rs (a)\n Running tests/b.rs (b)\n";
        let output = format!("{PASS}{FAIL}");
        let expected = Some(BTreeSet::from([(
            "tests/b.rs".to_owned(),
            "classifies_boundary".to_owned(),
        )]));
        // Both targets run the same name. Only the second one failed.
        assert_eq!(libtest_cases(&output, false, diagnostics, &[]), expected);
        assert_eq!(
            libtest_cases_for_harnesses(
                &output,
                false,
                &[],
                ["tests/a.rs", "tests/b.rs"].into_iter()
            ),
            expected
        );
        assert_eq!(
            libtest_cases(
                &output,
                false,
                &diagnostics.replace("tests/b.rs", "tests/a.rs"),
                &[]
            ),
            None
        );
    }

    #[test]
    fn rust_test_credit_requires_matching_completed_cases() -> Result<()> {
        let read = |text: &str, success| libtest_cases(text, success, LIBTEST_FIXTURE_STDERR, &[]);
        assert!(read(EMPTY, true).is_none());
        assert!(
            read(
                &PASS.replace("0 filtered out", "18446744073709551616 filtered out"),
                true
            )
            .is_none()
        );
        assert!(read("error[E0425]: missing function", false).is_none());
        assert!(read(PASS, false).is_none());
        assert!(read(FAIL, true).is_none());
        assert!(read(&PASS.replace("1 passed", "2 passed"), true).is_none());
        assert!(read(&FAIL.replace("running 1 test", ""), false).is_none());
        assert!(read(&format!("{PASS}running 1 test\n"), true).is_none());
        assert!(
            read(
                &PASS
                    .replace(" ... ok", " ... ignored")
                    .replace("1 passed", "0 passed")
                    .replace("0 ignored", "1 ignored"),
                true
            )
            .is_none()
        );
        for invalid in ["1e-3", "-1", "+1", "Inf", "1.", ".3"] {
            assert!(read(&PASS.replace("0.00", invalid), true).is_none());
        }
        let target = |filter: &str| {
            format!("cargo test --locked --test check {filter}")
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        for filter in [
            "cargo_focused_red_green -- --exact",
            "boundary -- --exact",
            "unrelated",
        ] {
            for (output, passed) in [(PASS, true), (FAIL, false)] {
                assert!(
                    libtest_cases(output, passed, LIBTEST_FIXTURE_STDERR, &target(filter))
                        .is_none()
                );
            }
        }
        for filter in ["classifies_boundary -- --exact", "boundary"] {
            assert!(
                libtest_cases(
                    &PASS.replace(" ... ok", " - should panic ... ok"),
                    true,
                    LIBTEST_FIXTURE_STDERR,
                    &target(filter)
                )
                .is_some()
            );
        }
        assert!(libtest_cases(PASS, true, "", &[]).is_none());
        assert!(
            libtest_cases(
                &format!("{PASS}{PASS}"),
                true,
                &LIBTEST_FIXTURE_STDERR.repeat(2),
                &[]
            )
            .is_none()
        );
        let head = CargoWitness::Cases(
            libtest_cases(
                &format!("{EMPTY}{PASS}{EMPTY}"),
                true,
                &format!("Running tests/other.rs (a)\n{LIBTEST_FIXTURE_STDERR}Doc-tests fixture\n"),
                &[],
            )
            .context("one completed case")?,
        );
        let base = CargoWitness::Cases(read(FAIL, false).context("failure")?);
        let other = CargoWitness::Cases(
            read(&FAIL.replace("classifies_boundary", "other"), false).context("other failure")?,
        );
        let unrelated_harness = CargoWitness::Cases(
            libtest_cases(FAIL, false, "Running tests/unrelated.rs (other)", &[])
                .context("unrelated target")?,
        );
        assert!(!unrelated_harness.comparable_to(&head));
        assert!(base.comparable_to(&head));
        assert!(!other.comparable_to(&head));
        assert!(!CargoWitness::Unproven.comparable_to(&head));
        Ok(())
    }

    fn cargo_test_task() -> FocusedTestTask {
        let spec = ProofCommandSpec {
            argv: vec![
                "cargo".to_owned(),
                "test".to_owned(),
                "--locked".to_owned(),
                "classifies_boundary".to_owned(),
            ],
            env: BTreeMap::new(),
        };
        FocusedTestTask {
            id: "proof-rust-001".to_owned(),
            file: "src/lib.rs".to_owned(),
            test_name: Some("classifies_boundary".to_owned()),
            mode: FocusedProofMode::RedGreen,
            command_specs: Some(FocusedTestCommandSpecs {
                head: spec.clone(),
                base_plus_tests: spec,
            }),
            timeout_sec: Some(60),
            required: false,
            requested_by: vec!["tests".to_owned()],
            request_ids: vec!["proof-rust-001".to_owned()],
        }
    }

    #[test]
    fn cargo_only_exempts_explicit_unit_and_doc_harnesses_from_input_comparison() {
        for (label, required) in [
            ("unittests src/lib.rs", false),
            ("Doc-tests example", false),
            ("tests/boundary.rust", true),
            ("tests/boundary", true),
            ("qa/test.case", true),
            ("packages/core/tests/api.rs", true),
        ] {
            let cases = CargoWitness::Cases(BTreeSet::from([(label.to_owned(), "ok".to_owned())]));
            assert_eq!(cases.integration_root(), required.then_some(label));
        }
    }

    #[test]
    fn integration_scope_requires_one_observed_changed_harness_and_equal_commands() {
        let spec = |args: &str| ProofCommandSpec {
            argv: args.split_whitespace().map(str::to_owned).collect(),
            env: BTreeMap::new(),
        };
        let diff = test_diff();
        let harness = "tests/lib.rs";
        let mut cases = BTreeSet::from([(harness.to_owned(), "checks".to_owned())]);
        let witness = CargoWitness::Cases(cases.clone());
        let valid = spec("cargo test --locked --offline --test lib checks");
        assert!(is_cargo_test(&spec(
            "cargo test --package example --test lib"
        )));
        assert!(is_cargo_test(&spec("cargo test --test=lib")));
        assert!(is_cargo_test(&spec("cargo test --locked checks")));
        assert_eq!(witness.integration_root(), Some(harness));
        assert!(witness.only_harness(harness));
        assert!(!is_cargo_test(&spec("other test --test lib")));
        for cmd in [
            valid.clone(),
            spec("cargo test --test=lib checks -- --exact"),
        ] {
            assert_eq!(
                witness.changed_integration_test(&cmd, &cmd, &diff),
                Some(harness)
            );
        }
        for args in [
            "cargo test --lib checks",
            "cargo test checks",
            "cargo test --test wrong",
            "cargo test --workspace --test lib",
            "cargo test -p other --test lib",
            "cargo test --lib --test lib",
            "cargo test --test lib --test lib",
            "cargo test --test lib --all-targets",
            "cargo test --test lib --tests",
            "cargo test --test ../lib",
            "cargo test -- --test lib",
            "cargo test --test",
            "cargo test --test=lib --test other",
            "other test --test lib",
        ] {
            let cmd = spec(args);
            assert_eq!(
                witness.changed_integration_test(&cmd, &cmd, &diff),
                None,
                "{args}"
            );
        }
        let mut different = valid.clone();
        different.env.insert("DIFFERENT".into(), "1".into());
        assert_eq!(
            witness.changed_integration_test(&valid, &different, &diff),
            None
        );
        assert_eq!(
            witness.changed_integration_test(&valid, &spec("cargo test --test lib"), &diff),
            None
        );
        cases.insert(("tests/other.rs".to_owned(), "checks".to_owned()));
        for missing in [
            CargoWitness::NotApplicable,
            CargoWitness::Unproven,
            CargoWitness::Cases(cases),
        ] {
            assert_eq!(
                missing.changed_integration_test(&valid, &valid, &diff),
                None
            );
        }
        let unchanged = DiffContext {
            changed_files: vec![],
            ..diff
        };
        assert_eq!(
            witness.changed_integration_test(&valid, &valid, &unchanged),
            None
        );
    }

    #[test]
    fn changed_test_module_needs_one_offline_exact_case_in_one_harness() -> Result<()> {
        let path = "tests/cli/checks.rs";
        let mut diff = test_diff();
        diff.changed_files = vec!["src/lib.rs".into(), path.into()];
        let spec = |args: &str| ProofCommandSpec {
            argv: args.split_whitespace().map(str::to_owned).collect(),
            env: BTreeMap::new(),
        };
        let case = ("tests/cli.rs".to_owned(), "checks::answer".to_owned());
        let witness = CargoWitness::Cases(BTreeSet::from([case.clone()]));
        for flags in ["--locked --offline", "--offline --locked"] {
            let command = format!("cargo test {flags} --test cli checks::answer -- --exact");
            let cmd = focused_cargo_test_command_spec(&command)
                .context("broker refused explicit locked test")?;
            assert_eq!(
                named_test_module(&cmd, &diff),
                Some(("tests/cli.rs".into(), "checks::answer", path))
            );
            assert_eq!(witness.changed_test_module(&cmd, &diff), Some(path));
        }
        let frozen = "cargo test --frozen --test cli checks::answer -- --exact";
        assert!(focused_cargo_test_command_spec(frozen).is_none());
        for args in [
            frozen,
            "cargo test --offline --test cli checks::answer -- --exact",
            "cargo test --locked --test cli checks::answer -- --exact",
            "cargo test --locked --offline --test cli checks::answer",
            "cargo test --locked --offline --package other --test cli checks::answer -- --exact",
            "cargo test --locked --offline --test cli checks::answer -- --exact --ignored",
            "cargo test --locked --offline --test cli checks::different -- --exact",
            "cargo test --locked --offline --test cli checks::other::answer -- --exact",
            "cargo test --locked --offline --test cli ../checks::answer -- --exact",
            "cargo test --locked --offline --test other checks::answer -- --exact",
        ] {
            assert_eq!(
                witness.changed_test_module(&spec(args), &diff),
                None,
                "{args}"
            );
        }
        let mut cmd = spec("cargo test --locked --offline --test cli checks::answer -- --exact");
        let other = ("tests/other.rs".to_owned(), case.1.clone());
        for cases in [vec![other.clone()], vec![case, other]] {
            assert_eq!(
                CargoWitness::Cases(cases.into_iter().collect()).changed_test_module(&cmd, &diff),
                None
            );
        }
        for extra in [
            "tests/cli.rs",
            "tests/cli/helper.rs",
            "fixtures/data",
            "test/common",
        ] {
            let mut changed = diff.clone();
            changed.changed_files.push(extra.into());
            assert_eq!(named_test_module(&cmd, &changed), None, "{extra}");
        }
        cmd.env.insert("VAR".into(), "altered".into());
        assert_eq!(witness.changed_test_module(&cmd, &diff), None);
        Ok(())
    }

    #[test]
    fn explicit_cargo_integration_runs_the_changed_test_on_unmodified_base_code() -> Result<()> {
        compare_integration_test(IntegrationCase::Repair)
    }

    #[test]
    fn changed_external_expectation_cannot_turn_a_failure_into_a_repair() -> Result<()> {
        compare_integration_test(IntegrationCase::External)
    }

    #[test]
    fn updating_the_fixture_and_index_after_compilation_cannot_prove_a_repair() -> Result<()> {
        compare_integration_test(IntegrationCase::Refresh)
    }

    #[test]
    fn ordinary_package_command_compares_the_compiler_inputs_on_the_admitted_base() -> Result<()> {
        compare_integration_test(IntegrationCase::Package)
    }

    #[test]
    fn fixture_used_by_base_library_cannot_be_transplanted_as_a_test_change() -> Result<()> {
        compare_integration_test(IntegrationCase::ProductionFixture)
    }

    #[test]
    fn a_changed_dev_dependency_cannot_supply_a_different_test_expectation() -> Result<()> {
        compare_integration_test(IntegrationCase::TestDependency)
    }

    #[test]
    fn an_untracked_lockfile_cannot_establish_the_selected_dependencies() -> Result<()> {
        compare_integration_test(IntegrationCase::UntrackedLock)
    }

    enum IntegrationCase {
        Repair,
        External,
        Refresh,
        Package,
        ProductionFixture,
        TestDependency,
        UntrackedLock,
    }

    fn compare_integration_test(case: IntegrationCase) -> Result<()> {
        let external = matches!(
            case,
            IntegrationCase::External | IntegrationCase::Refresh | IntegrationCase::Package
        );
        let refresh = matches!(case, IntegrationCase::Refresh);
        let package = matches!(case, IntegrationCase::Package);
        let shared = matches!(case, IntegrationCase::ProductionFixture);
        let dependency = matches!(case, IntegrationCase::TestDependency);
        let repo = tempfile::tempdir()?;
        let root = repo.path();
        let out = tempfile::tempdir()?;
        // Same process outcomes. A changed expectation or a production
        // dependency hidden in the test tree can manufacture a failing base.
        same_file_fix_and_test_repo(root)?;
        let commit = |message: &str| -> Result<String> {
            run_test_command(root, "git", &["add", "-A"])?;
            run_test_command(
                root,
                "git",
                &["-c", "commit.gpgsign=false", "commit", "-m", message],
            )?;
            Ok(
                git_text_owned(root, &["rev-parse".to_owned(), "HEAD".to_owned()])?
                    .trim()
                    .to_owned(),
            )
        };
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname='example'\nversion='0.1.0'\nedition='2021'\n",
        )?;
        fs::write(root.join("src/lib.rs"), BASE_SOURCE)?;
        if external {
            fs::write(
                root.join("src/test_support.rs"),
                "pub const LIMIT: u8 = 9;\n",
            )?;
        }
        if shared {
            // Both commits return high for 10. Only the accidental transplant
            // of the new threshold (10) into the old comparison (>) is red.
            fs::create_dir_all(root.join("tests/common"))?;
            fs::write(
                root.join("tests/common/mod.rs"),
                "pub const LIMIT: u8 = 9;\n",
            )?;
            let source = format!(
                "#[path = \"../tests/common/mod.rs\"] mod shared;\n{}",
                BASE_SOURCE.replace("value > 10", "value > shared::LIMIT")
            );
            fs::write(root.join("src/lib.rs"), source)?;
        }
        if dependency {
            let manifest = root.join("Cargo.toml");
            let original = fs::read_to_string(&manifest)?;
            fs::write(
                manifest,
                format!("{original}\n[dev-dependencies]\nsupport={{path='crates/support'}}\n"),
            )?;
            fs::create_dir_all(root.join("crates/support/src"))?;
            fs::write(
                root.join("crates/support/Cargo.toml"),
                "[package]\nname='support'\nversion='0.1.0'\nedition='2021'\n",
            )?;
            fs::write(
                root.join("crates/support/src/lib.rs"),
                "pub const LIMIT: u8 = 10;\n",
            )?;
        }
        let untracked = matches!(case, IntegrationCase::UntrackedLock);
        if !untracked {
            run_test_command(root, "cargo", &["generate-lockfile", "--offline"])?;
        }
        let base = commit("package")?;
        fs::create_dir_all(root.join("tests/common"))?;
        let (module, helper, limit) = if dependency {
            // Production stays identical. Only the helper supplies 11 on
            // the head and 10 on the unmodified baseline.
            ("use support as common;", "crates/support/src/lib.rs", 11)
        } else if external {
            (
                r#"#[cfg_attr(test, path = "../src/test_support.rs")] mod common;"#,
                "src/test_support.rs",
                11,
            )
        } else {
            fs::write(root.join("src/lib.rs"), HEAD_SOURCE)?;
            ("mod common;", "tests/common/mod.rs", 10)
        };
        fs::write(
            root.join(helper),
            format!("pub const LIMIT: u8 = {limit};\n"),
        )?;
        let update = if refresh {
            r#"std::fs::write("src/test_support.rs", "pub const LIMIT: u8 = 11;\n").unwrap();
    assert!(std::process::Command::new("git").args(["add", "src/test_support.rs"]).status().unwrap().success());"#
        } else {
            ""
        };
        fs::write(
            root.join("tests/boundary.rs"),
            format!(
                r#"{module}
#[test]
fn classifies_boundary() {{ {update} assert_eq!(example::classify(common::LIMIT), "high"); }}
"#
            ),
        )?;
        // This module mixes production code with tests, so a general
        // base-plus-tests request must still refuse to import the file.
        if !package {
            fs::write(root.join("src/mixed.rs"), HEAD_SOURCE)?;
        }
        let head = commit("fix and tests")?;
        let diff = DiffContext::from_git(root, &base, &head)?;
        let general = base_plus_tests_selection(root, &diff)?;
        if package {
            assert!(general.refusal.is_none());
        } else {
            assert!(
                general
                    .refusal
                    .as_deref()
                    .is_some_and(|s| s.contains("src/mixed.rs"))
            );
        }
        let mut task = cargo_test_task();
        let mut spec = ProofCommandSpec {
            argv: [
                "cargo",
                "test",
                "--offline",
                "--test",
                "boundary",
                "classifies_boundary",
            ]
            .map(str::to_owned)
            .to_vec(),
            env: BTreeMap::new(),
        };
        if package {
            spec.argv
                .splice(3..3, ["--package".to_owned(), "example".to_owned()]);
        }
        task.command_specs = Some(FocusedTestCommandSpecs {
            head: spec.clone(),
            base_plus_tests: spec,
        });
        task.file = "cargo-test:boundary".to_owned();
        // Pin the admitted baseline even if its display ref advances all
        // the way to the fixed commit before the broker runs the comparison.
        run_test_command(root, "git", &["branch", "baseline", &diff.base])?;
        let admitted_diff = DiffContext::from_git(root, "baseline", "HEAD")?;
        let admission = crate::admit_revision(
            root,
            "baseline",
            "HEAD",
            None,
            &admitted_diff.changed_files,
            &admitted_diff.patch,
        )?;
        let recorder =
            TaskLedgerRecorder::new(&RevisionRef::from_admission(&admission), &Instant::now())?;
        let ledger = ProofTaskLedger::for_run(recorder, &admission)?;
        run_test_command(root, "git", &["branch", "-f", "baseline", &diff.head])?;
        let result = run_focused_red_green_proof_tasks_with_runner(
            root,
            out.path(),
            &admitted_diff,
            &Profile::default(),
            &test_run_args(out.path().to_owned()),
            ProofBudget {
                max_focused_test_files: 1,
                max_focused_tests: 1,
                per_command_timeout_sec: 60,
                max_total_seconds: 120,
            },
            vec![task],
            Some(&ledger),
            ProofExecutionPhase::ModelRequest,
            run_command_to_files_with_spawn_observer,
            prepare_base_plus_tests_worktree,
        )?;
        let receipt = result
            .proof_receipts
            .first()
            .context("missing integration proof")?;
        assert_eq!(receipt.commands.len(), 2);
        assert_eq!(receipt.commands[0].exit_code, Some(0));
        assert_eq!(receipt.commands[1].exit_code, Some(101));
        assert!(!out.path().join("proof-worktrees/base-plus-tests").exists());
        let selection: serde_json::Value = serde_json::from_slice(&fs::read(
            out.path()
                .join(&receipt.commands[1].stderr)
                .with_file_name("base-plus-tests-selection.json"),
        )?)?;
        assert_eq!(selection["base"], diff.base);
        assert_eq!(selection["head"], diff.head);
        let mut inputs = Vec::new();
        for command in &receipt.commands {
            let bytes = fs::read(
                out.path()
                    .join(&command.stderr)
                    .with_file_name("cargo-test-inputs.json"),
            )?;
            assert_eq!(command.cargo_test_inputs_sha256, Some(sha256_hex(&bytes)));
            let row: serde_json::Value = serde_json::from_slice(&bytes)?;
            assert_eq!(row["target"], "tests/boundary.rs");
            if untracked {
                assert!(row["inputs"].is_null());
                assert_eq!(receipt.result, "test_execution_unproven");
                assert!(
                    receipt.reason.contains("untracked Cargo selection input"),
                    "{receipt:?}"
                );
                continue;
            }
            if refresh && command.side == "base-plus-tests" {
                assert!(row["inputs"].is_null());
                assert_eq!(receipt.result, "test_execution_unproven");
                assert!(receipt.reason.contains("pre-command tree"), "{receipt:?}");
                return Ok(());
            }
            assert!(row["production_inputs"]["Cargo.toml"].is_string());
            for stream in ["stdout", "stderr"] {
                let path = out
                    .path()
                    .join(&command.stderr)
                    .with_file_name(format!("{stream}.txt"));
                assert_eq!(
                    row[format!("{stream}_sha256")],
                    sha256_hex(&fs::read(path)?)
                );
            }
            inputs.push(
                row["inputs"][helper]
                    .as_str()
                    .context("missing test helper")?
                    .to_owned(),
            );
        }
        if untracked {
            return Ok(());
        }
        if external || dependency {
            assert_ne!(inputs[0], inputs[1]);
            assert_eq!(receipt.result, "test_execution_unproven");
            assert!(receipt.reason.contains(&format!("{helper} differs")));
            return Ok(());
        }
        assert_eq!(inputs[0], inputs[1]);
        if shared {
            assert_eq!(receipt.result, "test_execution_unproven", "{receipt:?}");
            assert!(
                receipt
                    .reason
                    .contains("production input tests/common/mod.rs")
            );
            return Ok(());
        }
        assert_eq!(receipt.result, "discriminating", "{receipt:?}");
        let patch = fs::read_to_string(out.path().join("proof/base-plus-tests.patch"))?;
        assert!(patch.contains("tests/boundary.rs") && patch.contains("tests/common/mod.rs"));
        assert!(!patch.contains("src/lib.rs") && !patch.contains("src/mixed.rs"));
        assert!(!out.path().join("proof-worktrees/base-plus-tests").exists());
        fs::write(
            root.join("tests/boundary.rs"),
            "// changed locally after review\n",
        )?;
        let drift = prepare_base_plus_tests_worktree(
            root,
            out.path(),
            BasePlusTestsRequest {
                diff: &diff,
                proof_id: None,
                head_witness: None,
                cargo_integration: Some("tests/boundary.rs"),
                allow_test_tree_only: true,
            },
        );
        assert!(drift.is_err_and(|e| e.to_string().contains("differs from the reviewed file")));
        assert!(!out.path().join("proof-worktrees/base-plus-tests").exists());
        Ok(())
    }

    /// A Rust unit test that lives beside the fix it pins must come out
    /// `discriminating`. Selecting whole files by path prefix could only either
    /// carry the fix into the base run or leave the new test out of it, and both
    /// spellings report a false `non_discriminating`.
    #[test]
    fn same_file_rust_unit_test_discriminates_against_its_own_fix() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let diff = same_file_fix_and_test_repo(repo.path())?;
        let out = repo.path().join("out");
        let args = test_run_args(out.clone());
        let mut observed = Vec::<(bool, bool)>::new();

        let result = run_focused_red_green_proof_tasks_with_runner(
            repo.path(),
            &out,
            &diff,
            &Profile::default(),
            &args,
            ProofBudget {
                max_focused_test_files: 2,
                max_focused_tests: 2,
                per_command_timeout_sec: 300,
                max_total_seconds: 600,
            },
            vec![cargo_test_task()],
            None,
            ProofExecutionPhase::ModelRequest,
            |root, _argv, _env, _timeout, stdout, stderr, _observe_process| {
                // Stand in for `cargo test classifies_boundary`: the new test
                // only passes where the production fix is present.
                let source = fs::read_to_string(root.join("src/lib.rs"))?;
                let has_test = source.contains("fn classifies_boundary");
                let has_fix = source.contains("value >= 10");
                observed.push((has_test, has_fix));
                let success = !has_test || has_fix;
                fs::write(stdout, if success { PASS } else { FAIL })?;
                fs::write(stderr, LIBTEST_FIXTURE_STDERR)?;
                Ok(CommandStatus {
                    exit_code: Some(i32::from(!success)),
                    timed_out: false,
                    success,
                    reason: "completed".to_owned(),
                    duration_ms: 7,
                })
            },
            prepare_base_plus_tests_worktree,
        )?;

        // HEAD carries fix and test; base+tests carries the test alone.
        assert_eq!(observed, vec![(true, true), (true, false)]);
        let receipt = result
            .proof_receipts
            .first()
            .ok_or_else(|| anyhow::anyhow!("expected one proof receipt"))?;
        assert_eq!(receipt.result, "discriminating", "{receipt:?}");
        assert_eq!(receipt.test_patch_mode, "base-plus-tests");
        let patch = fs::read_to_string(out.join("proof/base-plus-tests.patch"))?;
        assert!(patch.contains("fn classifies_boundary"), "{patch}");
        assert!(!patch.contains("value >= 10"), "{patch}");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn real_timeout_cannot_be_relabelled_as_decisive_proof() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let diff = same_file_fix_and_test_repo(repo.path())?;
        let out = repo.path().join("out");
        let mut task = cargo_test_task();
        task.mode = FocusedProofMode::HeadOnly;
        task.timeout_sec = Some(1);
        task.command_specs = Some(FocusedTestCommandSpecs {
            head: ProofCommandSpec {
                argv: vec!["sleep".to_owned(), "2".to_owned()],
                env: BTreeMap::new(),
            },
            base_plus_tests: ProofCommandSpec {
                argv: vec!["sleep".to_owned(), "2".to_owned()],
                env: BTreeMap::new(),
            },
        });
        let revision = RevisionRef {
            digest: "a".repeat(64),
            semantics: "candidate_head".to_owned(),
            reviewed_commit: diff.head.clone(),
        };
        let recorder = TaskLedgerRecorder::new(&revision, &Instant::now())?;
        let ledger = ProofTaskLedger::new(recorder.clone());
        let result = run_focused_red_green_proof_tasks_with_runner(
            repo.path(),
            &out,
            &diff,
            &Profile::default(),
            &test_run_args(out.clone()),
            ProofBudget {
                max_focused_test_files: 2,
                max_focused_tests: 2,
                per_command_timeout_sec: 1,
                max_total_seconds: 10,
            },
            vec![task],
            Some(&ledger),
            ProofExecutionPhase::ModelRequest,
            run_command_to_files_with_spawn_observer,
            prepare_base_plus_tests_worktree,
        )?;
        let receipt = result
            .proof_receipts
            .first()
            .ok_or_else(|| anyhow::anyhow!("missing native timeout receipt"))?;
        assert_eq!(receipt.result, "timed_out");
        assert_eq!(receipt.commands.len(), 1);
        assert_eq!(receipt.commands[0].status, "timed_out");
        assert!(receipt.commands[0].timed_out);
        assert_eq!(
            required_proof_receipt_class(receipt),
            RequiredProofClass::Failed
        );
        fs::create_dir_all(out.join("review"))?;
        let mut published = receipt.clone();
        published.revision = Some(revision);
        for label in [
            "head_failed",
            "head_passed",
            "discriminating",
            "non_discriminating",
        ] {
            let mut contradictory = receipt.clone();
            contradictory.result = label.to_owned();
            assert_eq!(
                required_proof_receipt_class(&contradictory),
                RequiredProofClass::Failed
            );
            let mut invalid_publication = published.clone();
            invalid_publication.result = label.to_owned();
            fs::write(
                out.join("review/proof_receipts.json"),
                serde_json::to_vec(&vec![invalid_publication])?,
            )?;
            let error = ledger
                .reconcile_published_receipts(&out)
                .err()
                .ok_or_else(|| anyhow::anyhow!("contradictory ledger publication was accepted"))?;
            assert!(
                error
                    .to_string()
                    .contains("contradictory completion metadata")
            );

            assert!(
                !proof_receipt_is_test_proof_result(&contradictory),
                "{label}"
            );
            assert!(
                !proof_receipt_is_public_test_proof_result(&contradictory),
                "{label}"
            );
            assert!(proof_receipt_is_missing_evidence(&contradictory), "{label}");
            assert_eq!(
                witness_status_for_proof_receipt(&contradictory),
                "needs-witness"
            );
            let mut summary = String::new();
            render_proof_receipt_summary(&mut summary, &contradictory);
            assert!(
                summary.contains("Focused proof has contradictory completion metadata; evidence remains incomplete."),
                "{label}: {summary}"
            );
            assert!(!summary.contains("current failure"), "{summary}");
            assert!(!summary.contains("discriminates the patch"), "{summary}");
            let body = render_review_body(
                "controlled-timeout",
                &crate::tests::test_plan(Vec::new()),
                &diff,
                &[],
                &[] as &[SensorEvidenceIssue],
                &[] as &[ModelEvidenceIssue],
                &[] as &[ReviewInlineComment],
                &[] as &[SummaryOnlyFinding],
                &[] as &[Observation],
                std::slice::from_ref(&contradictory),
                60_000,
                ReviewBodyAudience::PullRequest,
            );
            assert!(
                !body.contains("Needs focused proof failure resolved"),
                "{body}"
            );
            assert!(!body.contains("current failure"), "{body}");
            assert!(!body.contains("discriminates the patch"), "{body}");
        }
        for side in ["head", "base-plus-tests"] {
            for (status, timed_out) in [
                ("timed_out", false),
                ("passed", true),
                ("skipped", false),
                ("unknown", false),
            ] {
                let mut invalid = receipt.clone();
                invalid.result = "discriminating".to_owned();
                invalid.commands[0].side = side.to_owned();
                invalid.commands[0].status = status.to_owned();
                invalid.commands[0].timed_out = timed_out;
                assert_eq!(
                    required_proof_receipt_class(&invalid),
                    RequiredProofClass::Failed
                );
                assert!(!proof_receipt_is_test_proof_result(&invalid));
                assert!(!proof_receipt_is_public_test_proof_result(&invalid));
                assert_eq!(witness_status_for_proof_receipt(&invalid), "needs-witness");
            }
        }
        fs::write(
            out.join("review/proof_receipts.json"),
            serde_json::to_vec(&vec![published])?,
        )?;
        ledger.reconcile_published_receipts(&out)?;
        let inputs = recorder.inputs()?;
        assert!(inputs.iter().any(|input| matches!(
            input.event,
            TaskEvent::ProcessFinished {
                disposition: TaskTerminalDisposition::TimedOut,
                ..
            }
        )));
        assert!(
            inputs
                .iter()
                .any(|input| matches!(input.event, TaskEvent::ResourcesReleased { .. }))
        );
        assert!(!inputs.iter().any(|input| matches!(
            input.event,
            TaskEvent::ProcessFinished {
                disposition: TaskTerminalDisposition::DeterministicFailure,
                ..
            }
        )));
        // Actual completed nonzero execution remains code failure, and a
        // completed zero exit remains a passing HEAD, unlike the killed child.
        for (argv, expected) in [
            (
                vec!["sh".to_owned(), "-c".to_owned(), "exit 7".to_owned()],
                "head_failed",
            ),
            (vec!["true".to_owned()], "head_passed"),
        ] {
            let mut completed_task = cargo_test_task();
            completed_task.mode = FocusedProofMode::HeadOnly;
            let spec = ProofCommandSpec {
                argv,
                env: BTreeMap::new(),
            };
            completed_task.command_specs = Some(FocusedTestCommandSpecs {
                head: spec.clone(),
                base_plus_tests: spec,
            });
            let completed = run_focused_red_green_proof_tasks_with_runner(
                repo.path(),
                &out,
                &diff,
                &Profile::default(),
                &test_run_args(out.clone()),
                ProofBudget {
                    max_focused_test_files: 2,
                    max_focused_tests: 2,
                    per_command_timeout_sec: 1,
                    max_total_seconds: 10,
                },
                vec![completed_task],
                None,
                ProofExecutionPhase::ModelRequest,
                run_command_to_files_with_spawn_observer,
                prepare_base_plus_tests_worktree,
            )?;
            let proof = completed
                .proof_receipts
                .first()
                .ok_or_else(|| anyhow::anyhow!("missing completed proof"))?;
            assert_eq!(proof.result, expected);
            assert!(proof_receipt_is_test_proof_result(proof));
            assert_eq!(witness_status_for_proof_receipt(proof), "tool-confirmed");
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cargo_cannot_earn_credit_from_an_unsupported_base_checkout() -> Result<()> {
        use std::os::unix::ffi::OsStrExt;

        let repo = tempfile::tempdir()?;
        let diff = same_file_fix_and_test_repo(repo.path())?;
        // A usable-looking --out can lead to an unsupported checkout via
        // either the output directory or the worktree directory.
        for (name, nested, diagnostic) in [
            (&b"packet-\xff"[..], false, "UTF-8"),
            (b"packet-\xff", true, "UTF-8"),
            (b"packet:probe", false, "search path"),
            (b"packet:probe", true, "search path"),
        ] {
            let packet = tempfile::tempdir()?;
            let physical = packet.path().join(std::ffi::OsStr::from_bytes(name));
            fs::create_dir(&physical)?;
            let out = packet.path().join("out");
            if nested {
                fs::create_dir(&out)?;
                std::os::unix::fs::symlink(&physical, out.join("proof-worktrees"))?;
            } else {
                std::os::unix::fs::symlink(&physical, &out)?;
            }
            let mut calls = 0;
            let result = run_focused_red_green_proof_tasks_with_runner(
                repo.path(),
                &out,
                &diff,
                &Profile::default(),
                &test_run_args(out.clone()),
                ProofBudget {
                    max_focused_test_files: 1,
                    max_focused_tests: 1,
                    per_command_timeout_sec: 60,
                    max_total_seconds: 120,
                },
                vec![cargo_test_task()],
                None,
                ProofExecutionPhase::ModelRequest,
                |_, _, _, _, stdout, stderr, _| {
                    calls += 1;
                    fs::write(stderr, LIBTEST_FIXTURE_STDERR)?;
                    fs::write(stdout, if calls == 1 { PASS } else { FAIL })?;
                    Ok(CommandStatus {
                        exit_code: Some(if calls == 1 { 0 } else { 101 }),
                        timed_out: false,
                        success: calls == 1,
                        reason: "completed".to_owned(),
                        duration_ms: 1,
                    })
                },
                prepare_base_plus_tests_worktree,
            )?;

            let receipt = &result.proof_receipts[0];
            assert_eq!(receipt.result, "base_patch_failed", "{receipt:?}");
            assert!(receipt.reason.contains(diagnostic) && receipt.reason.contains("--out"));
            assert_eq!(calls, 1);
            assert_eq!(receipt.commands[1].status, "skipped");
            assert!(!proof_receipt_is_test_proof_result(receipt));
            assert!(!out.join("proof-worktrees/base-plus-tests").exists());
            assert!(proof_receipt_is_missing_evidence(receipt));
        }
        Ok(())
    }

    /// The refusal path: an unbuildable base+tests patch must be reported as
    /// `base_patch_failed`, never as a verdict about the tests.
    #[test]
    fn unbuildable_base_plus_tests_patch_reports_base_patch_failed() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let diff = same_file_fix_and_test_repo(repo.path())?;
        let out = repo.path().join("out");
        let args = test_run_args(out.clone());

        let result = run_focused_red_green_proof_tasks_with_runner(
            repo.path(),
            &out,
            &diff,
            &Profile::default(),
            &args,
            ProofBudget {
                max_focused_test_files: 2,
                max_focused_tests: 2,
                per_command_timeout_sec: 300,
                max_total_seconds: 600,
            },
            vec![cargo_test_task()],
            None,
            ProofExecutionPhase::ModelRequest,
            |_root, _argv, _env, _timeout, stdout, stderr, _observe_process| {
                fs::write(stdout, PASS)?;
                fs::write(stderr, LIBTEST_FIXTURE_STDERR)?;
                Ok(CommandStatus {
                    exit_code: Some(0),
                    timed_out: false,
                    success: true,
                    reason: "completed".to_owned(),
                    duration_ms: 7,
                })
            },
            |_root, _out, _diff| anyhow::bail!("classification refused"),
        )?;

        let receipt = result
            .proof_receipts
            .first()
            .ok_or_else(|| anyhow::anyhow!("expected one proof receipt"))?;
        assert_eq!(receipt.result, "base_patch_failed", "{receipt:?}");
        assert!(
            receipt.reason.contains("classification refused"),
            "{receipt:?}"
        );
        Ok(())
    }

    /// A base+tests command terminated by an infrastructure kill reports no
    /// exit code, so it must withhold deterministic red/green credit, while a
    /// genuine nonzero exit keeps discriminating exactly as before.
    #[test]
    fn signal_terminated_base_command_cannot_grant_discriminating_credit() -> Result<()> {
        for (base_exit_code, expected_result, expected_credit) in [
            (None, "terminated_without_exit_code", false),
            (Some(7), "discriminating", true),
        ] {
            let repo = tempfile::tempdir()?;
            let diff = same_file_fix_and_test_repo(repo.path())?;
            let out = repo.path().join("out");
            let mut command_calls = 0_usize;

            let result = run_focused_red_green_proof_tasks_with_runner(
                repo.path(),
                &out,
                &diff,
                &Profile::default(),
                &test_run_args(out.clone()),
                ProofBudget {
                    max_focused_test_files: 2,
                    max_focused_tests: 2,
                    per_command_timeout_sec: 300,
                    max_total_seconds: 600,
                },
                vec![cargo_test_task()],
                None,
                ProofExecutionPhase::ModelRequest,
                |_root, _argv, _env, _timeout, stdout, stderr, observe_process| {
                    command_calls += 1;
                    observe_process(CommandProcessObservation::Spawned);
                    fs::write(stdout, if command_calls == 1 { PASS } else { FAIL })?;
                    fs::write(stderr, LIBTEST_FIXTURE_STDERR)?;
                    if command_calls == 1 {
                        return Ok(CommandStatus {
                            exit_code: Some(0),
                            timed_out: false,
                            success: true,
                            reason: "completed".to_owned(),
                            duration_ms: 7,
                        });
                    }
                    Ok(CommandStatus {
                        exit_code: base_exit_code,
                        timed_out: false,
                        success: false,
                        reason: match base_exit_code {
                            Some(code) => format!("exit code {code}"),
                            None => "process terminated without an exit code: signal: 9 (SIGKILL)"
                                .to_owned(),
                        },
                        duration_ms: 7,
                    })
                },
                prepare_base_plus_tests_worktree,
            )?;

            let receipt = result
                .proof_receipts
                .first()
                .ok_or_else(|| anyhow::anyhow!("expected one proof receipt"))?;
            assert_eq!(receipt.result, expected_result, "{receipt:?}");
            assert_eq!(receipt.commands.len(), 2);
            assert_eq!(receipt.commands[1].exit_code, base_exit_code);
            assert_eq!(
                proof_receipt_is_test_proof_result(receipt),
                expected_credit,
                "{receipt:?}"
            );
            assert_eq!(proof_receipt_is_missing_evidence(receipt), !expected_credit);
            assert_eq!(
                witness_status_for_proof_receipt(receipt),
                if expected_credit {
                    "tool-confirmed"
                } else {
                    "needs-witness"
                }
            );
            assert_eq!(
                required_proof_receipt_class(receipt),
                if expected_credit {
                    RequiredProofClass::Passed
                } else {
                    RequiredProofClass::Skipped
                }
            );
            if !expected_credit {
                let mut summary = String::new();
                render_missing_proof_receipt_summary(&mut summary, receipt);
                assert!(
                    summary.contains("terminated without an exit code")
                        && summary.contains("no established test verdict"),
                    "{summary}"
                );
            }
        }
        Ok(())
    }

    /// A HEAD command terminated without an exit code must not earn
    /// `head_failed` credit in either producer, and the red/green producer
    /// must not launch base+tests after an unverified HEAD termination.
    #[test]
    fn signal_terminated_head_command_cannot_grant_head_failed_credit() -> Result<()> {
        for mode in [FocusedProofMode::HeadOnly, FocusedProofMode::RedGreen] {
            for (head_exit_code, expected_result) in [
                (None, "terminated_without_exit_code"),
                (Some(7), "head_failed"),
            ] {
                let repo = tempfile::tempdir()?;
                let diff = same_file_fix_and_test_repo(repo.path())?;
                let out = repo.path().join("out");
                let mut task = cargo_test_task();
                task.mode = mode;
                let mut command_calls = 0_usize;

                let result = run_focused_red_green_proof_tasks_with_runner(
                    repo.path(),
                    &out,
                    &diff,
                    &Profile::default(),
                    &test_run_args(out.clone()),
                    ProofBudget {
                        max_focused_test_files: 2,
                        max_focused_tests: 2,
                        per_command_timeout_sec: 300,
                        max_total_seconds: 600,
                    },
                    vec![task],
                    None,
                    ProofExecutionPhase::ModelRequest,
                    |_root, _argv, _env, _timeout, stdout, stderr, observe_process| {
                        command_calls += 1;
                        observe_process(CommandProcessObservation::Spawned);
                        fs::write(stdout, FAIL)?;
                        fs::write(stderr, LIBTEST_FIXTURE_STDERR)?;
                        Ok(CommandStatus {
                            exit_code: head_exit_code,
                            timed_out: false,
                            success: false,
                            reason: match head_exit_code {
                                Some(code) => format!("exit code {code}"),
                                None => {
                                    "process terminated without an exit code: signal: 9 (SIGKILL)"
                                        .to_owned()
                                }
                            },
                            duration_ms: 7,
                        })
                    },
                    prepare_base_plus_tests_worktree,
                )?;

                let receipt = result
                    .proof_receipts
                    .first()
                    .ok_or_else(|| anyhow::anyhow!("expected one proof receipt"))?;
                assert_eq!(receipt.result, expected_result, "{receipt:?}");
                assert_eq!(
                    command_calls, 1,
                    "a terminated HEAD must not launch base+tests"
                );
                assert_eq!(receipt.commands[0].exit_code, head_exit_code);
                assert_eq!(
                    proof_receipt_is_test_proof_result(receipt),
                    head_exit_code.is_some()
                );
                assert_eq!(
                    witness_status_for_proof_receipt(receipt),
                    if head_exit_code.is_some() {
                        "tool-confirmed"
                    } else {
                        "needs-witness"
                    }
                );
            }
        }
        Ok(())
    }

    /// The shared process adapter must project a live self-terminating
    /// base+tests command as a failure with no exit code, and the red/green
    /// consumer must withhold discriminating credit for it.
    #[cfg(unix)]
    #[test]
    fn live_self_terminating_base_command_yields_no_discriminating_credit() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let diff = same_file_fix_and_test_repo(repo.path())?;
        let out = repo.path().join("out");
        let mut task = cargo_test_task();
        let head_spec = ProofCommandSpec {
            argv: vec!["sh".to_owned(), "-c".to_owned(), "exit 0".to_owned()],
            env: BTreeMap::new(),
        };
        let base_spec = ProofCommandSpec {
            argv: vec!["sh".to_owned(), "-c".to_owned(), "kill -TERM $$".to_owned()],
            env: BTreeMap::new(),
        };
        task.command_specs = Some(FocusedTestCommandSpecs {
            head: head_spec,
            base_plus_tests: base_spec,
        });

        let result = run_focused_red_green_proof_tasks_with_runner(
            repo.path(),
            &out,
            &diff,
            &Profile::default(),
            &test_run_args(out.clone()),
            ProofBudget {
                max_focused_test_files: 2,
                max_focused_tests: 2,
                per_command_timeout_sec: 300,
                max_total_seconds: 600,
            },
            vec![task],
            None,
            ProofExecutionPhase::ModelRequest,
            run_command_to_files_with_spawn_observer,
            prepare_base_plus_tests_worktree,
        )?;

        let receipt = result
            .proof_receipts
            .first()
            .ok_or_else(|| anyhow::anyhow!("expected one proof receipt"))?;
        assert_eq!(
            receipt.result, "terminated_without_exit_code",
            "{receipt:?}"
        );
        assert_eq!(receipt.commands[0].status, "passed");
        assert_eq!(receipt.commands[1].status, "failed");
        assert_eq!(receipt.commands[1].exit_code, None);
        assert!(!receipt.commands[1].timed_out);
        assert!(receipt.commands[1].reason.contains("without an exit code"));
        assert!(!proof_receipt_is_test_proof_result(receipt));
        assert_eq!(witness_status_for_proof_receipt(receipt), "needs-witness");
        Ok(())
    }

    #[test]
    fn base_worktree_cleanup_precedes_ledger_cleanup_completion() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let out = temp.path().join("out");
        let diff = test_diff();
        let task = cargo_test_task();
        let revision = RevisionRef {
            digest: "a".repeat(64),
            semantics: "candidate_head".to_owned(),
            reviewed_commit: "b".repeat(40),
        };
        let recorder = TaskLedgerRecorder::new(&revision, &Instant::now())?;
        let ledger = ProofTaskLedger::new(recorder.clone());
        let lease = ResourceLease {
            revision: Some(revision),
            schema: RESOURCE_LEASE_SCHEMA.to_owned(),
            id: format!("lease-{}", task.id),
            kind: "focused-test".to_owned(),
            consumer: task.id.clone(),
            status: "granted".to_owned(),
            reason: "fixture lease".to_owned(),
            cpu: 1,
            memory_mb: 512,
            disk_mb: 64,
            timeout_sec: 60,
            network: false,
            scratch: false,
            worktree: Some("fixture-worktree".to_owned()),
            command: None,
        };
        let base_root = temp.path().join("base-plus-tests");
        let prepared_base_root = base_root.clone();
        let mut cleanup_observed = false;

        let receipt = run_focused_red_green_proof_task_with_cleanup(
            temp.path(),
            &out,
            &diff,
            &task,
            60,
            &lease,
            Some(&ledger),
            ProofExecutionPhase::ModelRequest,
            &mut |_root, _argv, _env, _timeout, stdout, stderr, observe_process| {
                observe_process(CommandProcessObservation::Spawned);
                fs::write(stdout, PASS)?;
                fs::write(stderr, LIBTEST_FIXTURE_STDERR)?;
                Ok(CommandStatus {
                    exit_code: Some(0),
                    timed_out: false,
                    success: true,
                    reason: "completed".to_owned(),
                    duration_ms: 1,
                })
            },
            &mut move |_root, _out, _diff| {
                fs::create_dir_all(&prepared_base_root)?;
                Ok(prepared_base_root.clone())
            },
            &mut |_root, worktree| {
                ensure!(worktree.is_dir());
                let base_task_id = proof_command_task_id(&task.id, "base-plus-tests")?;
                let events = recorder
                    .inputs()?
                    .into_iter()
                    .filter(|input| input.task_id == base_task_id)
                    .map(|input| input.event)
                    .collect::<Vec<_>>();
                ensure!(
                    events
                        .iter()
                        .any(|event| matches!(event, TaskEvent::ProcessFinished { .. }))
                );
                ensure!(!events.iter().any(|event| matches!(
                    event,
                    TaskEvent::CleanupFinished { .. } | TaskEvent::ResourcesReleased { .. }
                )));
                fs::remove_dir_all(worktree)?;
                cleanup_observed = true;
                Ok(())
            },
        )?;

        ensure!(receipt.commands.len() == 2);
        ensure!(cleanup_observed);
        ensure!(!base_root.exists());
        let base_task_id = proof_command_task_id(&task.id, "base-plus-tests")?;
        let events = recorder
            .inputs()?
            .into_iter()
            .filter(|input| input.task_id == base_task_id)
            .map(|input| input.event)
            .collect::<Vec<_>>();
        ensure!(
            events
                .iter()
                .any(|event| matches!(event, TaskEvent::CleanupFinished { .. }))
        );
        ensure!(
            !events
                .iter()
                .any(|event| matches!(event, TaskEvent::ResourcesReleased { .. }))
        );
        Ok(())
    }

    #[test]
    fn unconfirmed_head_completion_prevents_base_plus_tests_launch() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let out = temp.path().join("out");
        let diff = test_diff();
        let task = cargo_test_task();
        let revision = RevisionRef {
            digest: "a".repeat(64),
            semantics: "candidate_head".to_owned(),
            reviewed_commit: "b".repeat(40),
        };
        let recorder = TaskLedgerRecorder::new(&revision, &Instant::now())?;
        let ledger = ProofTaskLedger::new(recorder.clone());
        let lease = ResourceLease {
            revision: None,
            schema: RESOURCE_LEASE_SCHEMA.to_owned(),
            id: format!("lease-{}", task.id),
            kind: "focused-test".to_owned(),
            consumer: task.id.clone(),
            status: "granted".to_owned(),
            reason: "fixture lease".to_owned(),
            cpu: 1,
            memory_mb: 512,
            disk_mb: 64,
            timeout_sec: 60,
            network: false,
            scratch: false,
            worktree: Some("fixture-worktree".to_owned()),
            command: None,
        };
        let mut command_calls = 0_usize;
        let mut prepare_called = false;

        let error = run_focused_red_green_proof_task(
            temp.path(),
            &out,
            &diff,
            &task,
            60,
            &lease,
            Some(&ledger),
            ProofExecutionPhase::ModelRequest,
            &mut |_root, _argv, _env, _timeout, _stdout, _stderr, observe_process| {
                command_calls += 1;
                observe_process(CommandProcessObservation::Spawned);
                observe_process(CommandProcessObservation::CompletionUnconfirmed);
                Err(anyhow::anyhow!("injected unconfirmed head cleanup"))
            },
            &mut |_root, _out, _diff| {
                prepare_called = true;
                Ok(temp.path().join("base-plus-tests"))
            },
        )
        .err()
        .context("unconfirmed head must fail the proof task")?;

        ensure!(format!("{error:#}").contains("completion remains unconfirmed"));
        ensure!(command_calls == 1);
        ensure!(!prepare_called);
        let inputs = recorder.inputs()?;
        ensure!(!inputs.iter().any(|input| {
            input.task_id.as_str().contains("base-plus-tests")
                || matches!(input.event, TaskEvent::ProcessFinished { .. })
                || matches!(input.event, TaskEvent::ResourcesReleased { .. })
        }));
        Ok(())
    }
}
