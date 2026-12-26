//! Review text rendering: observation rendering, PR signal formatting,
//! proof receipt summaries, body section helpers, diff line parsing,
//! and hashing utilities (cleanup train step 51, pure code motion).

use std::collections::BTreeMap;

use crate::*;

pub(crate) fn render_review_observation(
    text: &mut String,
    observation: &ObservationGroup,
    tone: PrObservationTone,
) {
    match tone {
        PrObservationTone::Signal => render_pr_model_signal(text, &observation.claim),
        PrObservationTone::Verification => render_pr_model_verification(text, &observation.claim),
    }
}

pub(crate) fn render_pr_signal(text: &mut String, value: &str) {
    let sentence = pr_sentence(value);
    text.push_str(&format!("- {}\n", escape_md(&sentence)));
}

pub(crate) fn render_pr_verification(text: &mut String, value: &str) {
    let sentence = verification_sentence(value);
    text.push_str(&format!("- {}\n", escape_md(&sentence)));
}

pub(crate) fn render_pr_model_signal(text: &mut String, value: &str) {
    render_pr_signal(text, &reviewer_facing_pr_text(value));
}

pub(crate) fn render_pr_model_verification(text: &mut String, value: &str) {
    render_pr_verification(text, &reviewer_facing_pr_text(value));
}

pub(crate) fn reviewer_facing_pr_text(value: &str) -> String {
    let mut text = value.trim();
    if let Some(stripped) = strip_bracketed_lane_prefix(text) {
        text = stripped;
    }
    if let Some(stripped) = strip_raw_lane_metadata_prefix(text) {
        text = stripped;
    }
    strip_embedded_evidence_label(text).trim().to_owned()
}

pub(crate) fn strip_bracketed_lane_prefix(value: &str) -> Option<&str> {
    let trimmed = value.trim_start();
    if !trimmed.starts_with('[') {
        return None;
    }
    let mut depth = 0usize;
    let mut escaped = false;
    let mut end = None;
    for (index, ch) in trimmed.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(index);
                    break;
                }
            }
            _ => {}
        }
    }
    let end = end?;
    if end > 80 {
        return None;
    }
    // A Markdown link or reference begins with a bracketed label too, but
    // that label is part of the finding rather than internal lane metadata.
    if trimmed[end + 1..].starts_with(['(', '[']) {
        return None;
    }
    Some(trimmed[end + 1..].trim_start())
}

pub(crate) fn strip_raw_lane_metadata_prefix(value: &str) -> Option<&str> {
    let lower = value.to_ascii_lowercase();
    let at_index = lower.find(" at ")?;
    let prefix = lower[..at_index].trim();
    if !prefix
        .split_whitespace()
        .all(|token| matches!(token, "blocker" | "high" | "medium" | "low" | "medium-high"))
    {
        return None;
    }
    let after_at = &value[at_index + 4..];
    let body_index = after_at.find(": ")?;
    Some(after_at[body_index + 2..].trim_start())
}

pub(crate) fn strip_embedded_evidence_label(value: &str) -> &str {
    for marker in [" Evidence:", " evidence:"] {
        if let Some(index) = value.find(marker) {
            return value[..index].trim_end();
        }
    }
    value
}

pub(crate) fn render_proof_receipt_summary(text: &mut String, receipt: &ProofReceipt) {
    if proof_receipt_has_contradictory_completion(receipt) {
        render_pr_signal(
            text,
            "Focused proof has contradictory completion metadata; evidence remains incomplete.",
        );
        return;
    }

    let command = receipt
        .commands
        .first()
        .map(|command| command.command.as_str())
        .unwrap_or("focused test");
    let head_status =
        proof_command_outcome(receipt, "head").unwrap_or_else(|| "HEAD status unknown".to_owned());
    let head_only_status = proof_command_status_for_side(receipt, "head")
        .unwrap_or_else(|| "status unknown".to_owned());
    let base_plus_tests_status = proof_command_outcome(receipt, "base-plus-tests")
        .unwrap_or_else(|| "base+tests status unknown".to_owned());
    let summary = match receipt.result.as_str() {
        "head_passed" if receipt.kind == "focused-build" => {
            format!("Focused build proof passed: `{command}`.")
        }
        "head_failed" if receipt.kind == "focused-build" => {
            format!("Focused build proof failed: `{command}`.")
        }
        "discriminating" => format!(
            "Focused red/green proof discriminates the patch: {head_status} and {base_plus_tests_status} for `{command}`."
        ),
        "non_discriminating" => format!(
            "Focused red/green proof did not discriminate the patch: {head_status} and {base_plus_tests_status} for `{command}`."
        ),
        "head_passed" => format!(
            "Focused HEAD proof {head_only_status}: `{command}`. Base+tests red/green was not run in this v0 proof."
        ),
        "head_failed" => format!(
            "Focused HEAD proof {head_only_status}: `{command}`. This is a current failure, not a red/green witness."
        ),
        _ => format!(
            "Focused proof result `{}` for `{}` is recorded in artifacts.",
            receipt.result, command
        ),
    };
    render_pr_signal(text, &summary);
}

pub(crate) fn proof_command_outcome(receipt: &ProofReceipt, side: &str) -> Option<String> {
    let command = receipt
        .commands
        .iter()
        .find(|command| command.side == side)?;
    let side_label = match side {
        "head" => "HEAD",
        "base-plus-tests" => "base+tests",
        other => other,
    };
    let outcome = format!("{side_label} {}", proof_command_status(command));
    Some(outcome)
}

pub(crate) fn proof_command_status_for_side(receipt: &ProofReceipt, side: &str) -> Option<String> {
    receipt
        .commands
        .iter()
        .find(|command| command.side == side)
        .map(proof_command_status)
}

pub(crate) fn proof_command_status(command: &ProofCommandReceipt) -> String {
    let mut outcome = command.status.clone();
    if let Some(exit_code) = command.exit_code {
        outcome.push_str(&format!(" (exit {exit_code})"));
    }
    if command.timed_out && !outcome.contains("timed_out") {
        outcome.push_str(" (timed out)");
    }
    outcome
}

pub(crate) fn render_missing_proof_receipt_summary(text: &mut String, receipt: &ProofReceipt) {
    let command = receipt
        .commands
        .first()
        .map(|command| command.command.as_str())
        .unwrap_or("focused test");
    let summary = match receipt.result.as_str() {
        "base_patch_failed" => format!(
            "Base+tests proof was unavailable for `{command}` because the test-only patch did not apply cleanly."
        ),
        "test_execution_unproven" => {
            let side = if receipt
                .commands
                .iter()
                .any(|command| command.side == "base-plus-tests")
            {
                "base+tests"
            } else {
                "HEAD"
            };
            format!(
                "No matching completed Rust test on {side} for `{command}`. Check compilation and the test filter before claiming a repair."
            )
        }
        "terminated_without_exit_code" => {
            format!(
                "Focused proof terminated without an exit code for `{command}`; no established test verdict."
            )
        }
        "non_discriminating" => {
            let head_status = proof_command_outcome(receipt, "head")
                .unwrap_or_else(|| "HEAD status unknown".to_owned());
            let base_plus_tests_status = proof_command_outcome(receipt, "base-plus-tests")
                .unwrap_or_else(|| "base+tests status unknown".to_owned());
            format!(
                "Focused red/green proof did not discriminate the patch: {head_status} and {base_plus_tests_status} for `{command}`."
            )
        }
        "timed_out" => match receipt
            .commands
            .iter()
            .find(|command| command.timed_out || command.status == "timed_out")
        {
            Some(timed_out) => format!(
                "Focused proof timed out for `{}`; logs are in artifacts.",
                timed_out.command
            ),
            None => "Focused proof timed out; details are in artifacts.".to_owned(),
        },
        "skipped_budget" => {
            format!(
                "Focused proof was skipped by budget for `{command}`; plan details are in artifacts."
            )
        }
        "skipped_profile" => {
            format!(
                "Focused proof was unavailable for `{command}`; profile/tool details are in artifacts."
            )
        }
        _ => format!(
            "Focused proof result `{}` for `{}` needs artifact review.",
            receipt.result, command
        ),
    };
    render_pr_signal(text, &summary);
}

pub(crate) fn verification_sentence(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return "Confirm the unresolved review question.".to_owned();
    }
    let without_trailing = trimmed.trim_end_matches(&['.', '!', '?'][..]).trim();
    if without_trailing.is_empty() {
        return "Confirm the unresolved review question.".to_owned();
    }
    if is_actionable_verification_sentence(trimmed) {
        return pr_sentence(trimmed);
    }
    format!("Confirm {}.", lower_first_ascii(without_trailing))
}

pub(crate) fn is_actionable_verification_sentence(value: &str) -> bool {
    let normalized = value.trim_start().to_ascii_lowercase();
    value.trim_end().ends_with('?')
        || [
            "confirm ", "verify ", "check ", "ensure ", "run ", "add ", "can ", "does ", "do ",
            "is ", "are ", "will ", "should ", "could ", "did ",
        ]
        .iter()
        .any(|prefix| normalized.starts_with(prefix))
}

pub(crate) fn pr_sentence(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return "See review artifacts for the recorded evidence.".to_owned();
    }
    if trimmed
        .chars()
        .next_back()
        .is_some_and(|ch| matches!(ch, '.' | '!' | '?'))
    {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.")
    }
}

pub(crate) fn lower_first_ascii(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if first.is_ascii_uppercase() => {
            format!("{}{}", first.to_ascii_lowercase(), chars.as_str())
        }
        Some(_) => value.to_owned(),
        None => String::new(),
    }
}

pub(crate) fn review_decision(
    missing_or_failed_sensor_evidence: &[SensorEvidenceIssue],
    missing_or_failed_model_evidence: &[ModelEvidenceIssue],
    inline_comments: &[ReviewInlineComment],
    summary_only_findings: &[SummaryOnlyFinding],
) -> &'static str {
    if has_actionable_review_finding(inline_comments, summary_only_findings) {
        "Needs reviewer attention before upstream: grounded findings or summary-only concerns remain."
    } else if !missing_or_failed_sensor_evidence.is_empty()
        || !missing_or_failed_model_evidence.is_empty()
    {
        "The review compiler retained no actionable inline or summary-only findings. Evidence is incomplete. See `review/gate_outcome.json` for the gate decision."
    } else {
        "The review compiler retained no actionable inline or summary-only findings. See `review/gate_outcome.json` for the gate decision."
    }
}

pub(crate) fn has_actionable_review_finding(
    inline_comments: &[ReviewInlineComment],
    summary_only_findings: &[SummaryOnlyFinding],
) -> bool {
    inline_comments
        .iter()
        .any(|comment| matches!(comment.severity.as_str(), "blocker" | "high" | "medium"))
        || summary_only_findings
            .iter()
            .any(|finding| matches!(finding.severity.as_str(), "blocker" | "high" | "medium"))
}

pub(crate) fn has_reviewer_value(inline_comments: &[ReviewInlineComment], pr_body: &str) -> bool {
    !inline_comments.is_empty() || pr_body_has_reviewer_value(pr_body)
}

pub(crate) fn is_parked_follow_up(finding: &SummaryOnlyFinding) -> bool {
    let reason = finding.reason.to_ascii_lowercase();
    let evidence = finding.evidence.to_ascii_lowercase();
    reason.contains("parked")
        || reason.contains("follow-up")
        || evidence.contains("parked")
        || evidence.contains("follow-up")
}

pub(crate) const REVIEW_BODY_TRUNCATED_SUFFIX: &str =
    "\n\n[review body truncated; see review artifacts]\n";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewOutputDegradationReceipt {
    pub(crate) schema: String,
    pub(crate) exact_head_sha: String,
    pub(crate) original_bytes: usize,
    pub(crate) final_bytes: usize,
    pub(crate) original_item_count: usize,
    pub(crate) final_item_count: usize,
    pub(crate) selected_mode: String,
    pub(crate) retained_topic_ids: Vec<String>,
    pub(crate) dropped_topics: Vec<ReviewOutputDroppedTopic>,
    pub(crate) max_bytes: usize,
    pub(crate) max_bullets: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewOutputDroppedTopic {
    pub(crate) topic_id: String,
    pub(crate) reason: String,
}

#[derive(Clone, Debug)]
struct OutputTopic {
    id: String,
    content_key: String,
    section: String,
    text: String,
    rank: u8,
}

/// Apply the human-facing output budget after admission and claim
/// reconciliation. Topic identity and ranking are content-derived, so
/// reversing arrival order cannot change the retained set. The lossless
/// artifact body is produced separately by the compiler and is not reduced by
/// this function.
pub(crate) fn degrade_review_body(
    text: String,
    max_bytes: usize,
    max_bullets: usize,
    exact_head_sha: &str,
) -> (String, ReviewOutputDegradationReceipt) {
    let original_bytes = text.len();
    let all_topics = output_topics(&text);
    let original_item_count = all_topics.len();
    if original_bytes <= max_bytes && original_item_count <= max_bullets {
        let retained_topic_ids = all_topics.iter().map(|topic| topic.id.clone()).collect();
        return (
            text.clone(),
            output_degradation_receipt(
                exact_head_sha,
                original_bytes,
                original_bytes,
                original_item_count,
                original_item_count,
                "full",
                retained_topic_ids,
                Vec::new(),
                max_bytes,
                max_bullets,
            ),
        );
    }

    let mut dropped_topics = Vec::new();
    let mut unique = Vec::new();
    for topic in all_topics {
        if let Some(existing) = unique
            .iter_mut()
            .find(|existing: &&mut OutputTopic| existing.content_key == topic.content_key)
        {
            let existing = existing as &mut OutputTopic;
            let replace = (topic.rank, topic.section.as_str(), topic.id.as_str())
                > (
                    existing.rank,
                    existing.section.as_str(),
                    existing.id.as_str(),
                );
            if replace {
                dropped_topics.push(ReviewOutputDroppedTopic {
                    topic_id: existing.id.clone(),
                    reason: "duplicate_evidence_folded_into_stronger_topic".to_owned(),
                });
                *existing = topic;
            } else {
                dropped_topics.push(ReviewOutputDroppedTopic {
                    topic_id: topic.id,
                    reason: "duplicate_evidence_folded_into_existing_topic".to_owned(),
                });
            }
        } else {
            unique.push(topic);
        }
    }
    unique.sort_by(output_topic_order);

    let had_unique_topics = !unique.is_empty();
    let mut retained = unique;
    while retained.len() > max_bullets {
        if let Some(topic) = retained.pop() {
            dropped_topics.push(ReviewOutputDroppedTopic {
                topic_id: topic.id,
                reason: "lower_evidence_value_or_bullet_budget".to_owned(),
            });
        }
    }
    let mut candidate = render_output_topics(&retained);
    while candidate.len() > max_bytes {
        let Some(topic) = retained.pop() else {
            break;
        };
        dropped_topics.push(ReviewOutputDroppedTopic {
            topic_id: topic.id,
            reason: "lower_evidence_value_or_body_budget".to_owned(),
        });
        candidate = render_output_topics(&retained);
    }

    let (final_body, selected_mode) = if candidate.is_empty() {
        (
            String::new(),
            if had_unique_topics {
                "inline_only"
            } else {
                "artifact_only"
            },
        )
    } else if retained.len() < original_item_count {
        (candidate, "concise_summary")
    } else {
        (candidate, "recompressed")
    };
    retained.sort_by(|left, right| left.id.cmp(&right.id));
    dropped_topics.sort_by(|left, right| left.topic_id.cmp(&right.topic_id));
    let retained_topic_ids = retained
        .into_iter()
        .map(|topic| topic.id)
        .collect::<Vec<_>>();
    let final_item_count = retained_topic_ids.len();
    let final_bytes = final_body.len();
    let receipt = output_degradation_receipt(
        exact_head_sha,
        original_bytes,
        final_bytes,
        original_item_count,
        final_item_count,
        selected_mode,
        retained_topic_ids,
        dropped_topics,
        max_bytes,
        max_bullets,
    );
    (final_body, receipt)
}

#[expect(
    clippy::too_many_arguments,
    reason = "the degradation receipt fields are the persisted output contract"
)]
fn output_degradation_receipt(
    exact_head_sha: &str,
    original_bytes: usize,
    final_bytes: usize,
    original_item_count: usize,
    final_item_count: usize,
    selected_mode: &str,
    retained_topic_ids: Vec<String>,
    dropped_topics: Vec<ReviewOutputDroppedTopic>,
    max_bytes: usize,
    max_bullets: usize,
) -> ReviewOutputDegradationReceipt {
    ReviewOutputDegradationReceipt {
        schema: OUTPUT_DEGRADATION_SCHEMA.to_owned(),
        exact_head_sha: exact_head_sha.to_owned(),
        original_bytes,
        final_bytes,
        original_item_count,
        final_item_count,
        selected_mode: selected_mode.to_owned(),
        retained_topic_ids,
        dropped_topics,
        max_bytes,
        max_bullets,
    }
}

fn output_topic_id(text: &str, occurrence: usize) -> String {
    let digest = sha256_hex(format!("{text}:{occurrence}").as_bytes());
    format!("topic-{}-{occurrence}", &digest[..16])
}

/// Reduction can retain a later, stronger copy. Its occurrence number is
/// from the original input, so re-numbering the retained lines is unsound.
pub(crate) fn topic_ordinal(id: &str, total: usize) -> Option<usize> {
    let (hash, raw) = id.strip_prefix("topic-")?.split_once('-')?;
    let ordinal = raw.parse::<usize>().ok()?;
    let hex = hash
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
    (hash.len() == 16 && hex && ordinal < total && raw == ordinal.to_string()).then_some(ordinal)
}

pub(crate) fn verify_reduced_topics(
    body: &str,
    ids: &[String],
    original: usize,
) -> Result<std::collections::BTreeSet<String>> {
    let mut topics = output_topics(body);
    let mut distinct = std::collections::BTreeSet::new();
    anyhow::ensure!(
        !topics.is_empty() && topics.len() == ids.len(),
        "incorrect number of retained topics"
    );
    // Both lists are already capped by the compiler's twelve-bullet limit.
    for id in ids {
        let ordinal = topic_ordinal(id, original).context("invalid retained topic ID")?;
        let index = topics
            .iter()
            .position(|topic| output_topic_id(&topic.text, ordinal).eq(id))
            .context("retained topic differs from compiler output")?;
        distinct.insert(topics.swap_remove(index).text);
    }
    Ok(distinct)
}

fn output_topics(text: &str) -> Vec<OutputTopic> {
    let mut section = String::new();
    let mut in_fenced_block = false;
    let mut topics = text
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with("```") {
                in_fenced_block = !in_fenced_block;
                return None;
            }
            if in_fenced_block {
                return None;
            }
            if line.starts_with("## ") {
                section = line.trim().to_owned();
                return None;
            }
            let topic_text = line
                .trim_start()
                .strip_prefix("- ")
                .or_else(|| (section == "## Reporter summary").then_some(line.trim()))?
                .trim();
            if topic_text.is_empty() {
                return None;
            }
            // Ranking tokens discard syntax, but duplicate identity must retain
            // operators, case and literal whitespace that can change a claim.
            let normalized = topic_text.to_owned();
            Some(OutputTopic {
                id: String::new(),
                content_key: normalized,
                section: section.clone(),
                text: topic_text.to_owned(),
                rank: output_topic_rank(&section, topic_text),
            })
        })
        .collect::<Vec<_>>();
    let mut occurrences = BTreeMap::<String, usize>::new();
    for topic in &mut topics {
        let occurrence = occurrences.entry(topic.content_key.clone()).or_default();
        topic.id = output_topic_id(&topic.content_key, *occurrence);
        *occurrence += 1;
    }
    topics
}

fn normalize_output_topic(text: &str) -> String {
    text.split_whitespace()
        .map(|word| word.trim_matches(|character: char| !character.is_alphanumeric()))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn output_topic_rank(section: &str, text: &str) -> u8 {
    let tokens = normalize_output_topic(text);
    let tokens = tokens.split_whitespace().collect::<Vec<_>>();
    let rank_by_section: &[(&[&str], u8)] = &[
        (
            &["## Confirmed findings", "## Test proof", "## Proof results"],
            5,
        ),
        (
            &[
                "## Verification questions",
                "## Evidence gaps",
                "## Missing evidence",
                "## Missing or failed evidence",
            ],
            4,
        ),
        (&["## Refuted", "## Summary-only findings"], 3),
        (&["## Parked follow-ups", "## Suggested follow-up"], 2),
    ];
    let mut rank = rank_by_section
        .iter()
        .find_map(|(sections, value)| {
            sections
                .iter()
                .find(|candidate| **candidate == section)
                .map(|_| *value)
        })
        .unwrap_or(1);
    if ["executed", "receipt", "confirmed", "reproduced"]
        .iter()
        .any(|marker| tokens.contains(marker))
    {
        rank = rank.saturating_add(2);
    }
    if tokens.contains(&"blocker") || tokens.contains(&"high") {
        rank = rank.saturating_add(2);
    } else if tokens.contains(&"medium") {
        rank = rank.saturating_add(1);
    }
    rank
}

fn output_topic_order(left: &OutputTopic, right: &OutputTopic) -> std::cmp::Ordering {
    right
        .rank
        .cmp(&left.rank)
        .then_with(|| left.id.cmp(&right.id))
}

fn render_output_topics(topics: &[OutputTopic]) -> String {
    if topics.is_empty() {
        return String::new();
    }
    let mut sections = BTreeMap::<String, Vec<&OutputTopic>>::new();
    for topic in topics {
        sections
            .entry(topic.section.clone())
            .or_default()
            .push(topic);
    }
    let mut output = String::new();
    for section in [
        "## Decision",
        "## Reporter summary",
        "## Confirmed findings",
        "## Summary-only findings",
        "## Verification questions",
        "## Test proof",
        "## Proof results",
        "## Refuted",
        "## Failed objections",
        "## Residual risk",
        "## Evidence gaps",
        "## Missing evidence",
        "## Missing or failed evidence",
        "## Parked follow-ups",
        "## Suggested follow-up",
    ] {
        let Some(mut section_topics) = sections.remove(section) else {
            continue;
        };
        section_topics.sort_by(|left, right| output_topic_order(left, right));
        output.push_str(section);
        output.push_str("\n\n");
        for topic in section_topics {
            output.push_str("- ");
            output.push_str(&topic.text);
            output.push('\n');
        }
    }
    for (section, mut section_topics) in sections {
        section_topics.sort_by(|left, right| output_topic_order(left, right));
        output.push_str(&section);
        output.push_str("\n\n");
        for topic in section_topics {
            output.push_str("- ");
            output.push_str(&topic.text);
            output.push('\n');
        }
    }
    output.trim_end().to_owned() + "\n"
}
const REVIEW_BODY_REQUIRED_HEADINGS: [&str; 7] = [
    "## Decision",
    "## Confirmed findings",
    "## Summary-only findings",
    "## Failed objections",
    "## Residual risk",
    "## Parked follow-ups",
    "## Missing or failed evidence",
];

pub(crate) fn cap_review_body(text: String, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    if REVIEW_BODY_REQUIRED_HEADINGS
        .iter()
        .all(|heading| text.contains(heading))
        && let Some(compact) = compact_review_body_sections(&text, max_bytes)
    {
        return compact;
    }
    cap_text_prefix(text, max_bytes)
}

#[cfg(test)]
pub(crate) fn cap_review_body_bullets(text: String, max_bullets: usize) -> String {
    let mut bullets = 0usize;
    let mut dropped = false;
    let mut output = String::with_capacity(text.len());
    for line in text.lines() {
        let trimmed = line.trim_start();
        let is_bullet = trimmed.starts_with("- ") || trimmed.starts_with("* ");
        if is_bullet {
            if bullets >= max_bullets {
                dropped = true;
                continue;
            }
            bullets += 1;
        }
        output.push_str(line);
        output.push('\n');
    }
    if dropped {
        output.push_str(REVIEW_BODY_TRUNCATED_SUFFIX);
    }
    output
}

pub(crate) fn compact_review_body_sections(text: &str, max_bytes: usize) -> Option<String> {
    for section_budget in [180, 120, 80, 48, 0] {
        let mut compact = String::new();
        if let Some(first_heading) = first_required_heading_index(text) {
            let prefix = text[..first_heading].trim_end();
            append_review_excerpt(&mut compact, prefix, 220);
            compact.push('\n');
        }
        for (index, heading) in REVIEW_BODY_REQUIRED_HEADINGS.iter().enumerate() {
            compact.push('\n');
            compact.push_str(heading);
            compact.push_str("\n\n");
            let next_heading = REVIEW_BODY_REQUIRED_HEADINGS.get(index + 1).copied();
            let section = review_body_section(text, heading, next_heading)?;
            append_review_excerpt(&mut compact, section, section_budget);
        }
        compact.push_str(REVIEW_BODY_TRUNCATED_SUFFIX);
        if compact.len() <= max_bytes {
            return Some(compact);
        }
    }
    None
}

pub(crate) fn first_required_heading_index(text: &str) -> Option<usize> {
    REVIEW_BODY_REQUIRED_HEADINGS
        .iter()
        .filter_map(|heading| text.find(heading))
        .min()
}

pub(crate) fn review_body_section<'a>(
    text: &'a str,
    heading: &str,
    next_heading: Option<&str>,
) -> Option<&'a str> {
    let start = text.find(heading)? + heading.len();
    let rest = &text[start..];
    let end = next_heading.and_then(|heading| rest.find(heading));
    Some(end.map_or(rest, |end| &rest[..end]))
}

pub(crate) fn append_review_excerpt(out: &mut String, text: &str, max_bytes: usize) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        out.push_str("- See review artifacts for full section.\n");
        return;
    }
    let line = trimmed
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("- See review artifacts for full section.");
    if max_bytes == 0 {
        out.push_str("- See review artifacts for full section.\n");
        return;
    }
    let mut excerpt = utf8_prefix(line, max_bytes);
    if excerpt.is_empty() {
        excerpt = "- See review artifacts for full section.".to_owned();
    }
    out.push_str(&excerpt);
    if line.len() > excerpt.len() {
        out.push_str(" ...");
    }
    out.push('\n');
}

pub(crate) fn utf8_prefix(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut boundary = max_bytes.min(text.len());
    while !text.is_char_boundary(boundary) {
        boundary = boundary.saturating_sub(1);
    }
    text[..boundary].to_owned()
}

pub(crate) fn cap_text_prefix(mut text: String, max_bytes: usize) -> String {
    let keep = max_bytes
        .saturating_sub(REVIEW_BODY_TRUNCATED_SUFFIX.len())
        .max(1);
    let mut boundary = keep.min(text.len());
    while !text.is_char_boundary(boundary) {
        boundary = boundary.saturating_sub(1);
    }
    text.truncate(boundary);
    text.push_str(REVIEW_BODY_TRUNCATED_SUFFIX);
    text
}

pub(crate) fn right_side_diff_lines(patch: &str) -> BTreeSet<(String, u32)> {
    right_side_diff_line_text(patch).into_keys().collect()
}

/// The RIGHT-side (post-image) source text of every commentable diff line,
/// keyed the same way as [`right_side_diff_lines`] - which is exactly this
/// map's key set, so the two views of a patch cannot drift apart.
///
/// A GitHub `suggestion` block replaces the anchored line verbatim, so the
/// anchor's own text is the only evidence available before posting that a
/// proposed edit actually applies where it is anchored.
pub(crate) fn right_side_diff_line_text(patch: &str) -> BTreeMap<(String, u32), String> {
    right_side_diff_line_text_matching(patch, |_, _| true)
}

/// Use the same path and hunk semantics for targeted replay without retaining
/// an index entry for every unrelated line of a large patch.
pub(crate) fn right_side_diff_line_text_matching(
    patch: &str,
    keep: impl Fn(&str, u32) -> bool,
) -> BTreeMap<(String, u32), String> {
    let mut lines = BTreeMap::new();
    let mut current_path = String::new();
    let mut new_line: Option<u32> = None;
    for line in patch.lines() {
        if line.starts_with("diff --git ") {
            current_path.clear();
            new_line = None;
            continue;
        }
        if new_line.is_none() && line.starts_with("+++ ") {
            current_path = review_patch_new_path(line).unwrap_or_default();
            continue;
        }
        if line.starts_with("@@") {
            new_line = parse_hunk_new_start(line);
            continue;
        }
        let Some(line_no) = new_line else {
            continue;
        };
        if current_path.is_empty() {
            continue;
        }
        // Once a hunk has started, only the first byte is a diff marker.
        // Deleting "--flag" or adding "++value" is ordinary patch data.
        // diff.suppressBlankEmpty omits the space on an empty context row.
        // str::lines already excludes the synthetic row after the last LF.
        let is_right_line = line.is_empty() || line.starts_with(['+', ' ']);
        if is_right_line {
            // The leading marker is one ASCII byte, so byte index 1 is always
            // a char boundary; the rest is the file's own line text.
            if keep(&current_path, line_no) {
                let text = line.get(1..).unwrap_or_default();
                lines.insert((current_path.clone(), line_no), text.to_owned());
            }
            new_line = line_no.checked_add(1);
        }
    }
    lines
}

// Git quotes unusual path bytes using C escapes and three-digit octal escapes.
// Reject malformed or non-UTF-8 paths rather than attaching lines to another file.
fn review_patch_new_path(line: &str) -> Option<String> {
    let path = line.strip_prefix("+++ ")?;
    let is_quoted = path.starts_with('"');
    let decoded = if let Some(quoted) = path.strip_prefix('"') {
        let bytes = quoted.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        loop {
            let byte = *bytes.get(i)?;
            i += 1;
            match byte {
                b'"' => {
                    if !bytes[i..].is_empty() && bytes[i] != b'\t' {
                        return None;
                    }
                    break;
                }
                b'\\' => {
                    let escaped = *bytes.get(i)?;
                    i += 1;
                    let value = match escaped {
                        b'a' => 7,
                        b'b' => 8,
                        b't' => b'\t',
                        b'n' => b'\n',
                        b'v' => 11,
                        b'f' => 12,
                        b'r' => b'\r',
                        b'\\' | b'"' => escaped,
                        b'0'..=b'7' => {
                            let second = *bytes.get(i)?;
                            let third = *bytes.get(i + 1)?;
                            if !(b'0'..=b'7').contains(&second) || !(b'0'..=b'7').contains(&third) {
                                return None;
                            }
                            i += 2;
                            let octal = u16::from(escaped - b'0') * 64
                                + u16::from(second - b'0') * 8
                                + u16::from(third - b'0');
                            u8::try_from(octal).ok()?
                        }
                        _ => return None,
                    };
                    out.push(value);
                }
                _ => out.push(byte),
            }
        }
        String::from_utf8(out).ok()?
    } else {
        path.split('\t').next()?.to_owned()
    };
    let repo_path = decoded.strip_prefix("b/")?;
    let normalized = normalize_repo_path(repo_path);
    if is_quoted && normalized != repo_path {
        return None;
    }
    Some(normalized)
}

pub(crate) fn parse_hunk_new_start(line: &str) -> Option<u32> {
    let plus = line.split_whitespace().find(|part| part.starts_with('+'))?;
    let start = plus
        .trim_start_matches('+')
        .split(',')
        .next()?
        .parse::<u32>()
        .ok()?;
    Some(start)
}

/// Normalize an already repository-relative path. Diff readers remove their
/// `+++ b/` transport prefix before calling this; a remaining `b/` names a real
/// directory and must survive candidate, proof and delivery validation.
pub(crate) fn normalize_repo_path(path: &str) -> String {
    path.trim().replace('\\', "/")
}

pub(crate) fn ensure_lane_prefix(lane: &str, body: &str) -> String {
    let prefix = format!("[{lane}]");
    if body.starts_with(&prefix) && strip_bracketed_lane_prefix(body).is_some() {
        body.to_owned()
    } else {
        format!("{prefix} {body}")
    }
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn post_github_review(args: &PostArgs) -> Result<PostResultReceipt> {
    args.github_token
        .as_ref()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("github token is required for posting"))?;
    let repo = args
        .repo
        .as_ref()
        .filter(|value| is_valid_repo_slug(value))
        .ok_or_else(|| anyhow::anyhow!("valid GitHub repository slug is required"))?;
    let pull_number = match args.pull_number {
        Some(number) => number,
        None => detect_pull_number_from_event()
            .ok_or_else(|| anyhow::anyhow!("pull request number is required for posting"))?,
    };
    let review: GitHubReview = serde_json::from_slice(
        &fs::read(&args.review_json)
            .with_context(|| format!("read {}", args.review_json.display()))?,
    )
    .with_context(|| format!("parse {}", args.review_json.display()))?;
    validate_github_review_payload_for_post(args, &review)?;
    let api_payload = github_review_post_payload(&review)?;
    let post_payload = args.out.join("github-review-post-payload.json");
    fs::write(&post_payload, serde_json::to_vec_pretty(&api_payload)?)?;
    let outcome = execute_pending_review_delivery(args, &review, &api_payload)
        .with_context(|| "run GitHub pending-review delivery transaction")?;
    let review_metadata = read_github_review_metadata(args);
    Ok(PostResultReceipt {
        schema_version: 1,
        status: "ok".to_owned(),
        repo: repo.clone(),
        repo_valid: true,
        pull_number,
        comments: review.comments.len(),
        review_json: args.review_json.display().to_string(),
        review_json_exists: args.review_json.exists(),
        review_json_valid: review_metadata
            .as_ref()
            .is_some_and(|metadata| metadata.valid),
        review_event: review_metadata.as_ref().map(|review| review.event.clone()),
        review_body_bytes: review_metadata.as_ref().map(|review| review.body_bytes),
        review_comment_count: review_metadata.as_ref().map(|review| review.comments),
        diff_patch: review_metadata
            .as_ref()
            .map(|review| review.diff_patch.display().to_string())
            .unwrap_or_else(|| post_diff_patch_path(args).display().to_string()),
        diff_patch_exists: review_metadata
            .as_ref()
            .is_some_and(|review| review.diff_patch_exists),
        diff_patch_valid: review_metadata
            .as_ref()
            .is_some_and(|review| review.diff_patch_valid),
        diff_line_count: review_metadata
            .as_ref()
            .and_then(|review| review.diff_line_count),
        off_diff_comment_count: review_metadata
            .as_ref()
            .and_then(|review| review.off_diff_comment_count),
        http_status: outcome.http_status,
        token_present: true,
        payload_written: post_payload.exists(),
        post_stdout_written: args.out.join("post-stdout.json").exists(),
        post_stderr_written: args.out.join("post-stderr.txt").exists(),
        response: outcome.response,
    })
}

pub(crate) fn github_review_post_payload(review: &GitHubReview) -> Result<GitHubReviewPostPayload> {
    let comments = review
        .comments
        .iter()
        .map(|comment| {
            Ok(GitHubReviewPostComment {
                path: comment.path.clone(),
                line: comment.line,
                side: comment.side.clone(),
                body: github_review_post_comment_body(comment)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(GitHubReviewPostPayload {
        event: review.event.clone(),
        body: review.body.clone(),
        comments,
    })
}

pub(crate) fn github_review_post_comment_body(comment: &GitHubReviewComment) -> Result<String> {
    let body = posted_inline_comment_text(&comment.body);
    let Some(suggestion) = comment.suggestion.as_deref() else {
        return Ok(body);
    };
    validate_github_suggestion_text(suggestion)?;
    // Only trailing whitespace is trimmed: the suggestion's own indentation is
    // what GitHub commits in place of the anchored line.
    Ok(format!(
        "{}\n\n```suggestion\n{}\n```",
        body.trim_end(),
        suggestion.trim_end()
    ))
}

/// Strip internal lane identity from an inline comment on its way to GitHub.
///
/// `review/github-review.json` keeps the `[lane]` prefix: lane identity is
/// artifact provenance (docs/REVIEW_BODY_CONTRACT.md), and every packet-contract
/// check still reads it there. What lands on the PR author's source line must
/// read as one senior reviewer speaking, not as a lane roster, so the transform
/// happens here — the single funnel every delivery path and the reconciliation
/// comparison already share, alongside the suggestion-fence transform.
///
/// A body that is nothing but lane metadata would strip to empty; the inline
/// guard already refuses those, and the fallback keeps such a comment from
/// being posted blank.
pub(crate) fn posted_inline_comment_text(body: &str) -> String {
    let public = reviewer_facing_pr_text(body);
    if public.is_empty() {
        body.trim().to_owned()
    } else {
        public
    }
}

#[cfg(test)]
mod github_review_serialization_tests {
    use super::*;
    use anyhow::{Result, ensure};

    #[test]
    fn bracketed_prefix_boundaries() {
        assert_eq!(strip_bracketed_lane_prefix("plain"), None);
        assert_eq!(strip_bracketed_lane_prefix("[unclosed"), None);
        assert_eq!(strip_bracketed_lane_prefix("[lane [nested]"), None);
        assert_eq!(strip_bracketed_lane_prefix(r"[lane \] tail"), None);
        assert_eq!(
            strip_bracketed_lane_prefix("[lane] finding"),
            Some("finding")
        );
        assert_eq!(
            strip_bracketed_lane_prefix("[lane [nested]] finding"),
            Some("finding")
        );
        assert_eq!(
            strip_bracketed_lane_prefix(r"[lane \] nested] finding"),
            Some("finding")
        );
        assert_eq!(strip_bracketed_lane_prefix("[label [inner]](url)"), None);
        assert_eq!(strip_bracketed_lane_prefix("[label [inner]][ref]"), None);
        assert_eq!(
            strip_bracketed_lane_prefix(&format!("[{}] text", "x".repeat(80))),
            None
        );
    }

    #[test]
    fn lane_named_link_keeps_provenance_and_public_body() {
        let link = "[tests](https://example.com) explains the failure";
        let artifact = ensure_lane_prefix("tests", link);
        assert_eq!(artifact, format!("[tests] {link}"));
        assert_eq!(posted_inline_comment_text(&artifact), link);
        assert_eq!(
            ensure_lane_prefix("tests", "[tests] finding"),
            "[tests] finding"
        );
    }

    #[test]
    fn summary_preserves_leading_markdown_links_and_strips_lane_metadata() {
        let mut text = String::new();
        render_pr_model_signal(
            &mut text,
            "[contract](https://example.com) contradicts this change",
        );
        render_pr_model_signal(&mut text, "[contract][spec] contradicts this change");
        render_pr_model_signal(
            &mut text,
            "[contract [v2]](https://example.com) contradicts this change",
        );
        render_pr_model_signal(&mut text, "[contract [v2]][spec] contradicts this change");
        render_pr_model_signal(&mut text, r"[contract \] v2][spec] contradicts this change");
        render_pr_model_signal(&mut text, "[tests] The assertion misses the changed branch");
        assert_eq!(
            text,
            "- [contract](https://example.com) contradicts this change.\n- [contract][spec] contradicts this change.\n- [contract [v2]](https://example.com) contradicts this change.\n- [contract [v2]][spec] contradicts this change.\n- [contract \\] v2][spec] contradicts this change.\n- The assertion misses the changed branch.\n"
        );
    }

    #[test]
    fn github_review_round_trip_preserves_unicode_path_and_stable_post_json() -> Result<()> {
        let review = GitHubReview {
            event: "COMMENT".to_owned(),
            body: "## Verification questions\n\n- Confirm the behavior on this changed line."
                .to_owned(),
            comments: vec![GitHubReviewComment {
                path: "src/naïve/模块.rs".to_owned(),
                line: 7,
                side: "RIGHT".to_owned(),
                body: "[tests] The changed branch is not exercised at this boundary.".to_owned(),
                suggestion: None,
            }],
        };

        let artifact = serde_json::to_vec(&review)?;
        let decoded: GitHubReview = serde_json::from_slice(&artifact)?;
        ensure!(
            serde_json::to_value(&decoded)? == serde_json::to_value(&review)?,
            "review artifact round trip changed its fields"
        );

        let first = serde_json::to_vec(&github_review_post_payload(&decoded)?)?;
        let second = serde_json::to_vec(&github_review_post_payload(&decoded)?)?;
        ensure!(
            first == second,
            "repeated post payload generation changed bytes"
        );
        let post: serde_json::Value = serde_json::from_slice(&first)?;
        ensure!(post["comments"][0]["path"] == "src/naïve/模块.rs");
        ensure!(post["comments"][0].get("suggestion").is_none());
        Ok(())
    }

    #[test]
    fn empty_review_round_trip_keeps_an_explicit_empty_comments_array() -> Result<()> {
        let review = GitHubReview {
            event: "COMMENT".to_owned(),
            body: "## Verification questions\n\n- Confirm the reported behavior.".to_owned(),
            comments: Vec::new(),
        };

        let artifact = serde_json::to_vec(&review)?;
        let decoded: GitHubReview = serde_json::from_slice(&artifact)?;
        let payload = github_review_post_payload(&decoded)?;
        let json = serde_json::to_value(payload)?;
        ensure!(json["comments"].is_array());
        ensure!(json["comments"].as_array().is_some_and(Vec::is_empty));
        Ok(())
    }
}

#[cfg(test)]
mod output_degradation_tests {
    use super::*;

    #[test]
    fn degradation_preserves_distinct_operator_claims_in_post_json() -> anyhow::Result<()> {
        for (left, right) in [
            (
                "At src/模块.rs:7, reject count < limit.",
                "At src/模块.rs:7, reject count > limit.",
            ),
            (
                "Return -1 for the missing index.",
                "Return 1 for the missing index.",
            ),
            (
                "Preserve `Key` in the lookup.",
                "Preserve `key` in the lookup.",
            ),
            (
                "Preserve `a  b` in the literal.",
                "Preserve `a b` in the literal.",
            ),
        ] {
            let input = format!("## Confirmed findings\n\n- {left}\n- {right}\n- {left}\n");
            let (full, _) = degrade_review_body(input.clone(), 6000, 12, "head-operators");
            assert_eq!(full, input);
            let (body, receipt) = degrade_review_body(input, 6000, 2, "head-operators");
            let review = GitHubReview {
                event: "COMMENT".to_owned(),
                body,
                comments: Vec::new(),
            };
            let bytes = serde_json::to_vec(&review)?;
            let restored: GitHubReview = serde_json::from_slice(&bytes)?;
            let post = serde_json::to_value(github_review_post_payload(&restored)?)?;
            eprintln!("post={post}; receipt={}", serde_json::to_string(&receipt)?);
            let posted_body = post["body"].as_str().context("post body missing")?;
            assert!(
                posted_body.contains(left),
                "lost first claim {left}: {post}"
            );
            assert!(
                posted_body.contains(right),
                "lost second claim {right}: {post}"
            );
            assert_eq!(receipt.final_item_count, 2);
            assert_eq!(receipt.dropped_topics.len(), 1);
            assert!(
                receipt.dropped_topics[0]
                    .reason
                    .starts_with("duplicate_evidence_")
            );
            assert_eq!(post["comments"], serde_json::json!([]));
        }
        Ok(())
    }

    #[test]
    fn full_output_receipt_preserves_exact_input() {
        let input = "## Confirmed findings\n\n- Executed proof confirms the changed path.\n";
        let (body, receipt) = degrade_review_body(input.to_owned(), 500, 12, "head-full");

        assert_eq!(body, input);
        assert_eq!(receipt.schema, OUTPUT_DEGRADATION_SCHEMA);
        assert_eq!(receipt.exact_head_sha, "head-full");
        assert_eq!(receipt.selected_mode, "full");
        assert_eq!(receipt.original_item_count, 1);
        assert_eq!(receipt.final_item_count, 1);
        assert_eq!(receipt.original_bytes, receipt.final_bytes);
        assert_eq!(receipt.original_bytes, input.len());
        assert_eq!(receipt.final_bytes, body.len());
        assert_eq!(receipt.max_bytes, 500);
        assert_eq!(receipt.max_bullets, 12);
        assert_eq!(receipt.retained_topic_ids.len(), 1);
        assert!(receipt.dropped_topics.is_empty());
    }

    #[test]
    fn degradation_folds_duplicates_and_keeps_stronger_evidence() -> Result<()> {
        let input = concat!(
            "## Summary-only findings\n\n",
            "- Parser concern remains.\n",
            "\n## Confirmed findings\n\n",
            "- Parser concern remains.\n",
            "- Parser concern remains.\n",
            "\n## Summary-only findings\n\n",
            "- Parser concern remains.\n",
            "- Separate concern remains.\n",
        );
        let (body, receipt) = degrade_review_body(input.to_owned(), 500, 2, "head-fold");

        assert!(body.contains("Parser concern remains"));
        assert!(body.contains("Separate concern remains"));
        assert_eq!(receipt.final_item_count, 2);
        assert_eq!(receipt.retained_topic_ids.len(), 2);
        assert_eq!(receipt.max_bytes, 500);
        assert_eq!(receipt.max_bullets, 2);
        assert_eq!(receipt.dropped_topics.len(), 3);
        let topics = output_topics(&body);
        let ids = &receipt.retained_topic_ids;
        let original = receipt.original_item_count;
        assert_eq!(topics.len(), ids.len());
        assert_eq!(topics.len(), 2);
        let distinct = verify_reduced_topics(&body, ids, original)?;
        assert_eq!(distinct.len(), ids.len());
        assert_eq!(
            distinct,
            std::collections::BTreeSet::from([
                "Parser concern remains.".to_owned(),
                "Separate concern remains.".to_owned()
            ])
        );
        for (topic, ordinal) in topics.iter().zip([1, 0]) {
            let id = ids
                .iter()
                .find(|s| topic_ordinal(s, original) == Some(ordinal))
                .context("expected both the stronger duplicate and the separate concern")?;
            assert_eq!(output_topic_id(&topic.text, ordinal), *id);
        }
        let altered = body.replace("Parser", "Reader");
        for (text, kept, why) in [
            (
                body.as_str(),
                &ids[..1],
                "incorrect number of retained topics",
            ),
            ("", ids, "incorrect number of retained topics"),
            (
                altered.as_str(),
                ids,
                "retained topic differs from compiler output",
            ),
        ] {
            assert_eq!(
                verify_reduced_topics(text, kept, original).map_err(|e| e.to_string()),
                Err(why.to_owned())
            );
        }
        assert!(
            receipt
                .dropped_topics
                .iter()
                .any(|topic| { topic.reason == "duplicate_evidence_folded_into_stronger_topic" })
        );
        assert!(
            receipt
                .dropped_topics
                .iter()
                .any(|topic| { topic.reason == "duplicate_evidence_folded_into_existing_topic" })
        );
        let mut all_ids = receipt.retained_topic_ids.clone();
        all_ids.extend(
            receipt
                .dropped_topics
                .iter()
                .map(|topic| topic.topic_id.clone()),
        );
        all_ids.sort();
        assert_eq!(all_ids.len(), receipt.original_item_count);
        all_ids.dedup();
        assert_eq!(all_ids.len(), receipt.original_item_count);
        Ok(())
    }

    #[test]
    fn degradation_drops_lowest_ranked_topics_deterministically() {
        let input = concat!(
            "## Confirmed findings\n\n",
            "- High severity executed receipt confirms the parser failure.\n",
            "\n## Verification questions\n\n",
            "- Confirm the unrelated fallback behavior.\n",
            "\n## Parked follow-ups\n\n",
            "- Revisit documentation wording later.\n",
        );
        let (body, receipt) = degrade_review_body(input.to_owned(), 500, 2, "head-rank");

        assert!(body.contains("High severity executed receipt"));
        assert!(!body.contains("Revisit documentation"));
        assert_eq!(receipt.selected_mode, "concise_summary");
        assert_eq!(receipt.final_item_count, 2);
        assert_eq!(receipt.max_bytes, 500);
        assert_eq!(receipt.max_bullets, 2);
        assert!(receipt.dropped_topics.iter().any(|topic| {
            topic.topic_id.starts_with("topic-")
                && topic.reason == "lower_evidence_value_or_bullet_budget"
        }));
    }

    #[test]
    fn degradation_handles_reporter_sections_and_unknown_sections() {
        let input = concat!(
            "## Reporter summary\n\n",
            "A material parser interaction changes the review decision.\n",
            "```rust\n",
            "## Internal implementation detail\n",
            "- Never publish this command.\n",
            "```\n",
            "\n## Custom evidence\n\n",
            "- Executed receipt confirms the custom evidence.\n",
        );
        let (body, receipt) = degrade_review_body(input.to_owned(), 500, 12, "head-sections");

        assert!(body.contains("## Reporter summary"));
        assert!(body.contains("material parser interaction"));
        assert!(body.contains("## Custom evidence"));
        let topics = output_topics(input);
        assert_eq!(topics.len(), 2);
        let rendered = render_output_topics(&topics);
        assert!(!rendered.contains("Internal implementation detail"));
        assert!(!rendered.contains("Never publish this command"));
        assert_eq!(receipt.selected_mode, "full");
        assert_eq!(receipt.final_item_count, 2);
        assert_eq!(receipt.max_bytes, 500);
        assert_eq!(receipt.max_bullets, 12);
    }

    #[test]
    fn degradation_uses_artifact_only_when_no_public_topic_exists() {
        let (body, receipt) = degrade_review_body(
            "ceremonial prose without an admitted topic".to_owned(),
            8,
            0,
            "head-artifact",
        );

        assert!(body.is_empty());
        assert_eq!(receipt.selected_mode, "artifact_only");
        assert_eq!(receipt.original_item_count, 0);
        assert_eq!(receipt.final_item_count, 0);
        assert_eq!(receipt.final_bytes, 0);
        assert_eq!(receipt.max_bytes, 8);
        assert_eq!(receipt.max_bullets, 0);
        assert!(receipt.retained_topic_ids.is_empty());
    }

    #[test]
    fn degradation_is_byte_bounded_and_utf8_safe() {
        let input = "## Confirmed findings\n\n- Executed proof confirms 🙂.\n";
        let (body, receipt) = degrade_review_body(input.to_owned(), 32, 12, "head-utf8");

        assert!(body.len() <= 32);
        assert!(body.is_empty() || body.contains("🙂"));
        assert!(!body.contains('�'));
        assert_eq!(receipt.final_bytes, body.len());
        assert!(receipt.final_bytes <= receipt.max_bytes);
        assert_eq!(receipt.max_bytes, 32);
        assert_eq!(receipt.max_bullets, 12);
    }

    #[test]
    fn body_budget_drops_topics_and_preserves_inline_fallback_receipt() {
        let input = "## Confirmed findings\n\n- Executed proof confirms the changed path.\n";
        let (body, receipt) = degrade_review_body(input.to_owned(), 10, 12, "head-body");

        assert!(body.is_empty());
        assert_eq!(receipt.selected_mode, "inline_only");
        assert_eq!(receipt.original_item_count, 1);
        assert_eq!(receipt.final_item_count, 0);
        assert_eq!(receipt.final_bytes, 0);
        assert_eq!(receipt.dropped_topics.len(), 1);
        assert_eq!(
            receipt.dropped_topics[0].reason,
            "lower_evidence_value_or_body_budget"
        );
    }

    #[test]
    fn bullet_budget_drops_all_topics_as_inline_only() {
        let input = "## Confirmed findings\n\n- Executed proof confirms the changed path.\n";
        let (body, receipt) = degrade_review_body(input.to_owned(), 500, 0, "head-bullets");

        assert!(body.is_empty());
        assert_eq!(receipt.selected_mode, "inline_only");
        assert_eq!(receipt.original_item_count, 1);
        assert_eq!(receipt.final_item_count, 0);
        assert_eq!(receipt.dropped_topics.len(), 1);
        assert_eq!(
            receipt.dropped_topics[0].reason,
            "lower_evidence_value_or_bullet_budget"
        );
    }

    #[test]
    fn topic_ranking_and_order_cover_evidence_and_materiality_precedence() {
        assert_eq!(output_topic_rank("## Confirmed findings", "finding"), 5);
        assert_eq!(output_topic_rank("## Test proof", "executed receipt"), 7);
        assert_eq!(output_topic_rank("## Evidence gaps", "medium gap"), 5);
        assert_eq!(output_topic_rank("## Summary-only findings", "finding"), 3);
        assert_eq!(output_topic_rank("## Parked follow-ups", "finding"), 2);
        assert_eq!(output_topic_rank("## Custom", "high confirmed finding"), 5);
        assert_eq!(output_topic_rank("## Custom", "unexecuted check"), 1);
        assert_eq!(output_topic_rank("## Custom", "unconfirmed highlight"), 1);

        let low = OutputTopic {
            id: "topic-b".to_owned(),
            content_key: "low".to_owned(),
            section: "## Custom".to_owned(),
            text: "low".to_owned(),
            rank: 1,
        };
        let high = OutputTopic {
            id: "topic-a".to_owned(),
            content_key: "high".to_owned(),
            section: "## Custom".to_owned(),
            text: "high".to_owned(),
            rank: 2,
        };
        assert_eq!(output_topic_order(&high, &low), std::cmp::Ordering::Less);
        assert_eq!(output_topic_order(&low, &high), std::cmp::Ordering::Greater);
    }

    #[test]
    fn topic_parser_normalizes_empty_lines_and_punctuation() {
        let topics = output_topics(
            "## Confirmed findings\n\n- Parser, concern!\n\n## Reporter summary\n\nA useful synthesis.\n",
        );

        assert_eq!(topics.len(), 2);
        assert_eq!(normalize_output_topic("Parser, concern!"), "parser concern");
        assert!(
            topics
                .iter()
                .any(|topic| topic.section == "## Reporter summary")
        );
        assert!(topics.iter().all(|topic| topic.id.starts_with("topic-")));
        assert_eq!(topics[0].section, "## Confirmed findings");
        assert_eq!(topics[0].text, "Parser, concern!");
        assert_eq!(topics[0].rank, 5);
    }

    #[test]
    fn recompressed_mode_is_selected_when_only_section_order_changes() {
        let input = "## Custom evidence\n\n\n- Executed receipt confirms the result.\n";
        let (body, receipt) = degrade_review_body(input.to_owned(), 60, 12, "head-recompress");

        assert_eq!(
            body,
            "## Custom evidence\n\n- Executed receipt confirms the result.\n"
        );
        assert_eq!(receipt.selected_mode, "recompressed");
        assert_eq!(receipt.original_item_count, receipt.final_item_count);
        assert_eq!(receipt.max_bytes, 60);
        assert_eq!(receipt.max_bullets, 12);
    }

    #[test]
    fn output_renderer_handles_empty_and_custom_sections_deterministically() {
        assert_eq!(render_output_topics(&[]), "");
        let topics = vec![OutputTopic {
            id: "topic-custom".to_owned(),
            content_key: "a retained custom topic".to_owned(),
            section: "## Custom evidence".to_owned(),
            text: "A retained custom topic.".to_owned(),
            rank: 1,
        }];
        assert_eq!(
            render_output_topics(&topics),
            "## Custom evidence\n\n- A retained custom topic.\n"
        );
    }
}
