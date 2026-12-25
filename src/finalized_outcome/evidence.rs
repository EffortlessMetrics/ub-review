//! Inputs owned by deterministic policy. Only the applicable obligation
//! inventory can introduce an ID. Omission of its evidence stays observable.

use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use super::{RevisionRef, StrictRevision};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
enum PolicySchema {
    #[serde(rename = "ub-review.required_policy.v1")]
    V1,
}

/// Supplied independently of the results, including obligations which never ran.
#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct RequiredPolicy(Policy);

impl RequiredPolicy {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        super::decode(bytes).map(Self)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Policy {
    schema: PolicySchema,
    policy_sha256: String,
    obligations: Vec<Obligation>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Obligation {
    id: String,
    executor: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Verdict {
    Satisfied,
    Violation,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Gap {
    Missing,
    StaleRevision,
    InvalidReceipt,
    PolicyMismatch,
    ExecutorMismatch,
    Deferred,
    Unsupported,
    TimedOut,
    AnalyzerUnavailable,
    RunnerUnavailable,
}

/// Only a validated terminal receipt can supply an affirmative verdict.
/// A raw failing exit code, unavailable tool or request is insufficient.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Terminal {
    Receipt {
        #[serde(with = "StrictRevision")]
        revision: RevisionRef,
        policy_sha256: String,
        executor: String,
        receipt_sha256: String,
        verdict: Verdict,
    },
    Unavailable {
        reason: Gap,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct RequiredEvidence {
    id: String,
    terminal: Terminal,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum CiEvidenceResult {
    Pass,
    Fail,
    NotProven,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct ObligationResult {
    id: String,
    result: Status,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Status {
    Satisfied,
    Violation,
    Unavailable(Gap),
}

pub(super) struct FrozenEvidence {
    pub(super) digest: String,
    pub(super) result: CiEvidenceResult,
    pub(super) obligations: Vec<ObligationResult>,
}

pub(super) fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && value.bytes().any(|b| b != b'0')
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:@+~#".contains(&b))
}

fn classify(
    obligation: &Obligation,
    terminal: Option<&Terminal>,
    revision: &RevisionRef,
    policy: &str,
) -> Status {
    match terminal {
        None => Status::Unavailable(Gap::Missing),
        Some(Terminal::Unavailable { reason }) => Status::Unavailable(*reason),
        Some(Terminal::Receipt {
            revision: observed,
            policy_sha256,
            executor,
            receipt_sha256,
            verdict,
        }) => {
            if !valid_digest(receipt_sha256) || observed.validate().is_err() {
                Status::Unavailable(Gap::InvalidReceipt)
            } else if observed != revision {
                Status::Unavailable(Gap::StaleRevision)
            } else if policy_sha256 != policy {
                Status::Unavailable(Gap::PolicyMismatch)
            } else if executor != &obligation.executor {
                Status::Unavailable(Gap::ExecutorMismatch)
            } else {
                match verdict {
                    Verdict::Satisfied => Status::Satisfied,
                    Verdict::Violation => Status::Violation,
                }
            }
        }
    }
}

#[derive(Serialize)]
struct DeterministicInputs<'a> {
    revision: &'a RevisionRef,
    policy_sha256: &'a str,
    obligations: BTreeMap<&'a str, &'a str>,
    receipts: BTreeMap<&'a str, &'a Terminal>,
}

pub(super) fn freeze(
    revision: &RevisionRef,
    policy: &RequiredPolicy,
    required: &[RequiredEvidence],
) -> Result<FrozenEvidence> {
    let policy = &policy.0;
    ensure!(valid_digest(&policy.policy_sha256), "invalid policy digest");
    let mut inputs = DeterministicInputs {
        revision,
        policy_sha256: &policy.policy_sha256,
        obligations: BTreeMap::new(),
        receipts: BTreeMap::new(),
    };
    for check in &policy.obligations {
        ensure!(
            valid_id(&check.id) && valid_id(&check.executor),
            "invalid required identity"
        );
        ensure!(
            inputs
                .obligations
                .insert(&check.id, &check.executor)
                .is_none(),
            "duplicate required obligation"
        );
    }
    for task in required {
        ensure!(
            inputs.obligations.contains_key(task.id.as_str()),
            "unregistered required evidence"
        );
        ensure!(
            inputs.receipts.insert(&task.id, &task.terminal).is_none(),
            "duplicate terminal evidence"
        );
    }
    let mut bytes = b"ub-review.ci-evidence-inputs.digest.v1\0".to_vec();
    serde_json::to_writer(&mut bytes, &inputs)?;
    let mut obligations = Vec::with_capacity(policy.obligations.len());
    for check in &policy.obligations {
        let result = classify(
            check,
            inputs.receipts.get(check.id.as_str()).copied(),
            revision,
            inputs.policy_sha256,
        );
        obligations.push(ObligationResult {
            id: check.id.clone(),
            result,
        });
    }
    obligations.sort_by(|left, right| left.id.cmp(&right.id));
    let result = if obligations
        .iter()
        .any(|row| row.result == Status::Violation)
    {
        CiEvidenceResult::Fail
    } else if !obligations.is_empty()
        && obligations
            .iter()
            .all(|row| row.result == Status::Satisfied)
    {
        CiEvidenceResult::Pass
    } else {
        CiEvidenceResult::NotProven
    };
    Ok(FrozenEvidence {
        digest: crate::sha256_hex(&bytes),
        result,
        obligations,
    })
}

/// The adapter supplies only required repository checks. No model,
/// compatibility or posting result can enter a verified receipt.
pub(super) struct Check {
    pub(super) executor: String,
    pub(super) result: std::result::Result<(String, Verdict), Gap>,
}

pub(super) fn assemble(
    revision: &RevisionRef,
    policy_sha256: String,
    checks: BTreeMap<String, Check>,
) -> (RequiredPolicy, Vec<RequiredEvidence>) {
    let mut policy = Policy {
        schema: PolicySchema::V1,
        policy_sha256,
        obligations: Vec::new(),
    };
    let mut required = Vec::new();
    for (id, check) in checks {
        policy.obligations.push(Obligation {
            id: id.clone(),
            executor: check.executor.clone(),
        });
        let terminal = match check.result {
            Ok((receipt_sha256, verdict)) => Terminal::Receipt {
                revision: revision.clone(),
                policy_sha256: policy.policy_sha256.clone(),
                executor: check.executor,
                receipt_sha256,
                verdict,
            },
            Err(reason) => Terminal::Unavailable { reason },
        };
        required.push(RequiredEvidence { id, terminal });
    }
    (RequiredPolicy(policy), required)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_receipt_and_frozen_evidence_keep_the_v1_digest_and_obligation_identity() -> Result<()>
    {
        let revision = RevisionRef {
            digest: "a".repeat(64),
            semantics: "candidate_head".into(),
            reviewed_commit: "b".repeat(40),
        };
        let check = Obligation {
            id: "format".into(),
            executor: "rustfmt".into(),
        };
        let config = RequiredPolicy(Policy {
            schema: PolicySchema::V1,
            policy_sha256: "c".repeat(64),
            obligations: vec![check.clone()],
        });
        let source = RequiredEvidence {
            id: "format".into(),
            terminal: Terminal::Receipt {
                revision: revision.clone(),
                policy_sha256: "c".repeat(64),
                executor: "rustfmt".into(),
                receipt_sha256: "d".repeat(64),
                verdict: Verdict::Satisfied,
            },
        };
        let frozen = freeze(&revision, &config, std::slice::from_ref(&source))?;
        let expected = FrozenEvidence {
            digest: "43d82de6b4ac8b86f88d60f83177a3dd1f08111aeb9b551a139a8a821cad1f5d".into(),
            result: CiEvidenceResult::Pass,
            obligations: vec![ObligationResult {
                id: "format".into(),
                result: Status::Satisfied,
            }],
        };
        assert_eq!(frozen.digest, expected.digest);
        assert_eq!(frozen.result, expected.result);
        assert_eq!(frozen.obligations, expected.obligations);
        let changed = RequiredEvidence {
            id: "format".into(),
            terminal: Terminal::Receipt {
                revision: revision.clone(),
                policy_sha256: "c".repeat(64),
                executor: "rustfmt".into(),
                receipt_sha256: "e".repeat(64),
                verdict: Verdict::Satisfied,
            },
        };
        let other = freeze(&revision, &config, &[changed])?;
        assert_eq!(other.result, CiEvidenceResult::Pass);
        assert_ne!(other.digest, frozen.digest);
        let denied = Terminal::Unavailable {
            reason: Gap::Unsupported,
        };
        assert_eq!(
            classify(&check, Some(&denied), &revision, &config.0.policy_sha256),
            Status::Unavailable(Gap::Unsupported)
        );
        assert_eq!(
            classify(&check, None, &revision, &config.0.policy_sha256),
            Status::Unavailable(Gap::Missing)
        );
        assert_eq!(
            classify(
                &check,
                Some(&source.terminal),
                &revision,
                &config.0.policy_sha256
            ),
            Status::Satisfied
        );
        let blocking = Terminal::Receipt {
            revision: revision.clone(),
            policy_sha256: "c".repeat(64),
            executor: "rustfmt".into(),
            receipt_sha256: "f".repeat(64),
            verdict: Verdict::Violation,
        };
        assert_eq!(
            classify(&check, Some(&blocking), &revision, &config.0.policy_sha256),
            Status::Violation
        );
        Ok(())
    }

    #[test]
    fn identities_and_hashes_do_not_accept_prose_or_sentinel_values() {
        assert!(valid_id("proof:hot-cli_1.95.0/cli@candidate+merge~01#1"));
        assert!(!valid_id(""));
        assert!(!valid_id(" \n"));
        assert!(!valid_id("not a verdict"));
        assert!(valid_digest(&"09af".repeat(16)));
        assert!(!valid_digest(&"0".repeat(64)));
        assert!(!valid_digest(&"F".repeat(64)));
        assert!(!valid_digest(&"1".repeat(63)));
        assert!(!valid_digest(&"1".repeat(65)));
    }
}
