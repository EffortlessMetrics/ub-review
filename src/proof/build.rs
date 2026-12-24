//! Focused build proof execution under the broker runtime budget.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;

use crate::task_ledger::TaskNonExecutionDisposition;
use crate::*;

#[expect(
    clippy::too_many_arguments,
    reason = "tracked in policy/allow.toml#clippy-too-many-arguments-artifact-writers"
)]
pub(crate) fn run_focused_build_proof_tasks_with_runner<F>(
    root: &Path,
    out: &Path,
    diff: &DiffContext,
    profile: &Profile,
    args: &RunArgs,
    budget: ProofBudget,
    tasks: Vec<FocusedBuildTask>,
    task_ledger: Option<&ProofTaskLedger>,
    execution_phase: ProofExecutionPhase,
    mut runner: F,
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
{
    let mut receipts = Vec::new();
    let mut leases = Vec::new();
    let mut executed_tasks = 0_usize;
    let mut spent_seconds = 0_u64;
    let lease_budget = proof_lease_budget(profile)?;
    for task in tasks {
        let task_timeout_sec = focused_build_task_command_timeout(&task, budget);
        if args.dry_run {
            leases.push(focused_build_resource_lease(
                &task,
                budget,
                lease_budget,
                "skipped_profile",
                "dry-run; resource broker did not grant a build proof lease",
            ));
            if let Some(ledger) = task_ledger {
                ledger.decline_command(
                    &ProofCommandTask::focused_build(&task, task_timeout_sec, execution_phase),
                    TaskNonExecutionDisposition::Refused,
                    "dry-run; proof broker did not execute focused build",
                )?;
            }
            receipts.push(skipped_focused_build_receipt(
                out,
                diff,
                &task,
                "skipped_profile",
                "dry-run; proof broker did not execute focused build",
            )?);
            continue;
        }
        if profile.limits.builds == 0 {
            leases.push(focused_build_resource_lease(
                &task,
                budget,
                lease_budget,
                "absent",
                "profile allows zero focused build leases",
            ));
            if let Some(ledger) = task_ledger {
                ledger.decline_command(
                    &ProofCommandTask::focused_build(&task, task_timeout_sec, execution_phase),
                    TaskNonExecutionDisposition::Refused,
                    "profile allows zero focused build leases",
                )?;
            }
            receipts.push(skipped_focused_build_receipt(
                out,
                diff,
                &task,
                "skipped_profile",
                "profile allows zero focused build leases",
            )?);
            continue;
        }
        if !focused_build_budget_allows_next(
            executed_tasks,
            spent_seconds,
            task_timeout_sec,
            budget,
        ) {
            leases.push(focused_build_resource_lease(
                &task,
                budget,
                lease_budget,
                "exhausted",
                "focused build proof lease budget exhausted by runtime profile",
            ));
            if let Some(ledger) = task_ledger {
                ledger.decline_command(
                    &ProofCommandTask::focused_build(&task, task_timeout_sec, execution_phase),
                    TaskNonExecutionDisposition::BudgetDeferred,
                    "focused build proof lease budget exhausted by runtime profile",
                )?;
            }
            receipts.push(skipped_focused_build_receipt(
                out,
                diff,
                &task,
                "skipped_budget",
                "focused build proof lease budget exhausted by runtime profile",
            )?);
            continue;
        }
        let lease = focused_build_resource_lease(
            &task,
            budget,
            lease_budget,
            "granted",
            "focused build proof lease granted by runtime profile",
        );
        let spec = focused_build_command_spec_for_task(&task);
        let head = run_proof_command_receipt_for_build_task(
            root,
            out,
            &task,
            &spec,
            task_timeout_sec,
            &lease,
            task_ledger,
            execution_phase,
            &mut runner,
        )?;
        let result = match head.status.as_str() {
            "passed" => "head_passed",
            "failed" if head.exit_code.is_some() => "head_failed",
            "failed" => "terminated_without_exit_code",
            "timed_out" => "timed_out",
            _ => "skipped_profile",
        };
        let reason = format!("HEAD build proof {}: {}", head.status, head.reason);
        let receipt = focused_build_receipt(diff, &task, vec![head], result.to_owned(), reason);
        spent_seconds = spent_seconds.saturating_add(
            focused_proof_receipt_spent_seconds(&receipt).unwrap_or(lease.timeout_sec),
        );
        receipts.push(receipt);
        leases.push(lease);
        executed_tasks += 1;
    }
    Ok(ProofBrokerResult {
        proof_receipts: receipts,
        resource_leases: leases,
        ..ProofBrokerResult::default()
    })
}

fn focused_build_budget_allows_next(
    current_tasks: usize,
    spent_seconds: u64,
    next_timeout_sec: u64,
    budget: ProofBudget,
) -> bool {
    current_tasks < budget.max_focused_tests
        && spent_seconds.saturating_add(next_timeout_sec) <= budget.max_total_seconds
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Instant;

    use anyhow::{Context, Result, ensure};

    use crate::task_ledger::TaskEvent;
    use crate::test_parse::command_display_with_env;
    use crate::tests::{test_diff, test_run_args};
    use crate::*;

    #[test]
    fn elapsed_budget_admits_second_build_only_when_actual_time_fits() -> Result<()> {
        for (first_duration_ms, expected_executions, second_result) in
            [(200, 2, "head_passed"), (3_001, 1, "skipped_budget")]
        {
            let temp = tempfile::tempdir()?;
            let out = temp.path().join("out");
            let requests = [
                "cargo check --workspace --all-targets --locked",
                "cargo check --locked --package fixture",
            ]
            .into_iter()
            .enumerate()
            .map(|(i, command)| ProofRequest {
                schema: "ub-review.proof_request.v1".to_owned(),
                id: format!("elapsed-build-{i}"),
                lane: "tests-oracle".to_owned(),
                requested_by: vec!["tests-oracle".to_owned()],
                command: command.to_owned(),
                reason: "Bound sequential builds by actual elapsed time.".to_owned(),
                cost: "focused-build".to_owned(),
                timeout_sec: 4,
                required: true,
                status: "requested".to_owned(),
            })
            .collect::<Vec<_>>();
            let tasks = focused_build_candidates_from_requests(&requests);
            assert_eq!(tasks.len(), 2);
            let expected_commands = tasks
                .iter()
                .map(|task| task.command.clone())
                .collect::<Vec<_>>();
            let profile = Profile {
                limits: Limits {
                    builds: 2,
                    ..Limits::default()
                },
                ..Profile::default()
            };
            let mut commands = Vec::new();
            let result = super::run_focused_build_proof_tasks_with_runner(
                temp.path(),
                &out,
                &test_diff(),
                &profile,
                &test_run_args(out.clone()),
                ProofBudget {
                    max_focused_test_files: 2,
                    max_focused_tests: 2,
                    per_command_timeout_sec: 4,
                    max_total_seconds: 6,
                },
                tasks,
                None,
                ProofExecutionPhase::ModelRequest,
                |_root, argv, env, timeout, stdout, stderr, _observe_process| {
                    commands.push(command_display_with_env(env, argv));
                    assert_eq!(timeout, 4);
                    fs::write(stdout, b"build fixture\n")?;
                    fs::write(stderr, b"")?;
                    Ok(CommandStatus {
                        exit_code: Some(0),
                        timed_out: false,
                        success: true,
                        reason: "deterministic elapsed-time fixture".to_owned(),
                        duration_ms: if commands.len() == 1 {
                            first_duration_ms
                        } else {
                            200
                        },
                    })
                },
            )?;
            assert_eq!(commands.len(), expected_executions);
            assert_eq!(commands, expected_commands[..expected_executions]);
            assert_eq!(result.proof_receipts.len(), 2);
            assert_eq!(result.proof_receipts[0].result, "head_passed");
            assert_eq!(result.proof_receipts[1].result, second_result);
            assert_eq!(result.resource_leases[0].timeout_sec, 4);
            assert_eq!(result.resource_leases[1].timeout_sec, 4);
        }
        Ok(())
    }

    #[test]
    fn proof_broker_v0_executes_allowlisted_focused_build_request() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let out = temp.path().join("out");
        let diff = test_diff();
        let proof_requests = vec![ProofRequest {
            schema: "ub-review.proof_request.v1".to_owned(),
            id: "proof-build-001".to_owned(),
            lane: "architecture".to_owned(),
            requested_by: vec!["architecture".to_owned()],
            command: "cargo check --workspace --all-targets --locked".to_owned(),
            reason: "Run the requested focused build proof.".to_owned(),
            cost: "focused-build".to_owned(),
            timeout_sec: 90,
            required: false,
            status: "requested".to_owned(),
        }];
        let tasks = focused_build_candidates_from_requests(&proof_requests);
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].command, proof_requests[0].command);
        assert_eq!(tasks[0].timeout_sec, 90);

        let args = test_run_args(out.clone());
        let profile = Profile {
            limits: Limits {
                builds: 1,
                ..Limits::default()
            },
            ..Profile::default()
        };
        let mut commands = Vec::<String>::new();
        let proof_result = super::run_focused_build_proof_tasks_with_runner(
            temp.path(),
            &out,
            &diff,
            &profile,
            &args,
            ProofBudget {
                max_focused_test_files: 3,
                max_focused_tests: 1,
                per_command_timeout_sec: 120,
                max_total_seconds: 120,
            },
            tasks,
            None,
            ProofExecutionPhase::ModelRequest,
            |_root, argv, env, timeout, stdout, stderr, _observe_process| {
                commands.push(command_display_with_env(env, argv));
                assert!(env.is_empty());
                assert_eq!(timeout, 90);
                fs::write(stdout, b"build ok\n")?;
                fs::write(stderr, b"")?;
                Ok(CommandStatus {
                    exit_code: Some(0),
                    timed_out: false,
                    success: true,
                    reason: "completed".to_owned(),
                    duration_ms: 34,
                })
            },
        )?;

        assert_eq!(
            commands,
            vec!["cargo check --workspace --all-targets --locked"]
        );
        assert_eq!(proof_result.proof_receipts.len(), 1);
        assert_eq!(proof_result.resource_leases.len(), 1);
        let receipt = &proof_result.proof_receipts[0];
        assert_eq!(receipt.kind, "focused-build");
        assert_eq!(receipt.test_patch_mode, "head-only");
        assert_eq!(receipt.result, "head_passed");
        assert_eq!(receipt.commands.len(), 1);
        assert_eq!(receipt.commands[0].side, "head");
        assert_eq!(receipt.commands[0].status, "passed");
        assert_eq!(receipt.commands[0].command, proof_requests[0].command);
        assert!(out.join(&receipt.commands[0].stdout).exists());
        let lease = &proof_result.resource_leases[0];
        assert_eq!(lease.kind, "focused-build");
        assert_eq!(lease.status, "granted");
        assert_eq!(lease.timeout_sec, 90);
        assert_eq!(lease.worktree, None);
        assert_eq!(
            lease.command.as_deref(),
            Some("head: cargo check --workspace --all-targets --locked")
        );
        Ok(())
    }

    #[test]
    fn focused_build_stream_failure_reconciles_receipt_and_releases_resources() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let out = temp.path().join("out");
        let diff = test_diff();
        let proof_requests = vec![ProofRequest {
            schema: "ub-review.proof_request.v1".to_owned(),
            id: "proof-build-stream-failure".to_owned(),
            lane: "architecture".to_owned(),
            requested_by: vec!["architecture".to_owned()],
            command: "cargo check --workspace --all-targets --locked".to_owned(),
            reason: "Exercise focused-build receipt reconciliation.".to_owned(),
            cost: "focused-build".to_owned(),
            timeout_sec: 90,
            required: false,
            status: "requested".to_owned(),
        }];
        let tasks = focused_build_candidates_from_requests(&proof_requests);
        let task_id = proof_command_task_id(&tasks[0].id, "head")?;
        let args = test_run_args(out.clone());
        let profile = Profile {
            limits: Limits {
                builds: 1,
                ..Limits::default()
            },
            ..Profile::default()
        };
        let revision = RevisionRef {
            digest: "a".repeat(64),
            semantics: "candidate_head".to_owned(),
            reviewed_commit: "b".repeat(40),
        };
        let recorder = TaskLedgerRecorder::new(&revision, &Instant::now())?;
        let ledger = ProofTaskLedger::new(recorder.clone());

        let error = super::run_focused_build_proof_tasks_with_runner(
            temp.path(),
            &out,
            &diff,
            &profile,
            &args,
            ProofBudget {
                max_focused_test_files: 3,
                max_focused_tests: 1,
                per_command_timeout_sec: 120,
                max_total_seconds: 120,
            },
            tasks,
            Some(&ledger),
            ProofExecutionPhase::ModelRequest,
            |_root, _argv, _env, _timeout, stdout, stderr, observe_process| {
                observe_process(CommandProcessObservation::Spawned);
                fs::remove_file(stdout)?;
                fs::create_dir_all(stdout)?;
                fs::write(stderr, b"")?;
                Ok(CommandStatus {
                    exit_code: Some(0),
                    timed_out: false,
                    success: true,
                    reason: "completed".to_owned(),
                    duration_ms: 1,
                })
            },
        )
        .err()
        .context("focused-build stream failure must propagate")?;
        ensure!(format!("{error:#}").contains("read"));

        let events = recorder
            .inputs()?
            .into_iter()
            .filter(|input| input.task_id == task_id)
            .map(|input| input.event)
            .collect::<Vec<_>>();
        let process = events
            .iter()
            .position(|event| matches!(event, TaskEvent::ProcessFinished { .. }))
            .context("focused build process did not terminalize")?;
        let cleanup = events
            .iter()
            .position(|event| matches!(event, TaskEvent::CleanupFinished { .. }))
            .context("focused build cleanup did not finish")?;
        let receipt_failure = events
            .iter()
            .position(|event| matches!(event, TaskEvent::ReceiptCreationFailed { .. }))
            .context("focused build receipt failure was not recorded")?;
        let release = events
            .iter()
            .position(|event| matches!(event, TaskEvent::ResourcesReleased { .. }))
            .context("focused build resources were not released")?;
        ensure!(process < cleanup);
        ensure!(cleanup < receipt_failure);
        ensure!(receipt_failure < release);
        Ok(())
    }

    #[test]
    fn focused_build_request_skips_when_profile_disables_build_leases() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let out = temp.path().join("out");
        let diff = test_diff();
        let proof_requests = vec![ProofRequest {
            schema: "ub-review.proof_request.v1".to_owned(),
            id: "proof-build-001".to_owned(),
            lane: "architecture".to_owned(),
            requested_by: vec!["architecture".to_owned()],
            command: "cargo check --workspace --all-targets --locked".to_owned(),
            reason: "Run the requested focused build proof.".to_owned(),
            cost: "focused-build".to_owned(),
            timeout_sec: 300,
            required: false,
            status: "requested".to_owned(),
        }];
        let tasks = focused_build_candidates_from_requests(&proof_requests);
        let args = test_run_args(out.clone());
        let proof_result = super::run_focused_build_proof_tasks_with_runner(
            temp.path(),
            &out,
            &diff,
            &Profile::default(),
            &args,
            ProofBudget {
                max_focused_test_files: 3,
                max_focused_tests: 1,
                per_command_timeout_sec: 120,
                max_total_seconds: 120,
            },
            tasks,
            None,
            ProofExecutionPhase::ModelRequest,
            |_root, _argv, _env, _timeout, _stdout, _stderr, _observe_process| {
                Err(anyhow::anyhow!("build runner should not execute"))
            },
        )?;

        assert_eq!(proof_result.proof_receipts.len(), 1);
        assert_eq!(proof_result.resource_leases.len(), 1);
        assert_eq!(proof_result.proof_receipts[0].kind, "focused-build");
        assert_eq!(proof_result.proof_receipts[0].result, "skipped_profile");
        assert_eq!(proof_result.proof_receipts[0].commands[0].status, "skipped");
        assert_eq!(proof_result.resource_leases[0].kind, "focused-build");
        assert_eq!(proof_result.resource_leases[0].status, "absent");
        assert_eq!(
            proof_result.resource_leases[0].reason,
            "profile allows zero focused build leases"
        );
        Ok(())
    }

    #[test]
    fn signal_terminated_build_command_cannot_grant_head_failed_credit() -> Result<()> {
        for (head_exit_code, expected_result) in [
            (None, "terminated_without_exit_code"),
            (Some(7), "head_failed"),
        ] {
            let temp = tempfile::tempdir()?;
            let out = temp.path().join("out");
            let diff = test_diff();
            let proof_requests = vec![ProofRequest {
                schema: "ub-review.proof_request.v1".to_owned(),
                id: "proof-build-signal-terminated".to_owned(),
                lane: "architecture".to_owned(),
                requested_by: vec!["architecture".to_owned()],
                command: "cargo check --workspace --all-targets --locked".to_owned(),
                reason: "Exercise signal-terminated build proof credit.".to_owned(),
                cost: "focused-build".to_owned(),
                timeout_sec: 90,
                required: false,
                status: "requested".to_owned(),
            }];
            let tasks = focused_build_candidates_from_requests(&proof_requests);
            let args = test_run_args(out.clone());
            let profile = Profile {
                limits: Limits {
                    builds: 1,
                    ..Limits::default()
                },
                ..Profile::default()
            };

            let proof_result = super::run_focused_build_proof_tasks_with_runner(
                temp.path(),
                &out,
                &diff,
                &profile,
                &args,
                ProofBudget {
                    max_focused_test_files: 3,
                    max_focused_tests: 1,
                    per_command_timeout_sec: 120,
                    max_total_seconds: 120,
                },
                tasks,
                None,
                ProofExecutionPhase::ModelRequest,
                |_root, _argv, _env, _timeout, stdout, stderr, observe_process| {
                    observe_process(CommandProcessObservation::Spawned);
                    fs::write(stdout, b"")?;
                    fs::write(stderr, b"")?;
                    Ok(CommandStatus {
                        exit_code: head_exit_code,
                        timed_out: false,
                        success: false,
                        reason: match head_exit_code {
                            Some(code) => format!("exit code {code}"),
                            None => "process terminated without an exit code: signal: 9 (SIGKILL)"
                                .to_owned(),
                        },
                        duration_ms: 1,
                    })
                },
            )?;

            assert_eq!(proof_result.proof_receipts.len(), 1);
            let receipt = &proof_result.proof_receipts[0];
            assert_eq!(receipt.kind, "focused-build");
            assert_eq!(receipt.result, expected_result, "{receipt:?}");
            assert_eq!(receipt.commands[0].exit_code, head_exit_code);
            assert_eq!(
                proof_receipt_is_test_proof_result(receipt),
                head_exit_code.is_some()
            );
            assert_eq!(
                proof_receipt_is_missing_evidence(receipt),
                head_exit_code.is_none()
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
        Ok(())
    }
}
