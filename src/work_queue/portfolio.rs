//! Cumulative broker history (#1309). Each broker returns its own round
//! before the compatibility writer folds it into the legacy last-decision
//! view. Never recover an execution by guessing from request or command text.

use super::terminal;
use crate::*;
use anyhow::ensure;
use std::io::Write;

const PLAN: &str = "review/proof_portfolio_plan.json";
const RECEIPTS: &str = "review/proof_receipts.json";
const TERMINAL: &str = "review/proof_portfolio_terminal.json";
const PLAN_TMP: &str = "review/.proof_portfolio_plan.json.tmp";
const TERMINAL_TMP: &str = "review/.proof_portfolio_terminal.json.tmp";

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct PortfolioSnapshot {
    pub(crate) candidates: Vec<ProofPortfolioCandidateTask>,
    pub(crate) decisions: Vec<ProofPortfolioDecision>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct PortfolioRound {
    phase: ProofExecutionPhase,
    #[serde(flatten)]
    plan: PortfolioSnapshot,
    produced_receipt_ids: Vec<String>,
}

impl ProofBrokerResult {
    pub(crate) fn record_round(&mut self, phase: ProofExecutionPhase, plan: PortfolioSnapshot) {
        self.portfolio_rounds.push(PortfolioRound {
            phase,
            plan,
            produced_receipt_ids: self
                .proof_receipts
                .iter()
                .map(|row| row.id.clone())
                .collect(),
        });
    }

    pub(crate) fn extend(&mut self, next: Self) {
        self.proof_receipts.extend(next.proof_receipts);
        self.resource_leases.extend(next.resource_leases);
        self.portfolio_rounds.extend(next.portfolio_rounds);
    }
}

#[derive(Serialize)]
struct PlanHistory<'a> {
    schema: &'static str,
    revision: &'a RevisionRef,
    rounds: &'a [PortfolioRound],
    planner_request_ids: &'a BTreeMap<String, Vec<String>>,
}

#[derive(Serialize)]
struct TerminalPortfolio<'a> {
    schema: &'static str,
    revision: &'a RevisionRef,
    source_plan: &'static str,
    source_plan_sha256: String,
    source_receipts: &'static str,
    source_receipts_sha256: String,
    candidates: Vec<Candidate<'a>>,
    receipts: Vec<ReceiptLink<'a>>,
    missing_receipt_ids: Vec<&'a str>,
}

#[derive(Serialize)]
struct Candidate<'a> {
    id: &'a str,
    kind: &'a str,
    rounds: Vec<usize>,
    request_ids: BTreeSet<&'a str>,
    // Explicit consumer links are never additional executions.
    shared_evidence_ids: BTreeSet<&'a str>,
    receipt_state: &'static str,
}

#[derive(Serialize)]
struct ReceiptLink<'a> {
    id: &'a str,
    source_index: usize,
    kind: &'a str,
    result: &'a str,
    request_ids: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    round: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    candidate_id: Option<&'a str>,
}

fn project(
    revision: &RevisionRef,
    rounds: &[PortfolioRound],
    receipts: &[ProofReceipt],
    planner_request_ids: &BTreeMap<String, Vec<String>>,
) -> Result<(Vec<u8>, Vec<u8>)> {
    revision.validate()?;
    terminal::validate_proof_receipts(receipts)?;
    let mut candidates = BTreeMap::new();
    let mut producers = BTreeMap::new();
    let mut expected = BTreeSet::new();
    for (index, round) in rounds.iter().enumerate() {
        let mut pending = BTreeSet::new();
        for task in &round.plan.candidates {
            let id = task.id.as_str();
            ensure!(
                !id.trim().is_empty() && !task.kind.trim().is_empty() && pending.insert(id),
                "invalid or duplicate portfolio candidate {id} in round {index}"
            );
            let entry = candidates.entry(id).or_insert_with(|| Candidate {
                id,
                kind: &task.kind,
                rounds: Vec::new(),
                request_ids: BTreeSet::new(),
                shared_evidence_ids: BTreeSet::new(),
                receipt_state: "no_receipt",
            });
            ensure!(
                entry.kind == task.kind,
                "conflicting portfolio task kind for {id}"
            );
            entry.rounds.push(index);
            entry
                .request_ids
                .extend(task.request_ids.iter().map(String::as_str));
        }
        for decision in &round.plan.decisions {
            let id = decision.task_id.as_str();
            ensure!(
                pending.remove(id),
                "unmatched or duplicate portfolio decision {id} in round {index}"
            );
            let task = candidates
                .get_mut(id)
                .context("missing portfolio candidate")?;
            ensure!(
                task.kind == decision.kind,
                "conflicting portfolio decision kind for {id}"
            );
            match decision.status.as_str() {
                "answered_by_existing_receipt" => {
                    ensure!(
                        decision.receipt_ids.as_slice() == [id],
                        "ambiguous direct portfolio receipt for {id}"
                    );
                    expected.insert(id);
                }
                "satisfied_by_existing_evidence" => {
                    ensure!(
                        !decision.receipt_ids.is_empty(),
                        "empty shared portfolio evidence for {id}"
                    );
                    for receipt in &decision.receipt_ids {
                        ensure!(
                            !receipt.trim().is_empty() && receipt != id,
                            "invalid shared portfolio evidence for {id}"
                        );
                        task.shared_evidence_ids.insert(receipt);
                        expected.insert(receipt.as_str());
                    }
                }
                _ => ensure!(
                    decision.receipt_ids.is_empty(),
                    "unclassified portfolio receipt link for {id}"
                ),
            }
        }
        ensure!(
            pending.is_empty(),
            "missing portfolio decisions in round {index}"
        );
        for id in &round.produced_receipt_ids {
            ensure!(
                !id.trim().is_empty() && producers.insert(id.as_str(), index).is_none(),
                "duplicate or empty portfolio receipt producer for {id}"
            );
            expected.insert(id.as_str());
        }
    }

    // A late requester can reuse settled work without another broker pass.
    // Bind those consumers by the exact planner task, preserving the
    // earlier round and keeping the physical receipt count unchanged.
    for (id, requests) in planner_request_ids {
        if let Some(candidate) = candidates.get_mut(id.as_str()) {
            candidate
                .request_ids
                .extend(requests.iter().map(String::as_str));
        }
    }
    let mut links = Vec::with_capacity(receipts.len());
    for (source_index, row) in receipts.iter().enumerate() {
        let id = row.id.as_str();
        ensure!(
            row.revision.as_ref() == Some(revision),
            "portfolio receipt {id} has a different revision"
        );
        let round = producers.get(id).copied();
        let candidate_id = if let Some(candidate) = candidates.get_mut(id) {
            ensure!(
                candidate.kind == row.kind,
                "conflicting portfolio receipt kind for {id}"
            );
            if let Some(index) = round {
                ensure!(
                    candidate.rounds.contains(&index),
                    "portfolio receipt {id} produced outside its candidate round"
                );
            }
            candidate.receipt_state = "receipt_recorded";
            Some(candidate.id)
        } else {
            None
        };
        expected.remove(id);
        links.push(ReceiptLink {
            id,
            source_index,
            kind: &row.kind,
            result: &row.result,
            request_ids: &row.request_ids,
            round,
            candidate_id,
        });
    }
    for id in &expected {
        if let Some(candidate) = candidates.get_mut(id) {
            candidate.receipt_state = "missing_receipt";
        }
    }
    let plan = serde_json::to_vec_pretty(&PlanHistory {
        schema: "ub-review.proof_portfolio_plan.v1",
        revision,
        rounds,
        planner_request_ids,
    })?;
    let terminal = serde_json::to_vec_pretty(&TerminalPortfolio {
        schema: "ub-review.proof_portfolio_terminal.v1",
        revision,
        source_plan: PLAN,
        source_plan_sha256: sha256_hex(&plan),
        source_receipts: RECEIPTS,
        source_receipts_sha256: sha256_hex(&serde_json::to_vec_pretty(receipts)?),
        candidates: candidates.into_values().collect(),
        receipts: links,
        missing_receipt_ids: expected.into_iter().collect(),
    })?;
    Ok((plan, terminal))
}

pub(crate) fn clear_terminal_portfolio(out: &Path) -> Result<()> {
    crate::execution_accounting::clear(out)?;
    for name in [TERMINAL, PLAN, TERMINAL_TMP, PLAN_TMP] {
        remove_stale_file(&out.join(name))?;
    }
    Ok(())
}

pub(crate) fn publish_terminal_portfolio(
    out: &Path,
    revision: &RevisionRef,
    rounds: &[PortfolioRound],
    receipts: &[ProofReceipt],
    planner_tasks: &[ProofTaskArtifact],
) -> Result<()> {
    clear_terminal_portfolio(out)?;
    let mut requests = BTreeMap::new();
    for task in planner_tasks {
        ensure!(
            requests
                .insert(task.id.clone(), task.request_ids.clone())
                .is_none(),
            "duplicate portfolio planner task {}",
            task.id
        );
    }
    let (plan, terminal) = project(revision, rounds, receipts, &requests)?;
    ensure!(
        fs::read(out.join(RECEIPTS))? == serde_json::to_vec_pretty(receipts)?,
        "published portfolio receipt bytes changed"
    );
    // The terminal file is the commit marker. An interruption must never
    // leave a previous generation looking current.
    for (staging, destination, data) in [(PLAN_TMP, PLAN, plan), (TERMINAL_TMP, TERMINAL, terminal)]
    {
        let path = out.join(staging);
        let mut file = fs::File::create_new(&path)?;
        file.write_all(&data)?;
        drop(file);
        fs::rename(path, out.join(destination))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
