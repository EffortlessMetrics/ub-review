//! Compare review queue and portfolio inventory without inferring task authority.
use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::Value;

use crate::{
    RevisionRef,
    task_ledger::{TaskRequirement, TaskSnapshot},
};

use super::{CommandIndex, CreditIndex, REVIEW_PROOFS, Summary};
use crate::task_projection_shadow_probe::{MAX_TASKS, PacketError, PacketInput, decode};

const QUEUE: &str = "work_queue.json";
const PORTFOLIO: &str = "review/proof_portfolio.json";
const QUEUE_SCHEMA: &str = "ub-review.work_queue.v1";
const PORTFOLIO_SCHEMA: &str = "ub-review.proof_portfolio.v1";

#[derive(Deserialize)]
struct QueueWire {
    schema: String,
    tasks: Vec<QueueRow>,
}

#[derive(Deserialize)]
struct QueueRow {
    #[serde(default)]
    id: Value,
    #[serde(default)]
    kind: Value,
    #[serde(default)]
    status: Value,
}

#[derive(Deserialize)]
struct PortfolioWire {
    schema: String,
    #[serde(default)]
    head: Value,
    #[serde(default)]
    candidate_count: Value,
    candidate_tasks: Vec<CandidateRow>,
    #[serde(default)]
    selected_task_ids: Value,
    decisions: Vec<DecisionRow>,
}

#[derive(Deserialize)]
struct CandidateRow {
    #[serde(default)]
    id: Value,
    #[serde(default)]
    required: Value,
}

#[derive(Deserialize)]
struct DecisionRow {
    #[serde(default)]
    task_id: Value,
    #[serde(default)]
    status: Value,
}

fn index<'a, T>(
    rows: &'a [T],
    key: impl Fn(&T) -> &Value,
    path: &'static str,
    summary: &mut Summary,
) -> Result<BTreeMap<&'a str, &'a T>, PacketError> {
    if rows.len() > MAX_TASKS {
        return Err(PacketError::TaskCount);
    }
    let mut result = BTreeMap::new();
    for row in rows {
        let Some(id) = key(row).as_str().filter(|value| !value.trim().is_empty()) else {
            Summary::record(&mut summary.issues, "invalid_identity", path, "");
            continue;
        };
        match result.entry(id) {
            std::collections::btree_map::Entry::Occupied(_) => {
                Summary::record(&mut summary.issues, "duplicate_identity", path, id);
            }
            std::collections::btree_map::Entry::Vacant(cell) => {
                cell.insert(row);
            }
        }
    }
    Ok(result)
}

fn hex_object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|digit| digit.is_ascii_digit() || (b'a'..=b'f').contains(&digit))
}

pub(super) fn inspect(
    packet: &mut PacketInput,
    revision: &RevisionRef,
    tasks: &[TaskSnapshot],
    commands: &CommandIndex<'_>,
    credits: &CreditIndex<'_>,
    summary: &mut Summary,
) -> Result<(), PacketError> {
    let queue: QueueWire = decode(packet, QUEUE)?;
    let portfolio: PortfolioWire = decode(packet, PORTFOLIO)?;
    if queue.schema != QUEUE_SCHEMA {
        return Err(PacketError::InvalidProjection(QUEUE));
    }
    if portfolio.schema != PORTFOLIO_SCHEMA {
        return Err(PacketError::InvalidProjection(PORTFOLIO));
    }
    let queue = index(&queue.tasks, |row| &row.id, QUEUE, summary)?;
    let candidates = index(
        &portfolio.candidate_tasks,
        |row| &row.id,
        PORTFOLIO,
        summary,
    )?;
    let decisions = index(&portfolio.decisions, |row| &row.task_id, PORTFOLIO, summary)?;

    match portfolio.head.as_str().filter(|h| hex_object_id(h)) {
        None => Summary::record(
            &mut summary.issues,
            "portfolio_revision_unavailable",
            PORTFOLIO,
            "",
        ),
        Some(head) if head != revision.reviewed_commit => {
            Summary::record(
                &mut summary.issues,
                "portfolio_revision_mismatch",
                PORTFOLIO,
                "",
            );
        }
        Some(_) => {}
    }
    if portfolio
        .candidate_count
        .as_u64()
        .and_then(|value| usize::try_from(value).ok())
        != Some(candidates.len())
    {
        Summary::record(
            &mut summary.issues,
            "portfolio_count_mismatch",
            PORTFOLIO,
            "",
        );
    }
    let selection = portfolio.selected_task_ids.as_array();
    match selection {
        Some(rows) if rows.len() > MAX_TASKS => return Err(PacketError::TaskCount),
        Some(rows) if rows.iter().all(Value::is_string) => {
            let mut unique = BTreeSet::new();
            if rows
                .iter()
                .filter_map(Value::as_str)
                .any(|id| !unique.insert(id) || !candidates.contains_key(id))
            {
                Summary::record(&mut summary.issues, "unexplained_selection", PORTFOLIO, "");
            }
        }
        _ => Summary::record(&mut summary.issues, "invalid_selection", PORTFOLIO, ""),
    }
    if !candidates.keys().eq(decisions.keys()) {
        Summary::record(
            &mut summary.issues,
            "portfolio_decision_inventory",
            PORTFOLIO,
            "",
        );
    }

    for (proof, command) in commands.values() {
        if !matches!(command.status.as_str(), "passed" | "failed" | "timed_out") {
            continue;
        }
        let id = proof.id.as_str();
        let in_queue = queue.contains_key(id);
        let in_portfolio = candidates.contains_key(id);
        if !in_queue {
            Summary::record(
                &mut summary.issues,
                "executed_proof_missing_from_queue",
                QUEUE,
                id,
            );
        }
        if !in_portfolio {
            Summary::record(
                &mut summary.issues,
                "executed_proof_missing_from_portfolio",
                PORTFOLIO,
                id,
            );
        }
        if !in_queue
            && !in_portfolio
            && proof
                .requested_by
                .iter()
                .any(|owner| owner == "impact-planner")
        {
            Summary::record(
                &mut summary.issues,
                "executed_impact_receipt_missing_from_queue_and_portfolio",
                REVIEW_PROOFS,
                id,
            );
        }
    }

    if tasks.is_empty() {
        return Ok(());
    }
    let task_ids: BTreeSet<_> = tasks.iter().map(|task| task.id.as_str()).collect();
    for (id, row) in &queue {
        if row.kind.as_str() == Some("sensor") && !task_ids.contains(id) {
            Summary::record(
                &mut summary.issues,
                "queue_sensor_without_ledger",
                QUEUE,
                id,
            );
        }
        if row.status.as_str() == Some("planned")
            && candidates.contains_key(id)
            && decisions
                .get(id)
                .and_then(|decision| decision.status.as_str())
                .is_some_and(|status| {
                    ["deferred", "skipped", "refused"]
                        .iter()
                        .any(|prefix| status.starts_with(prefix))
                })
        {
            Summary::record(
                &mut summary.issues,
                "terminal_portfolio_task_left_planned",
                QUEUE,
                id,
            );
        }
    }
    for id in candidates.keys() {
        if !queue.contains_key(id) {
            Summary::record(
                &mut summary.issues,
                "candidate_missing_from_queue",
                PORTFOLIO,
                id,
            );
        }
    }
    for (reference, task) in credits {
        let Some((proof, _)) = commands.get(*reference) else {
            continue;
        };
        let Some(candidate) = candidates.get(proof.id.as_str()) else {
            continue;
        };
        let required = task
            .consumers
            .iter()
            .any(|consumer| consumer.requirement() == TaskRequirement::Required);
        if candidate.required.as_bool() != Some(required) {
            Summary::record(
                &mut summary.issues,
                "candidate_requiredness_mismatch",
                PORTFOLIO,
                &proof.id,
            );
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires independently prepared UB_TYPED_CASES corpus"]
fn review_inventory_controls_distinguish_binding_shape_and_execution_coverage() -> anyhow::Result<()>
{
    use std::{fs, path::PathBuf};
    let source = PathBuf::from(
        std::env::var_os("UB_TYPED_CASES")
            .ok_or_else(|| anyhow::anyhow!("missing typed corpus directory"))?,
    )
    .join("one/model-off");
    let scratch = tempfile::tempdir()?;
    let dir = scratch.path();
    fs::create_dir_all(dir.join("input"))?;
    fs::create_dir_all(dir.join("review"))?;
    use crate::task_projection_shadow_probe::{ADMISSION, EVENTS, PacketKind, SNAPSHOT};
    for path in [ADMISSION, EVENTS, SNAPSHOT, QUEUE, PORTFOLIO, REVIEW_PROOFS] {
        fs::copy(source.join(path), dir.join(path))?;
    }
    let inspect =
        || super::inspect(dir, PacketKind::Review).map_err(|error| anyhow::anyhow!("{error:?}"));
    assert!(inspect()?.issues.is_empty());

    let original: Value = serde_json::from_slice(&fs::read(dir.join(PORTFOLIO))?)?;
    let mut edited = original.clone();
    edited["head"] = "HEAD".into();
    edited["candidate_count"] = 1.0.into();
    edited["selected_task_ids"] = serde_json::json!(["proof-a", "proof-a"]);
    edited["decisions"] = serde_json::json!([]);
    edited["candidate_tasks"][0]["required"] = 1.into();
    fs::write(dir.join(PORTFOLIO), serde_json::to_vec(&edited)?)?;
    let readings = inspect()?;
    let issues: BTreeSet<_> = readings.issues.iter().map(|row| row.code).collect();
    assert_eq!(
        issues,
        BTreeSet::from([
            "portfolio_revision_unavailable",
            "portfolio_count_mismatch",
            "unexplained_selection",
            "portfolio_decision_inventory",
            "candidate_requiredness_mismatch",
        ])
    );

    let mut edited = original;
    edited["candidate_count"] = 0.into();
    edited["candidate_tasks"] = serde_json::json!([]);
    edited["decisions"] = serde_json::json!([]);
    edited["selected_task_ids"] = serde_json::json!([]);
    fs::write(dir.join(PORTFOLIO), serde_json::to_vec(&edited)?)?;
    let mut queue: Value = serde_json::from_slice(&fs::read(dir.join(QUEUE))?)?;
    let tasks = queue["tasks"]
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("queue fixture has no tasks"))?;
    tasks.retain(|task| task["id"] != "proof-a");
    fs::write(dir.join(QUEUE), serde_json::to_vec(&queue)?)?;
    let readings = inspect()?;
    let issues: BTreeSet<_> = readings.issues.iter().map(|row| row.code).collect();
    assert!(issues.contains("executed_proof_missing_from_queue"));
    assert!(issues.contains("executed_proof_missing_from_portfolio"));
    assert!(!issues.contains("receipt_without_task"));
    Ok(())
}
