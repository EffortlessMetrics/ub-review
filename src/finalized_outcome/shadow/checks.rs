//! Derive obligations before inspecting results. The effective configuration
//! survives selector filtering and is independent of model-originated requests.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::super::{
    RequiredPolicy,
    evidence::{Check, Gap, RequiredEvidence, Verdict},
};
use super::{
    BTreeMap, DiffContext, EVENTS, PLAN, RECEIPTS, RevisionRef, RunHealth, SNAPSHOT, Sources,
    TERMINAL, digest, evidence, identifier, rows,
};
use crate::{RequiredProofPolicy, ToolPolicy, proof::proof_policy_requester};

mod proofs;
mod sensors;

type Observation = std::result::Result<(String, Verdict), Gap>;

pub(super) struct Run<'a> {
    pub(super) revision: &'a RevisionRef,
    pub(super) plan: &'a Value,
    pub(super) proofs: Value,
    pub(super) requests: Value,
    pub(super) review_forward: bool,
    tasks: BTreeMap<&'a str, &'a Value>,
    history: Value,
    terminal: Value,
    sensors: BTreeMap<String, Value>,
    gates: Value,
}

impl<'a> Run<'a> {
    pub(super) fn read(
        sources: &mut Sources<'_>,
        revision: &'a RevisionRef,
        plan: &'a Value,
        accounting: &'a Value,
    ) -> Result<Self> {
        ensure!(
            accounting["schema"] == "ub-review.execution_accounting.v1"
                && accounting["authority"] == "shadow-only"
                && accounting["scope"] == "sensor_attempts_and_proof_commands_v1",
            "wrong accounting contract"
        );
        let mut tasks = BTreeMap::new();
        for task in rows(&accounting["tasks"])? {
            let id = task["task_id"].as_str().context("missing task id")?;
            ensure!(
                task["revision_digest"] == revision.digest && tasks.insert(id, task).is_none(),
                "duplicate or stale task"
            );
        }
        let proofs = sources.json(RECEIPTS)?;
        let history = sources.json(PLAN)?;
        let terminal = sources.json(TERMINAL)?;
        let requests = sources.json("review/proof_requests.json")?;
        let gates = sources.json("review/tool-gate-outcomes.json")?;
        let mut paths = vec![RECEIPTS.to_owned(), PLAN.to_owned(), TERMINAL.to_owned()];
        ensure!(
            history["revision"] == json!(revision)
                && terminal["revision"] == json!(revision)
                && terminal["source_plan_sha256"] == sources.run[PLAN]
                && terminal["source_receipts_sha256"] == sources.run[RECEIPTS]
                && gates["schema"] == "ub-review.tool_gate_outcomes.v1",
            "unbound portfolio"
        );
        let mut sensors = BTreeMap::new();
        for sensor in rows(&plan["sensors"])? {
            let id = identifier(&sensor["id"])?;
            let path = format!("sensors/{id}/ub-review-sensor-status.json");
            let status = sources.json(&path)?;
            ensure!(
                status["sensor"] == id
                    && status["required"] == sensor["required"]
                    && sensors.insert(id.to_owned(), status).is_none(),
                "invalid sensor inventory"
            );
            paths.push(path);
        }
        if !tasks.is_empty() || sources.present(EVENTS)? || sources.present(SNAPSHOT)? {
            let events = sources.raw(EVENTS)?;
            let snapshot = sources.raw(SNAPSHOT)?;
            let ledger =
                crate::task_ledger_artifact::verified_snapshots(&events, &snapshot, revision)?;
            ensure!(
                ledger.len() == tasks.len()
                    && ledger.iter().all(|row| tasks.contains_key(row.id.as_str())),
                "wrong ledger inventory"
            );
            paths.extend([EVENTS.to_owned(), SNAPSHOT.to_owned()]);
        }
        let pins = accounting["source_sha256"]
            .as_object()
            .context("missing accounting sources")?;
        ensure!(
            pins.len() == paths.len()
                && paths
                    .iter()
                    .all(|path| pins.get(path).and_then(Value::as_str)
                        == sources.run.get(path).map(String::as_str)),
            "accounting source mismatch"
        );
        Ok(Self {
            revision,
            plan,
            proofs,
            requests,
            review_forward: false,
            tasks,
            history,
            terminal,
            sensors,
            gates,
        })
    }

    pub(super) fn classify(
        &mut self,
        sources: &mut Sources<'_>,
        config: &Value,
        diff: &DiffContext,
        resolved: &Value,
        dirty: bool,
    ) -> Result<(RequiredPolicy, Vec<RequiredEvidence>, RunHealth)> {
        ensure!(config["gate"] == resolved["gate"], "mismatched gate policy");
        self.review_forward = config["gate"]["review_forward"]
            .as_bool()
            .context("missing review policy")?;
        let (mut policies, mut checks) = (BTreeMap::<String, Value>::new(), BTreeMap::new());
        let tools = config["tools"].as_object().context("missing tools")?;
        for (name, raw) in tools {
            let policy: ToolPolicy = serde_json::from_value(raw.clone())?;
            let required = crate::tool_required_for_diff(&policy, diff);
            let selected = rows(&self.plan["sensors"])?
                .iter()
                .find(|s| s["id"] == *name);
            ensure!(
                policy.id == *name
                    && selected.is_none_or(|sensor| sensor["required"] == required
                        && sensor["command"] == policy.command
                        && sensor["gate"] == raw["gate"]),
                "inconsistent sensor policy {name}"
            );
            if required {
                let id = format!("sensor:{name}");
                policies.insert(id.clone(), json!({
                    "command":policy.command, "trigger":policy.default, "enabled":policy.enabled,
                    "timeout_sec":policy.timeout_sec, "gate":raw["gate"]
                }));
                let result = self.sensor(sources, &policy, selected)?;
                checks.insert(
                    id,
                    Check {
                        executor: format!("sensor:{name}"),
                        result,
                    },
                );
            }
        }
        ensure!(
            rows(&self.plan["sensors"])?
                .iter()
                .all(|s| s["id"].as_str().is_some_and(|id| tools.contains_key(id))),
            "orphan sensor"
        );
        let required = &config["proof"]["required"];
        let mix = crate::classify_language_mix(&diff.changed_files);
        let configured: Vec<RequiredProofPolicy> = serde_json::from_value(required.clone())?;
        let matched: Vec<_> = configured
            .iter()
            .filter(|p| crate::required_proof_policy_matches_diff(p, diff, &mix))
            .collect();
        ensure!(
            resolved["proof_policy"]
                == json!({
                    "schema":"ub-review.proof_policy_resolution.v1", "required":required,
                    "matched_required":matched
                }),
            "mismatched required proof policy"
        );
        for (index, policy) in matched.into_iter().enumerate() {
            if !policy.required {
                continue;
            }
            let id = proof_policy_requester(policy, index);
            let command = policy.command.trim().replace(['\r', '\n'], " ");
            let cost = crate::classify_proof_cost(policy.cost.as_deref(), &command);
            let timeout = policy.timeout_sec.clamp(1, 900);
            ensure!(
                policies
                    .insert(
                        id.clone(),
                        json!({
                            "command":command, "cost":cost, "timeout_sec":timeout,
                            "languages":policy.languages, "diff_classes":policy.diff_classes
                        })
                    )
                    .is_none(),
                "duplicate proof policy {id}"
            );
            let result = self.proof(sources, &id, &command, &cost, timeout)?;
            checks.insert(
                id,
                Check {
                    executor: format!("proof:{cost}"),
                    result,
                },
            );
        }
        if config.get("policy_errors").is_some() {
            policies.insert("policy".into(), json!({"invalid":true}));
            checks.insert(
                "policy".into(),
                Check {
                    executor: "policy".into(),
                    result: Err(Gap::PolicyMismatch),
                },
            );
        }
        // A dirty checkout may have executed different code than the admitted
        // commit. Its apparent violations and successes both lack provenance.
        if dirty {
            for check in checks.values_mut() {
                check.result = Err(Gap::StaleRevision);
            }
        }
        let health = if checks
            .values()
            .any(|check| matches!(check.result, Err(Gap::RunnerUnavailable | Gap::TimedOut)))
        {
            RunHealth::RunnerUnavailable
        } else if checks.values().any(|check| check.result.is_err()) || checks.is_empty() {
            RunHealth::AnalyzerUnavailable
        } else {
            RunHealth::Complete
        };
        let hash =
            digest(&json!({"schema":"ub-review.deterministic_policy.v1","checks":policies}))?;
        let (policy, required) = evidence::assemble(self.revision, hash, checks);
        Ok((policy, required, health))
    }

    fn physical(&self, id: &str, reference: &str, status: &Value, success: bool) -> bool {
        let Some(task) = self.tasks.get(id) else {
            return false;
        };
        let expected = if success {
            "Succeeded"
        } else {
            "DeterministicFailure"
        };
        task["authority"] == "Required"
            && task["process_started"] == true
            && task["state"]["ResourcesReleased"] == expected
            && task["receipt_reference"] == reference
            && task["observation"]["path"] == reference
            && ["status", "exit_code", "timed_out"]
                .iter()
                .all(|key| task["observation"][*key] == status[*key])
            && status["timed_out"] == false
            && status["exit_code"]
                .as_i64()
                .is_some_and(|n| n >= 0 && (n == 0) == success)
    }
}
