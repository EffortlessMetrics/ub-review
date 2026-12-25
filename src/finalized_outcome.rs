//! Pure, shadow-only outcome algebra (#958). No artifact reads or enforcement.
//!
//! The caller supplies the admitted identity and applicable deterministic
//! obligations independently of the reported terminal work. Receipt validation
//! belongs to the source adapters. This reducer checks their joins and freezes
//! the CI inputs before inspecting review, delivery or run health.

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    review_judgment::ReviewResult,
    revision_identity::{RevisionIdentity, RevisionRef},
};

mod evidence;
pub(crate) mod shadow;

pub use evidence::RequiredPolicy;
use evidence::{CiEvidenceResult, ObligationResult, RequiredEvidence};

// Keep the existing RevisionRef wire layout. This contract also rejects
// unexpected nested fields without tightening unrelated compatibility readers.
#[derive(Deserialize, Serialize)]
#[serde(remote = "RevisionRef", deny_unknown_fields)]
struct StrictRevision {
    digest: String,
    semantics: String,
    reviewed_commit: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
enum FactsSchema {
    #[serde(rename = "ub-review.terminal_facts.v1")]
    V1,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
enum OutcomeSchema {
    #[serde(rename = "ub-review.finalized_outcome.v1")]
    V1,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ReviewPolicy {
    Advisory,
    Required,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ReviewGap {
    ProviderUnavailable,
    MalformedResponse,
    BudgetExhausted,
    NoApplicableLane,
    RunnerUnavailable,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Review {
    Disabled {},
    PartialFindings {
        policy: ReviewPolicy,
    },
    Evaluated {
        policy: ReviewPolicy,
        result: ReviewResult,
    },
    Unavailable {
        policy: ReviewPolicy,
        reason: ReviewGap,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ReviewAvailability {
    Disabled,
    Evaluated,
    Partial,
    Unavailable(ReviewGap),
}

impl Review {
    fn summary(self) -> (ReviewResult, ReviewAvailability, bool) {
        match self {
            Self::Disabled {} => (ReviewResult::NotProven, ReviewAvailability::Disabled, false),
            Self::PartialFindings { policy } => (
                ReviewResult::Findings,
                ReviewAvailability::Partial,
                policy == ReviewPolicy::Required,
            ),
            Self::Evaluated { policy, result } => (
                result,
                ReviewAvailability::Evaluated,
                policy == ReviewPolicy::Required
                    && matches!(result, ReviewResult::Limited | ReviewResult::NotProven),
            ),
            Self::Unavailable { policy, reason } => (
                ReviewResult::NotProven,
                ReviewAvailability::Unavailable(reason),
                policy == ReviewPolicy::Required,
            ),
        }
    }
}

/// The post adapter (#959) owns HTTP receipt and transaction validation.
/// A prepared payload has no way to become confirmed on its own.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Delivery {
    NotNeeded {},
    Prepared {},
    Confirmed {
        #[serde(with = "StrictRevision")]
        revision: RevisionRef,
        pr_head_commit: String,
        receipt_sha256: String,
    },
    Failed {},
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum DeliveryResult {
    NotNeeded,
    Prepared,
    Confirmed,
    Failed,
}

impl Delivery {
    fn result(&self, identity: &RevisionIdentity) -> DeliveryResult {
        match self {
            Self::NotNeeded {} => DeliveryResult::NotNeeded,
            Self::Prepared {} => DeliveryResult::Prepared,
            Self::Confirmed {
                revision,
                pr_head_commit,
                receipt_sha256,
            } if *revision == identity.revision_ref()
                && identity
                    .candidate_head_commit()
                    .is_ok_and(|head| pr_head_commit == head)
                && evidence::valid_digest(receipt_sha256) =>
            {
                DeliveryResult::Confirmed
            }
            Self::Confirmed { .. } | Self::Failed {} => DeliveryResult::Failed,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum RunHealth {
    Complete,
    RunnerUnavailable,
    AnalyzerUnavailable,
    InternalFailure,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum RunResult {
    Success,
    CodeFailure,
    EvidenceUnavailable,
    DeliveryFailure,
    InternalFailure,
}

// Serde can accept positional arrays for records and unit enum objects for
// string tokens. V1 requires the serialized JSON types at every nesting level.
// Decode the typed record first so duplicate fields are still observable.
fn decode<T: DeserializeOwned + Serialize>(bytes: &[u8]) -> Result<T> {
    let value: T = serde_json::from_slice(bytes)?;
    let supplied: serde_json::Value = serde_json::from_slice(bytes)?;
    ensure!(
        serde_json::to_value(&value)? == supplied,
        "invalid v1 record shape"
    );
    Ok(value)
}

/// Every field is mandatory. An empty receipt list cannot erase an obligation.
#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct TerminalFacts(Facts);

impl TerminalFacts {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        decode(bytes).map(Self)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Facts {
    schema: FactsSchema,
    #[serde(with = "StrictRevision")]
    revision: RevisionRef,
    required: Vec<RequiredEvidence>,
    review: Review,
    delivery: Delivery,
    health: RunHealth,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Record {
    schema: OutcomeSchema,
    #[serde(with = "StrictRevision")]
    revision: RevisionRef,
    ci_inputs_sha256: String,
    ci_evidence_result: CiEvidenceResult,
    obligations: Vec<ObligationResult>,
    review_result: ReviewResult,
    review_availability: ReviewAvailability,
    delivery_result: DeliveryResult,
    run_result: RunResult,
}

/// Only reduction or exact recomputation constructs this value.
#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct FinalizedOutcome(Record);

/// Reduce typed facts for the independently admitted canonical revision.
/// No legacy conclusion, model judgment or delivery data enters the CI digest.
pub fn finalize(
    admitted: &str,
    policy: &RequiredPolicy,
    facts: &TerminalFacts,
) -> Result<FinalizedOutcome> {
    let facts = &facts.0;
    let identity = RevisionIdentity::from_canonical(admitted)?;
    let revision = identity.revision_ref();
    ensure!(facts.revision == revision, "terminal revision mismatch");
    let ci = evidence::freeze(&revision, policy, &facts.required)?;
    let (review_result, review_availability, review_incomplete) = facts.review.summary();
    let delivery_result = facts.delivery.result(&identity);
    // The run summary has a single reason. Preserve the independent results
    // even when two or more failures occur together.
    let run_result = if facts.health == RunHealth::InternalFailure {
        RunResult::InternalFailure
    } else if ci.result == CiEvidenceResult::Fail {
        RunResult::CodeFailure
    } else if delivery_result == DeliveryResult::Failed {
        RunResult::DeliveryFailure
    } else if ci.result == CiEvidenceResult::NotProven
        || facts.health != RunHealth::Complete
        || delivery_result == DeliveryResult::Prepared
        || review_incomplete
    {
        RunResult::EvidenceUnavailable
    } else {
        RunResult::Success
    };
    Ok(FinalizedOutcome(Record {
        schema: OutcomeSchema::V1,
        revision,
        ci_inputs_sha256: ci.digest,
        ci_evidence_result: ci.result,
        obligations: ci.obligations,
        review_result,
        review_availability,
        delivery_result,
        run_result,
    }))
}

/// Verify an untrusted record against the same independently supplied inputs.
pub fn verify(
    admitted: &str,
    policy: &RequiredPolicy,
    facts: &TerminalFacts,
    claimed: &[u8],
) -> Result<FinalizedOutcome> {
    let actual: Record = decode(claimed)?;
    let expected = finalize(admitted, policy, facts)?;
    ensure!(actual == expected.0, "finalized outcome mismatch");
    Ok(expected)
}

#[cfg(test)]
mod tests;
