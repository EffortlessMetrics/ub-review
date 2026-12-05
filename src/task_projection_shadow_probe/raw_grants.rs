//! Test-only comparison of raw grants against replay-verified reservations.
#[cfg(test)]
use super::verified_current_tasks_from;
use super::{MAX_TASKS, PacketError, PacketInput, PacketKind, decode};
use crate::task_ledger::{TaskReceiptOutcome, TaskResourceClass};
#[cfg(test)]
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
use std::path::Path;

type Issue = (String, String, String);
const MAX_ISSUES: usize = 256;
#[derive(Default)]
pub(super) struct Findings {
    pub(super) rows: BTreeSet<Issue>,
    pub(super) overflow: bool,
}
fn label(s: &str) -> String {
    let safe = s.chars().map(|c| if c.is_control() { '?' } else { c });
    if s.chars().count() <= 120 {
        return safe.collect();
    }
    let prefix: String = safe.take(96).collect();
    let digest = format!("{:x}", Sha256::digest(s.as_bytes()));
    format!("{prefix}~{}", &digest[..16])
}
impl Findings {
    fn issue(&mut self, code: &str, path: &str, id: &str) {
        let issue = (code.to_owned(), label(path), label(id));
        if self.rows.contains(&issue) {
            return;
        }
        if self.rows.len() == MAX_ISSUES {
            self.overflow = true;
        } else {
            self.rows.insert(issue);
        }
    }
}
struct Grant<'a> {
    lease: &'a Value,
    amounts: Option<[u64; 4]>,
}
enum Match<'a> {
    One(Grant<'a>),
    Multiple,
}
fn rows(v: &Value) -> &[Value] {
    v.as_array()
        .filter(|a| a.len() <= MAX_TASKS && a.iter().all(Value::is_object))
        .map(Vec::as_slice)
        .unwrap_or_default()
}
fn slot(class: TaskResourceClass) -> usize {
    match class {
        TaskResourceClass::Cpu => 0,
        TaskResourceClass::Memory => 1,
        TaskResourceClass::Disk => 2,
        TaskResourceClass::Test => 3,
        TaskResourceClass::Build => 4,
        TaskResourceClass::Worktree => 5,
        TaskResourceClass::Network => 6,
        TaskResourceClass::Cargo => 7,
    }
}
#[cfg(test)]
fn inspect(root: &Path, kind: PacketKind) -> Result<Findings, PacketError> {
    let mut input = PacketInput::new(root).map_err(|_| PacketError::Root)?;
    let (_, tasks) = verified_current_tasks_from(&mut input, kind)?;
    inspect_from(&mut input, kind, &tasks)
}

pub(super) fn inspect_from(
    input: &mut PacketInput,
    kind: PacketKind,
    tasks: &[crate::task_ledger::TaskSnapshot],
) -> Result<Findings, PacketError> {
    let worker = kind == PacketKind::Worker;
    let (lp, pp) = if worker {
        (super::WORKER_LEASE, super::WORKER_PROOF)
    } else {
        ("review/resource_leases.json", "review/proof_receipts.json")
    };
    let leases: Value = decode(input, lp)?;
    let proofs: Value = decode(input, pp)?;
    let (leases, proofs) = if worker {
        (std::slice::from_ref(&leases), std::slice::from_ref(&proofs))
    } else {
        (rows(&leases), rows(&proofs))
    };
    let mut findings = Findings::default();
    let proofs: Vec<_> = proofs
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let id = p.get("id")?.as_str()?;
            if id
                .trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
                .is_empty()
                || ["request_ids", "requested_by"].into_iter().any(|key| {
                    p.get(key).is_some_and(|value| {
                        !value
                            .as_array()
                            .is_some_and(|items| items.iter().all(Value::is_string))
                    })
                })
            {
                return None;
            }
            Some((i, id, p))
        })
        .collect();
    let known: BTreeSet<_> = proofs.iter().map(|(_, id, _)| *id).collect();
    let mut grants = BTreeMap::new();
    // Count raw rows, never deduplicate them by lease ID.
    for lease in leases {
        let id = lease
            .get("id")
            .map_or("", |v| v.as_str().unwrap_or("invalid-identity"));
        let mut amounts = Some([0; 4]);
        for (i, field) in ["cpu", "memory_mb", "disk_mb", "timeout_sec"]
            .into_iter()
            .enumerate()
        {
            if let Some(amount) = lease
                .get(field)
                .and_then(Value::as_u64)
                .filter(|x| i != 0 || u32::try_from(*x).is_ok())
            {
                if let Some(values) = &mut amounts {
                    values[i] = amount;
                }
            } else {
                amounts = None;
                findings.issue(
                    "invalid_lease_quantity",
                    lp,
                    &format!("{}:{field}", label(id)),
                );
            }
        }
        if lease.get("status").and_then(Value::as_str) == Some("granted") {
            if let Some(consumer) = lease
                .get("consumer")
                .and_then(Value::as_str)
                .filter(|c| known.contains(c))
            {
                grants
                    .entry(consumer)
                    .and_modify(|m| *m = Match::Multiple)
                    .or_insert(Match::One(Grant { lease, amounts }));
            } else {
                findings.issue("granted_lease_without_receipt", lp, id);
            }
        }
    }
    let credited: BTreeMap<_, _> = tasks
        .iter()
        .filter_map(|task| match &task.receipt {
            Some(TaskReceiptOutcome::Created { reference }) => Some((reference.as_str(), task)),
            _ => None,
        })
        .collect();
    for (i, id, proof) in proofs {
        let Some(commands) = proof.get("commands") else {
            continue;
        };
        let grant = grants.get(id);
        for (j, cmd) in rows(commands).iter().enumerate() {
            let Some(side) = cmd
                .get("side")
                .and_then(Value::as_str)
                .filter(|x| !x.is_empty())
            else {
                continue;
            };
            let Some(status) = cmd.get("status").and_then(Value::as_str) else {
                continue;
            };
            if side == "head"
                && matches!(status, "passed" | "failed" | "timed_out")
                && grant.is_none()
            {
                findings.issue("executed_proof_without_lease", lp, id);
            }
            let reference = if worker {
                format!("{pp}#/commands/{j}")
            } else {
                format!("{pp}#/{i}/commands/{j}")
            };
            let Some(task) = credited.get(reference.as_str()) else {
                continue;
            };
            match grant {
                Some(Match::Multiple) => findings.issue("ambiguous_command_lease", lp, id),
                Some(Match::One(Grant {
                    lease,
                    amounts: Some([cpu, memory, disk, _]),
                })) if !worker || side == "head" => {
                    let build = proof.get("kind").and_then(Value::as_str) == Some("focused-build");
                    let worktree = side == "base-plus-tests"
                        && lease.get("worktree").is_some_and(|v| !v.is_null());
                    let network = lease.get("network").and_then(Value::as_bool) == Some(true);
                    let required = [
                        *cpu,
                        *memory,
                        *disk,
                        u64::from(!build),
                        u64::from(build),
                        u64::from(worktree),
                        u64::from(network),
                        0,
                    ];
                    let mut actual = [0; 8];
                    let mut duplicate = false;
                    for r in &task.reservations {
                        let at = slot(r.class());
                        duplicate |= actual[at] != 0;
                        actual[at] = r.units();
                    }
                    if duplicate || required != actual {
                        findings.issue("lease_reservation_mismatch", &reference, task.id.as_str());
                    }
                }
                _ => {}
            }
        }
    }
    Ok(findings)
}

#[cfg(test)]
#[derive(Deserialize)]
struct Case {
    issues: BTreeSet<Issue>,
    worker: bool,
}
#[test]
#[ignore = "requires independently prepared UB_GRANT_CASES corpus"]
fn raw_grants_match_existing_reporter() -> anyhow::Result<()> {
    let file = std::path::PathBuf::from(std::env::var("UB_GRANT_CASES")?);
    let root = file
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing corpus parent"))?;
    let cases: BTreeMap<String, Case> = serde_json::from_slice(&std::fs::read(&file)?)?;
    assert!(cases.len() >= 25);
    for (name, case) in cases {
        let kind = if case.worker {
            PacketKind::Worker
        } else {
            PacketKind::Review
        };
        let result = inspect(&root.join(&name), kind);
        if name == "worker-timeout-invalid" {
            // Rust refuses malformed worker lease at typed input admission;
            // the Python reporter emits invalid_lease_quantity after replay.
            assert!(matches!(
                result,
                Err(PacketError::InvalidProjection(super::WORKER_LEASE))
            ));
            assert_eq!(case.issues.len(), 1);
            continue;
        }
        let result = result.map_err(|e| anyhow::anyhow!("{name}: {e:?}"))?;
        assert_eq!(result.rows, case.issues, "{name}");
        assert!(!result.overflow, "{name}");
    }
    Ok(())
}
