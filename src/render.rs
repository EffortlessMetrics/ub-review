//! Review body rendering: compose the structured review body and the GitHub PR
//! review body from findings, observations, proof receipts, and shared context.

use crate::*;

#[expect(
    clippy::too_many_arguments,
    reason = "tracked in policy/allow.toml#clippy-too-many-arguments-artifact-writers"
)]
pub(crate) fn render_review_body(
    shared_context_id: &str,
    plan: &Plan,
    diff: &DiffContext,
    model_lanes: &[ModelLaneReceipt],
    missing_or_failed_sensor_evidence: &[SensorEvidenceIssue],
    missing_or_failed_model_evidence: &[ModelEvidenceIssue],
    inline_comments: &[ReviewInlineComment],
    summary_only_findings: &[SummaryOnlyFinding],
    observations: &[Observation],
    proof_receipts: &[ProofReceipt],
    review_body_max_bytes: usize,
    audience: ReviewBodyAudience,
) -> String {
    if matches!(audience, ReviewBodyAudience::PullRequest) {
        return render_pull_request_review_body(
            shared_context_id,
            plan,
            diff,
            missing_or_failed_sensor_evidence,
            missing_or_failed_model_evidence,
            inline_comments,
            summary_only_findings,
            observations,
            proof_receipts,
            review_body_max_bytes,
        );
    }

    let mut text = String::new();
    text.push_str(&format!(
        "# {}\n\n",
        pr_review_heading_for_diff_class(plan.diff_class)
    ));
    text.push_str(&format!("- Shared context: `{shared_context_id}`\n"));
    text.push_str(&format!("- Profile: `{}`\n", plan.profile_name));
    text.push_str(&format!("- Base: `{}`\n", plan.base));
    text.push_str(&format!("- Head: `{}`\n", plan.head));
    text.push_str(&format!(
        "- Changed files: `{}`\n",
        diff.changed_files.len()
    ));
    text.push_str(&format!("- Inline comments: `{}`\n", inline_comments.len()));
    text.push_str("\n## Decision\n\n");
    let disabled = matches!(audience, ReviewBodyAudience::Artifact(ModelMode::Off));
    let usable = !disabled
        && model_lanes
            .iter()
            .any(model_lane_is_usable_for_terminal_state);
    let has_findings = has_actionable_review_finding(inline_comments, summary_only_findings);
    if !usable {
        let reason = if disabled {
            "Model review was disabled and was not performed."
        } else {
            "No usable model lane output was available."
        };
        text.push_str(&format!(
            "- {reason} See the gate outcome for deterministic findings and Required evidence.\n"
        ));
    }
    if has_findings || usable {
        text.push_str(&format!(
            "- {}\n",
            review_decision(
                missing_or_failed_sensor_evidence,
                missing_or_failed_model_evidence,
                inline_comments,
                summary_only_findings
            )
        ));
    }

    text.push_str("\n## Confirmed findings\n\n");
    if inline_comments.is_empty() {
        text.push_str("- None validated for inline posting.\n");
    } else {
        for comment in inline_comments {
            text.push_str(&format!(
                "- `[{}]` `{}` `{}` at `{}`:{}: {} Evidence: {}\n",
                comment.lane,
                comment.severity,
                comment.confidence,
                comment.path,
                comment.line,
                escape_md(&comment.body),
                escape_md(&comment.evidence)
            ));
        }
    }

    text.push_str("\n## Summary-only findings\n\n");
    if summary_only_findings.is_empty() {
        text.push_str("- None.\n");
    } else {
        for finding in summary_only_findings {
            text.push_str(&format!(
                "- `[{}]` `{}` `{}`: {} Evidence: {}\n",
                finding.lane,
                finding.severity,
                finding.confidence,
                escape_md(&finding.reason),
                escape_md(&finding.evidence)
            ));
        }
    }

    text.push_str("\n## Failed objections\n\n");
    if !usable {
        text.push_str("- No usable model lane output supports a failed objection.\n");
    } else {
        let refuted = observations
            .iter()
            .filter(|item| item.status == "refuted")
            .count();
        text.push_str(&format!(
            "- Refuted observations in the review compiler input: `{refuted}`.\n"
        ));
    }
    text.push_str("- Missing evidence is not a failed objection; it is listed separately below.\n");

    text.push_str("\n## Residual risk\n\n");
    text.push_str(&format!(
        "- {}\n",
        residual_risk_for_diff_class(plan.diff_class)
    ));

    text.push_str("\n## Parked follow-ups\n\n");
    let parked = summary_only_findings
        .iter()
        .filter(|finding| is_parked_follow_up(finding))
        .collect::<Vec<_>>();
    if parked.is_empty() {
        text.push_str(
            "- No parked follow-up was promoted from ledger or lane evidence in this run.\n",
        );
    } else {
        for finding in parked {
            text.push_str(&format!(
                "- `[{}]` {} Evidence: {}\n",
                finding.lane,
                escape_md(&finding.reason),
                escape_md(&finding.evidence)
            ));
        }
    }

    let incomplete_proofs = proof_receipts
        .iter()
        .filter(|receipt| {
            receipt.result == "head_failed" || proof_receipt_is_missing_evidence(receipt)
        })
        .collect::<Vec<_>>();
    text.push_str("\n## Missing or failed evidence\n\n");
    if missing_or_failed_sensor_evidence.is_empty()
        && missing_or_failed_model_evidence.is_empty()
        && incomplete_proofs.is_empty()
    {
        text.push_str("- None recorded.\n");
    } else {
        for issue in missing_or_failed_sensor_evidence {
            text.push_str(&format!(
                "- Sensor `{}`: `{}` - {}\n",
                issue.sensor,
                issue.status,
                escape_md(&issue.reason)
            ));
        }
        for issue in missing_or_failed_model_evidence {
            text.push_str(&format!(
                "- Lane `{}` via `{}` model `{}` endpoint `{}`: `{}` - {}\n",
                issue.lane,
                issue.provider,
                issue.model,
                issue.endpoint_kind,
                issue.status,
                escape_md(&issue.reason)
            ));
        }
    }

    for receipt in incomplete_proofs {
        let revision = receipt.revision.as_ref().map_or_else(
            || {
                format!(
                    "revision unrecorded; legacy base `{}`, head `{}`",
                    init_markdown_inline_code(&receipt.base),
                    init_markdown_inline_code(&receipt.head),
                )
            },
            |revision| {
                format!(
                    "revision `{}`; `{}` commit `{}`",
                    init_markdown_inline_code(&revision.digest),
                    init_markdown_inline_code(&revision.semantics),
                    init_markdown_inline_code(&revision.reviewed_commit),
                )
            },
        );
        text.push_str(&format!(
            "- Recorded proof result `{}`: `review/proof_receipts.json#{}`; {}.\n",
            escape_md(&init_markdown_inline_code(&receipt.result)),
            escape_md(&init_markdown_inline_code(&receipt.id)),
            escape_md(&revision),
        ));
    }

    if audience.include_successful_lane_table() {
        text.push_str("\n## Model lanes\n\n");
        for lane in model_lanes {
            text.push_str(&format!(
                "- Lane: `{}`\n  Provider: `{}`\n  Model: `{}`\n  Status: `{}` - {}\n",
                lane.lane,
                lane.provider,
                lane.model,
                lane.status,
                escape_md(&lane.reason)
            ));
        }
    }
    cap_review_body(text, review_body_max_bytes)
}

#[expect(
    clippy::too_many_arguments,
    reason = "tracked in policy/allow.toml#clippy-too-many-arguments-artifact-writers"
)]
pub(crate) fn render_pull_request_review_body(
    _shared_context_id: &str,
    _plan: &Plan,
    diff: &DiffContext,
    _missing_or_failed_sensor_evidence: &[SensorEvidenceIssue],
    _missing_or_failed_model_evidence: &[ModelEvidenceIssue],
    inline_comments: &[ReviewInlineComment],
    summary_only_findings: &[SummaryOnlyFinding],
    observations: &[Observation],
    proof_receipts: &[ProofReceipt],
    review_body_max_bytes: usize,
) -> String {
    let mut text = String::new();
    // A finding and a failed objection can share a default lane/kind key.
    // Exclude the audit before it can supply the group's claim, evidence, or
    // disposition. Cross-lane conflict receipts still govern reconciliation.
    let public_observations = unique_review_observations(
        observations
            .iter()
            .filter(|observation| observation.source != MODEL_FAILED_OBJECTION_SOURCE),
    );
    let observation_items = unique_review_observations_by_claim(public_observations);
    let pr_observation_items = observation_items
        .iter()
        .filter(|observation| {
            !is_pr_body_artifact_only_observation(observation)
                && !observation
                    .sources
                    .iter()
                    .any(|source| source == CROSS_LANE_CONFLICT_SOURCE)
                && !is_unexecuted_proof_homework_text(&observation.claim)
                && !is_pr_body_stale_for_current_diff_observation(observation, diff)
                && !proof_receipts_answer_observation_test_witness_question(
                    proof_receipts,
                    observation,
                )
                && !diff_structurally_answers_observation_test_witness_question(diff, observation)
        })
        .collect::<Vec<_>>();
    let refuted_observations = pr_observation_items
        .iter()
        .copied()
        .filter(|observation| is_pr_body_refuted_observation(observation))
        .collect::<Vec<_>>();
    let missing_observations = pr_observation_items
        .iter()
        .copied()
        .filter(|observation| is_missing_evidence_observation(observation))
        .collect::<Vec<_>>();
    let parked_observations = pr_observation_items
        .iter()
        .copied()
        .filter(|observation| is_parked_observation(observation))
        .collect::<Vec<_>>();
    let verification_observations = pr_observation_items
        .iter()
        .copied()
        .filter(|observation| {
            !is_refuted_observation(observation)
                && !is_missing_evidence_observation(observation)
                && !is_parked_observation(observation)
                && !is_residual_risk_observation(observation)
                && is_verification_observation(observation)
        })
        .collect::<Vec<_>>();
    let concern_observations = pr_observation_items
        .iter()
        .copied()
        .filter(|observation| {
            !is_refuted_observation(observation)
                && !is_missing_evidence_observation(observation)
                && !is_parked_observation(observation)
                && !is_residual_risk_observation(observation)
                && !is_verification_observation(observation)
        })
        .collect::<Vec<_>>();
    let parked = unique_summary_review_findings(summary_only_findings.iter().filter(|finding| {
        !is_pr_body_artifact_only_finding(finding)
            && !is_pr_body_stale_for_current_diff(finding, diff)
            && !summary_finding_has_cross_lane_conflict(finding, &observation_items)
            && !proof_receipts_answer_summary_test_witness_question(proof_receipts, finding)
            && !diff_structurally_answers_summary_test_witness_question(diff, finding)
            && is_parked_follow_up(finding)
            && !summary_finding_matches_observations(finding, &observation_items)
    }));
    let verification_questions =
        unique_summary_review_findings(summary_only_findings.iter().filter(|finding| {
            !is_pr_body_artifact_only_finding(finding)
                && !is_unexecuted_proof_homework_text(&finding.reason)
                && !is_pr_body_stale_for_current_diff(finding, diff)
                && !summary_finding_has_cross_lane_conflict(finding, &observation_items)
                && !proof_receipts_answer_summary_test_witness_question(proof_receipts, finding)
                && !diff_structurally_answers_summary_test_witness_question(diff, finding)
                && !is_parked_follow_up(finding)
                && is_verification_question(finding)
                && !summary_finding_matches_observations(finding, &observation_items)
        }));
    let summary_concerns =
        unique_summary_review_findings(summary_only_findings.iter().filter(|finding| {
            !is_pr_body_artifact_only_finding(finding)
                && !is_unexecuted_proof_homework_text(&finding.reason)
                && !is_pr_body_stale_for_current_diff(finding, diff)
                && !summary_finding_has_cross_lane_conflict(finding, &observation_items)
                && !proof_receipts_answer_summary_test_witness_question(proof_receipts, finding)
                && !diff_structurally_answers_summary_test_witness_question(diff, finding)
                && !is_parked_follow_up(finding)
                && !is_verification_question(finding)
                && !summary_finding_matches_observations(finding, &observation_items)
        }));
    // A missing receipt is useful to a reviewer only when it is still linked
    // to a surviving missing-evidence observation. A receipt from another
    // lane or an already-answered question must remain artifact-only; the
    // presence of a failed proof elsewhere is not itself a public claim.
    let missing_proof_receipts = proof_receipts
        .iter()
        .filter(|receipt| {
            proof_receipt_is_missing_evidence(receipt)
                && missing_observations
                    .iter()
                    .any(|observation| proof_receipt_matches_observation(receipt, observation))
        })
        .collect::<Vec<_>>();
    let has_specific_missing_evidence =
        !missing_observations.is_empty() || !missing_proof_receipts.is_empty();
    let proof_result_receipts = proof_receipts
        .iter()
        .filter(|receipt| proof_receipt_is_public_test_proof_result(receipt))
        .collect::<Vec<_>>();
    let current_proof_failure = proof_receipts.iter().any(|receipt| {
        receipt.result == "head_failed" && !proof_receipt_has_contradictory_completion(receipt)
    });
    let finding_count = inline_comments.len() + summary_concerns.len() + concern_observations.len();
    let verification_count = verification_questions.len() + verification_observations.len();
    let has_test_proof_verification = verification_questions
        .iter()
        .any(summary_finding_is_test_proof_decision_question)
        || verification_observations
            .iter()
            .any(observation_is_test_proof_decision_question);
    let decision_sentence = pr_decision_sentence(PrDecisionContext {
        finding_count,
        verification_count,
        has_test_proof_verification,
        current_proof_failure,
    });
    let has_decision_item = decision_sentence.is_some();
    let has_reviewer_value_item = has_decision_item
        || !inline_comments.is_empty()
        || !proof_result_receipts.is_empty()
        || !parked.is_empty()
        || !parked_observations.is_empty()
        || has_specific_missing_evidence;
    if !has_reviewer_value_item {
        return String::new();
    }

    push_pr_decision(&mut text, decision_sentence);

    let summary_concerns = summary_concerns
        .into_iter()
        .filter(|finding| {
            !inline_comments
                .iter()
                .any(|comment| review_claims_match(&comment.body, &finding.reason))
        })
        .collect::<Vec<_>>();
    let concern_observations = concern_observations
        .into_iter()
        .filter(|observation| {
            !inline_comments
                .iter()
                .any(|comment| review_claims_match(&comment.body, &observation.claim))
        })
        .collect::<Vec<_>>();
    // One heading, emitted once. Inline comments lead because they are the
    // anchored findings; the summary-only items follow. Previously each group
    // opened its own `## Confirmed findings` block, so any review that had both
    // an inline comment and a summary finding shipped the same H2 twice.
    if !inline_comments.is_empty()
        || !summary_concerns.is_empty()
        || !concern_observations.is_empty()
    {
        push_confirmed_findings(
            &mut text,
            inline_comments.iter().map(|comment| comment.body.as_str()),
        );
        for observation in &concern_observations {
            render_review_observation(&mut text, observation, PrObservationTone::Signal);
        }
        for finding in summary_concerns {
            render_pr_model_signal(&mut text, &finding.reason);
        }
    }

    if !verification_questions.is_empty() {
        push_pr_section_heading(&mut text, "## Verification questions");
        for observation in &verification_observations {
            render_review_observation(&mut text, observation, PrObservationTone::Verification);
        }
        for finding in verification_questions {
            render_pr_model_verification(&mut text, &finding.reason);
        }
    } else if !verification_observations.is_empty() {
        push_pr_section_heading(&mut text, "## Verification questions");
        for observation in &verification_observations {
            render_review_observation(&mut text, observation, PrObservationTone::Verification);
        }
    }

    if !refuted_observations.is_empty() {
        push_pr_section_heading(&mut text, "## Refuted");
        for observation in &refuted_observations {
            render_review_observation(&mut text, observation, PrObservationTone::Signal);
        }
    }

    if !proof_result_receipts.is_empty() {
        if proof_result_receipts
            .iter()
            .any(|receipt| receipt.kind == "focused-build")
        {
            push_pr_section_heading(&mut text, "## Proof results");
        } else {
            push_pr_section_heading(&mut text, "## Test proof");
        }
        for receipt in proof_result_receipts {
            render_proof_receipt_summary(&mut text, receipt);
        }
    }

    if !parked.is_empty() {
        push_pr_section_heading(&mut text, "## Parked follow-ups");
        for observation in &parked_observations {
            render_review_observation(&mut text, observation, PrObservationTone::Signal);
        }
        for finding in parked {
            render_pr_model_signal(&mut text, &finding.reason);
        }
    } else if !parked_observations.is_empty() {
        push_pr_section_heading(&mut text, "## Parked follow-ups");
        for observation in &parked_observations {
            render_review_observation(&mut text, observation, PrObservationTone::Signal);
        }
    }

    if has_specific_missing_evidence {
        push_pr_section_heading(&mut text, "## Evidence gaps");
        for observation in &missing_observations {
            render_review_observation(&mut text, observation, PrObservationTone::Signal);
        }
        for receipt in missing_proof_receipts {
            render_missing_proof_receipt_summary(&mut text, receipt);
        }
    }

    cap_review_body(text, review_body_max_bytes)
}

fn push_pr_decision(text: &mut String, decision: Option<&str>) {
    if let Some(sentence) = decision {
        push_pr_section_heading(text, "## Decision");
        text.push_str("- ");
        text.push_str(sentence);
        text.push('\n');
    }
}

fn push_confirmed_findings<'a>(text: &mut String, comments: impl Iterator<Item = &'a str>) {
    push_pr_section_heading(text, "## Confirmed findings");
    for body in comments {
        render_pr_model_signal(text, body);
    }
}

/// The compiler emits a decision and a Markdown rendering of the same
/// findings sent inline. Reply-only delivery has no review container.
/// Recognize the complete renderer output, never a free-form decision or
/// an additional body-only item. Suggestions are fenced on the wire only.
fn inline_finding_prefix<'a>(
    body: &'a str,
    comments: &[GitHubReviewComment],
) -> Option<(String, &'a str)> {
    if comments.is_empty() {
        return None;
    }
    let mut rendered = String::new();
    push_pr_decision(
        &mut rendered,
        pr_decision_sentence(PrDecisionContext {
            finding_count: comments.len(),
            verification_count: 0,
            has_test_proof_verification: false,
            current_proof_failure: false,
        }),
    );
    let decision = rendered.clone();
    push_confirmed_findings(
        &mut rendered,
        comments.iter().map(|comment| comment.body.as_str()),
    );
    body.strip_prefix(&rendered).map(|rest| (decision, rest))
}

pub(crate) fn repeats_inline_findings(body: &str, comments: &[GitHubReviewComment]) -> bool {
    inline_finding_prefix(body, comments).is_some_and(|(_, rest)| rest.is_empty())
}

/// Keep the decision and every other item when the complete rendered inline
/// prefix is independently accounted for by the confirmed comments.
pub(crate) fn without_rendered_inline_findings(
    body: &str,
    comments: &[GitHubReviewComment],
) -> Option<String> {
    let (mut result, rest) = inline_finding_prefix(body, comments)?;
    if !rest.is_empty() && !rest.starts_with("\n## ") {
        push_pr_section_heading(&mut result, "## Confirmed findings");
    }
    result.push_str(rest);
    Some(result)
}

/// Open a PR-body section, separated from the previous one by exactly one
/// blank line.
///
/// This owns the separator invariant rather than leaving each call site to
/// hardcode a leading newline. Every section but `## Decision` used to embed
/// its own `\n` prefix, so whenever the decision sentence was suppressed the
/// posted review opened with a blank line — a visible glitch at the very top
/// of the body, and one that no `contains` assertion could catch.
fn push_pr_section_heading(text: &mut String, heading: &str) {
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(heading);
    text.push_str("\n\n");
}

/// Return true only when the receipt carries an exact identity emitted by the
/// surviving observation. Lane ownership is intentionally insufficient: a
/// lane may ask several unrelated questions, and one of those receipts must
/// not make every other question public.
fn proof_receipt_matches_observation(
    receipt: &ProofReceipt,
    observation: &ObservationGroup,
) -> bool {
    receipt.request_ids.iter().any(|request_id| {
        request_id == &observation.id
            || request_id == &observation.dedupe_key
            || observation
                .observation_ids
                .iter()
                .any(|id| id == request_id)
    })
}
