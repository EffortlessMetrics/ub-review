//! Check what the compiler could actually have prepared. The initial delivery
//! is immutable, independent of any later post attempt or retained response.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Delivery, ReviewSurface, initial_delivery};

const OUTPUT: &str = "review/output_degradation.json";

/// An inline review may have no body. Conversely, skips can retain a private
/// rendering. Only the prepared intent must match the compiler's final output.
pub(super) fn check_body(
    sources: &mut super::Sources<'_>,
    metrics: &Value,
    intent: &Value,
) -> Result<crate::ReviewOutputDegradationReceipt> {
    let body = intent["body"].as_str().context("missing prepared body")?;
    let output = sources.json(OUTPUT)?;
    let receipt = verify_body(&output, metrics, body)?;
    if metrics.get("github_review_body_sha256").is_none() {
        // Older v1 packets did not inventory the degradation receipt. Require
        // and charge it above, while preserving their original manifest bytes.
        sources.run.remove(OUTPUT);
    }
    Ok(receipt)
}

fn verify_body(
    output: &Value,
    metrics: &Value,
    body: &str,
) -> Result<crate::ReviewOutputDegradationReceipt> {
    let receipt: crate::ReviewOutputDegradationReceipt = serde_json::from_value(output.clone())?;
    let head = metrics["head"].as_str().context("missing review head")?;
    ensure!(
        receipt.schema == crate::OUTPUT_DEGRADATION_SCHEMA
            && receipt.exact_head_sha == head
            && receipt.max_bytes == crate::MAX_PR_REVIEW_BODY_BYTES
            && receipt.max_bullets == crate::MAX_PR_REVIEW_BODY_BULLETS
            && receipt.final_bytes == body.len()
            && metrics
                .get("github_review_body_sha256")
                .is_none_or(|digest| *digest == crate::sha256_hex(body.as_bytes())),
        "review body differs from compiler output"
    );

    let retained = &receipt.retained_topic_ids;
    let dropped = &receipt.dropped_topics;
    let mut ids = std::collections::BTreeSet::new();
    ensure!(
        receipt.final_bytes <= receipt.max_bytes
            && receipt.final_bytes <= receipt.original_bytes
            && receipt.final_item_count <= receipt.max_bullets
            && receipt.final_item_count == retained.len()
            && receipt.original_item_count == retained.len() + dropped.len()
            && retained
                .iter()
                .all(|id| !id.trim().is_empty() && ids.insert(id))
            && dropped.iter().all(|row| !row.topic_id.trim().is_empty()
                && !row.reason.trim().is_empty()
                && ids.insert(&row.topic_id)),
        "invalid compiler output accounting"
    );

    if receipt.selected_mode == "full" {
        // Full output is idempotent, including repeated occurrences.
        let (_, expected) = crate::degrade_review_body(
            body.to_owned(),
            receipt.max_bytes,
            receipt.max_bullets,
            head,
        );
        ensure!(receipt == expected, "invalid compiler output mode");
    } else {
        let expected = reduced_mode(&receipt, body).context("invalid compiler output mode")?;
        ensure!(
            receipt.selected_mode == expected,
            "invalid compiler output mode"
        );
    }
    Ok(receipt)
}

/// Replay just the visible reduction contract. Omitted text stays private.
/// A small original can be withheld by policy, but cannot be recompressed
/// or lose individual topics to the byte or bullet budgets.
fn reduced_mode(
    receipt: &crate::ReviewOutputDegradationReceipt,
    body: &str,
) -> Result<&'static str> {
    let dropped = &receipt.dropped_topics;
    let retained = &receipt.retained_topic_ids;
    let original = receipt.original_item_count;
    ensure!(
        original <= receipt.original_bytes
            && dropped.iter().map(|row| &row.topic_id).is_sorted()
            && retained.is_sorted(),
        "invalid topic count or order"
    );
    let mut reasons = std::collections::BTreeMap::new();
    for row in dropped {
        crate::topic_ordinal(&row.topic_id, original).context("invalid dropped topic ID")?;
        *reasons.entry(row.reason.as_str()).or_insert(0usize) += 1;
    }
    let mut count = |why: &str| reasons.remove(why).unwrap_or_default();
    let suppressed = count("public_body_policy_suppressed");
    let folded = count("duplicate_evidence_folded_into_stronger_topic")
        + count("duplicate_evidence_folded_into_existing_topic");
    let bullets = count("lower_evidence_value_or_bullet_budget");
    let bytes = count("lower_evidence_value_or_body_budget");
    ensure!(
        reasons.is_empty() && dropped.len() == suppressed + folded + bullets + bytes,
        "unknown topic omission"
    );
    let empty = body.is_empty() && retained.is_empty();
    let expected = if receipt.original_bytes <= receipt.max_bytes && original <= receipt.max_bullets
    {
        ensure!(
            empty && receipt.original_bytes > 0 && suppressed == original,
            "reduction without a budget or policy decision"
        );
        "artifact_only"
    } else {
        let unique = original
            .checked_sub(folded)
            .context("too many folded topics")?;
        ensure!(
            (original == 0 || unique > 0) && bullets == unique.saturating_sub(receipt.max_bullets),
            "inconsistent folded or over-budget topics"
        );
        if suppressed > 0 || original == 0 {
            ensure!(empty, "nonempty suppressed body");
            "artifact_only"
        } else if empty {
            "inline_only"
        } else {
            let topics = crate::verify_reduced_topics(body, retained, original)?;
            ensure!(topics.len() == retained.len(), "unfolded duplicate topic");
            if dropped.is_empty() {
                "recompressed"
            } else {
                "concise_summary"
            }
        }
    };
    Ok(expected)
}

fn prepared(surface: &ReviewSurface<'_>, intent: &Value) -> Result<(String, usize)> {
    let terminal = &surface.terminal;
    let payload: crate::GitHubReview = serde_json::from_value(intent.clone())?;
    let count = payload.comments.len();
    ensure!(
        terminal["model_mode"] == "auto"
            && terminal["status"] == "needs-reviewer-attention"
            && terminal["inline_comments"] == count
            && (payload.body.is_empty() || crate::pr_body_has_reviewer_value(&payload.body))
            && json!(payload) == *intent,
        "invalid prepared review"
    );
    let policy = &surface.body_policy;
    let waive = crate::summary_only_body_waives_post_validation(policy);
    crate::validate_github_review_payload_with_policy_waiver(&payload, policy, waive)?;
    if count > 0 {
        let mut wanted = super::BTreeMap::<String, std::collections::BTreeSet<u32>>::new();
        for row in &surface.selected {
            wanted
                .entry(crate::normalize_repo_path(&row.path))
                .or_default()
                .insert(row.line);
        }
        let anchors = crate::right_side_diff_line_text_matching(surface.patch, |path, line| {
            wanted
                .get(path)
                .is_some_and(|numbers| numbers.contains(&line))
        });
        let expected = crate::github_review_comments(&surface.selected, &anchors);
        ensure!(
            json!(expected) == intent["comments"]
                && expected
                    .iter()
                    .all(|row| anchors
                        .contains_key(&(crate::normalize_repo_path(&row.path), row.line))),
            "prepared comments differ from reviewed lines"
        );
    }
    Ok((payload.body, count))
}

/// The compiler decides these three fields together. A local skip leaves
/// that choice unchanged, even when copied into a current post receipt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Initial {
    pub(super) kind: &'static str,
    publication: &'static str,
    reason: &'static str,
}

impl Initial {
    const QUIET: Self = Self {
        kind: "not_needed",
        publication: "not_needed",
        reason: "public_value_not_needed",
    };
    const WITHHELD: Self = Self {
        kind: "failed",
        publication: "failed",
        reason: "public_value_withheld",
    };
    const UNKNOWN: Self = Self {
        kind: "unknown",
        publication: "not_proven",
        reason: "post_confirmation_unavailable",
    };
    const PREPARED: Self = Self {
        kind: "prepared",
        ..Self::UNKNOWN
    };

    pub(super) fn unattempted_delivery(
        self,
        gate: &Value,
        posting: crate::PostingMode,
    ) -> Result<Delivery> {
        ensure!(
            gate["delivery_attempt"] == "not_attempted",
            "invalid unattempted delivery_attempt"
        );
        let Some(code @ ("pass" | "finding" | "not_proven")) = gate["code_gate_result"].as_str()
        else {
            anyhow::bail!("invalid unattempted code_gate_result");
        };
        let aggregate = if self == Self::QUIET {
            code
        } else {
            "not_proven"
        };
        for (key, expected) in [
            ("gate_result", aggregate),
            ("publication_result", self.publication),
            ("delivery_result", self.kind),
            ("delivery_reason", self.reason),
        ] {
            ensure!(gate[key] == expected, "invalid unattempted {key}");
        }
        initial_delivery(Some(self.kind), posting)
    }
}

fn skipped(terminal: &Value, metrics: &Value, intent: &Value) -> Result<Initial> {
    let receipt: crate::GitHubReviewSkipReceipt = serde_json::from_value(intent.clone())?;
    ensure!(
        json!(receipt) == *intent
            && !receipt.reason.trim().is_empty()
            && terminal["inline_comments"] == receipt.inline_comments
            && terminal["summary_only_findings"] == receipt.summary_only_findings
            && metrics["missing_or_failed_sensor_evidence"]
                == receipt.missing_or_failed_sensor_evidence
            && metrics["missing_or_failed_model_evidence"]
                == receipt.missing_or_failed_model_evidence,
        "inconsistent skip receipt"
    );
    let substantive = terminal["substantive_summary_only_findings"]
        .as_u64()
        .context("missing summary count")?;
    if terminal["status"] == "failed-to-review" {
        Ok(Initial::UNKNOWN)
    } else if receipt.inline_comments > 0 || substantive > 0 {
        Ok(Initial::WITHHELD)
    } else {
        Ok(Initial::QUIET)
    }
}

pub(super) fn initial_kind(
    surface: &ReviewSurface<'_>,
    metrics: &Value,
    intent: &Value,
    has_payload: bool,
) -> Result<Initial> {
    let terminal = &surface.terminal;
    let present = &terminal["reviewer_value_present"];
    let value = present.as_bool().context("missing reviewer value")?;
    // A failed investigation can still have a useful proof. A proof by
    // itself does not establish that a public payload was prepared.
    let status = terminal["status"].as_str();
    let valid = if value {
        matches!(
            status,
            Some("needs-reviewer-attention" | "failed-to-review")
        )
    } else {
        matches!(
            status,
            Some("artifact-only" | "sufficient" | "failed-to-review")
        ) && terminal["inline_comments"] == 0
    };
    ensure!(valid, "contradictory reviewer value");
    let (kind, body, count) = if has_payload {
        let (body, count) = prepared(surface, intent)?;
        (Initial::PREPARED, body, count)
    } else {
        (skipped(terminal, metrics, intent)?, String::new(), 0)
    };
    ensure!(
        metrics["prepared_inline_comments"] == count
            && metrics["github_review_comments"] == count
            && metrics["prepared_review_body"] == !body.trim().is_empty()
            && metrics["github_review_body_bytes"] == body.len(),
        "prepared surface disagrees with metrics"
    );
    Ok(kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn surface() -> ReviewSurface<'static> {
        ReviewSurface {
            compiler: Value::Null,
            terminal: json!({"status":"needs-reviewer-attention","model_mode":"auto","reviewer_value_present":true,
                "inline_comments":0,"summary_only_findings":0,"substantive_summary_only_findings":0}),
            selected: Vec::new(),
            body_policy: Default::default(),
            patch: "+++ b/b/x.rs\n@@ -2 +2 @@\n-    41\n+    42\n",
        }
    }

    fn metrics() -> Value {
        json!({"missing_or_failed_sensor_evidence":0,"missing_or_failed_model_evidence":0,
            "prepared_inline_comments":0,"github_review_comments":0,"prepared_review_body":false,
            "github_review_body_bytes":0})
    }

    #[test]
    fn unattempted_projection_matches_intent_including_local_skips() {
        let posting = crate::PostingMode::Review;
        for (initial, kind, publication, reason, aggregate, expected) in [
            (
                Initial::QUIET,
                "not_needed",
                "not_needed",
                "public_value_not_needed",
                "finding",
                Delivery::NotNeeded {},
            ),
            (
                Initial::WITHHELD,
                "failed",
                "failed",
                "public_value_withheld",
                "not_proven",
                Delivery::Failed {},
            ),
            (
                Initial::UNKNOWN,
                "unknown",
                "not_proven",
                "post_confirmation_unavailable",
                "not_proven",
                Delivery::Failed {},
            ),
            (
                Initial::PREPARED,
                "prepared",
                "not_proven",
                "post_confirmation_unavailable",
                "not_proven",
                Delivery::Prepared {},
            ),
        ] {
            let gate = json!({"code_gate_result":"finding","gate_result":aggregate,
                "publication_result":publication,"delivery_result":kind,
                "delivery_reason":reason,"delivery_attempt":"not_attempted"});
            assert_eq!(
                (initial.kind, initial.publication, initial.reason),
                (kind, publication, reason)
            );
            assert_eq!(
                initial
                    .unattempted_delivery(&gate, posting)
                    .map_err(|e| e.to_string()),
                Ok(expected)
            );
            for (key, changed) in [
                ("code_gate_result", "unknown"),
                ("gate_result", "pass"),
                ("delivery_result", "confirmed"),
                ("publication_result", "posted"),
                ("delivery_reason", "current_revision_confirmed"),
                ("delivery_attempt", "submitted"),
            ] {
                let mut invalid = gate.clone();
                invalid[key] = json!(changed);
                assert_eq!(
                    initial
                        .unattempted_delivery(&invalid, posting)
                        .map_err(|e| e.to_string()),
                    Err(format!("invalid unattempted {key}")),
                    "{kind} {key}"
                );
            }
        }
    }

    #[test]
    fn full_body_replays_exact_topics_and_commits_utf8_bytes() -> Result<()> {
        let head = "head-a";
        let body = "## Findings\n\n- Fix the café price.\n- Fix the café price.\n";
        let (_, receipt) = crate::degrade_review_body(
            body.to_owned(),
            crate::MAX_PR_REVIEW_BODY_BYTES,
            crate::MAX_PR_REVIEW_BODY_BULLETS,
            head,
        );
        let output = json!(receipt);
        let mut metrics =
            json!({"head":head,"github_review_body_sha256":crate::sha256_hex(body.as_bytes())});
        assert_eq!(verify_body(&output, &metrics, body)?, receipt);
        assert_eq!(receipt.final_bytes, body.len());
        assert_eq!(receipt.final_item_count, 2);
        assert_ne!(receipt.retained_topic_ids[0], receipt.retained_topic_ids[1]);
        let other = body.replace("price", "count");
        assert_eq!(other.len(), body.len());
        assert_eq!(
            verify_body(&output, &metrics, &other).map_err(|e| e.to_string()),
            Err(String::from("review body differs from compiler output"))
        );
        metrics["github_review_body_sha256"] = json!(crate::sha256_hex(other.as_bytes()));
        assert_eq!(
            verify_body(&output, &metrics, &other).map_err(|e| e.to_string()),
            Err(String::from("invalid compiler output mode"))
        );
        let previous = json!({"head":head});
        assert_eq!(verify_body(&output, &previous, body)?, receipt);
        for (field, change, message) in [
            (
                "exact_head_sha",
                json!("head-b"),
                "review body differs from compiler output",
            ),
            (
                "schema",
                json!("unknown"),
                "review body differs from compiler output",
            ),
            (
                "max_bytes",
                json!(6001),
                "review body differs from compiler output",
            ),
            (
                "max_bullets",
                json!(13),
                "review body differs from compiler output",
            ),
            (
                "final_bytes",
                json!(body.chars().count()),
                "review body differs from compiler output",
            ),
            (
                "original_bytes",
                json!(1),
                "invalid compiler output accounting",
            ),
            (
                "original_item_count",
                json!(3),
                "invalid compiler output accounting",
            ),
            (
                "final_item_count",
                json!(1),
                "invalid compiler output accounting",
            ),
            (
                "retained_topic_ids",
                json!(["a", "a"]),
                "invalid compiler output accounting",
            ),
            (
                "selected_mode",
                json!("unknown"),
                "invalid compiler output mode",
            ),
            (
                "selected_mode",
                json!("artifact_only"),
                "invalid compiler output mode",
            ),
        ] {
            let mut forged = output.clone();
            forged[field] = change;
            assert_eq!(
                verify_body(&forged, &previous, body).map_err(|e| e.to_string()),
                Err(message.to_owned()),
                "{field}"
            );
        }
        Ok(())
    }

    #[test]
    fn prepared_output_pins_new_receipts_and_checks_historical_bytes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        std::fs::create_dir(root.join("review"))?;
        let head = "head-a";
        let metrics = json!({"head":head,"github_review_body_sha256":crate::sha256_hex(b"")});
        let previous = json!({"head":head});
        let intent = json!({"body":""});
        let (_, mut receipt) = crate::degrade_review_body(String::new(), 6000, 12, head);
        receipt.original_bytes = 100;
        receipt.original_item_count = 1;
        receipt
            .dropped_topics
            .push(crate::ReviewOutputDroppedTopic {
                topic_id: "topic-0123456789abcdef-0".into(),
                reason: "public_body_policy_suppressed".into(),
            });
        for mode in ["artifact_only", "inline_only"] {
            receipt.selected_mode = mode.to_owned();
            if mode == "inline_only" {
                receipt.original_bytes = 6200;
                receipt.dropped_topics[0].reason = "lower_evidence_value_or_body_budget".into();
            }
            let raw = serde_json::to_vec(&receipt)?;
            std::fs::write(root.join(OUTPUT), &raw)?;
            let mut sources = super::super::Sources::new(root);
            assert_eq!(check_body(&mut sources, &metrics, &intent)?, receipt);
            assert_eq!(sources.run[OUTPUT], crate::sha256_hex(&raw));
            let mut historical = super::super::Sources::new(root);
            assert_eq!(check_body(&mut historical, &previous, &intent)?, receipt);
            assert!(!historical.run.contains_key(OUTPUT));
            assert!(
                check_body(
                    &mut historical,
                    &previous,
                    &json!({"body":"## Findings\nRestored."})
                )
                .is_err()
            );
        }
        receipt.dropped_topics[0].reason.clear();
        assert_eq!(
            verify_body(&json!(receipt), &metrics, "").map_err(|e| e.to_string()),
            Err(String::from("invalid compiler output accounting"))
        );
        std::fs::remove_file(root.join(OUTPUT))?;
        assert!(check_body(&mut super::super::Sources::new(root), &previous, &intent).is_err());
        Ok(())
    }

    #[test]
    fn full_review_meets_both_public_limits_and_rejects_the_next_byte_or_item() -> Result<()> {
        let head = "checked-head";
        for count in [11, 12] {
            let mut body = String::from("## Findings\n");
            for i in 0..count {
                body.push_str(&format!("- Topic {i}\n"));
            }
            let limit = if count == 12 { 6000 } else { 5999 };
            body.push_str(&"x".repeat(limit - body.len()));
            let (_, expected) = crate::degrade_review_body(body.clone(), 6000, 12, head);
            let digest = crate::sha256_hex(body.as_bytes());
            let metrics = json!({"head":head, "github_review_body_sha256":digest});
            let receipt = verify_body(&json!(expected), &metrics, &body)?;
            assert_eq!(receipt, expected);
            assert_eq!(receipt.schema, crate::OUTPUT_DEGRADATION_SCHEMA);
            assert_eq!(receipt.exact_head_sha, head);
            assert_eq!(receipt.max_bytes, crate::MAX_PR_REVIEW_BODY_BYTES);
            assert_eq!(receipt.max_bullets, crate::MAX_PR_REVIEW_BODY_BULLETS);
            assert_eq!(receipt.final_bytes, body.len());
            assert_eq!(receipt.final_bytes, limit);
            assert_eq!(receipt.original_bytes, receipt.final_bytes);
            assert_eq!(receipt.original_item_count, count);
            assert_eq!(receipt.final_item_count, count);
            assert_eq!(receipt.selected_mode, "full");
            assert_eq!(digest, crate::sha256_hex(body.as_bytes()));
            if count == 12 {
                assert_eq!(receipt.final_bytes, receipt.max_bytes);
                assert_eq!(receipt.final_item_count, receipt.max_bullets);
                let mut too_many = receipt.clone();
                too_many.retained_topic_ids.push("extra".to_owned());
                too_many.final_item_count += 1;
                too_many.original_item_count += 1;
                let mut too_long = receipt.clone();
                too_long.final_bytes += 1;
                too_long.original_bytes += 1;
                let next = format!("{body}y");
                for (value, text) in [(too_many, body.as_str()), (too_long, next.as_str())] {
                    let actual = json!({"head":head,"github_review_body_sha256":crate::sha256_hex(text.as_bytes())});
                    assert_eq!(
                        verify_body(&json!(value), &actual, text).map_err(|e| e.to_string()),
                        Err(String::from("invalid compiler output accounting"))
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn reduced_topics_keep_the_original_occurrence_and_reject_changed_content() -> Result<()> {
        let original = format!(
            "## Summary-only findings\n- X.\n## Confirmed findings\n- X.\n{}\n",
            " ".repeat(6100)
        );
        let (body, receipt) = crate::degrade_review_body(original, 6000, 12, "head");
        let metrics = json!({"head":"head"});
        let keep = &receipt.retained_topic_ids;
        assert_eq!(receipt.selected_mode, "concise_summary");
        assert_eq!(receipt.original_item_count, 2);
        assert_eq!(receipt.final_item_count, 1);
        assert_eq!(
            receipt.dropped_topics[0].reason,
            "duplicate_evidence_folded_into_stronger_topic"
        );
        assert_eq!(crate::topic_ordinal(&keep[0], 2), Some(1));
        assert_eq!(reduced_mode(&receipt, &body)?, "concise_summary");
        assert_eq!(verify_body(&json!(receipt), &metrics, &body)?, receipt);
        let total = receipt.original_item_count;
        assert_eq!(
            crate::verify_reduced_topics(&body, keep, total)?,
            std::collections::BTreeSet::from(["X.".to_owned()])
        );
        for (text, ids, n, message) in [
            (
                "",
                keep.as_slice(),
                total,
                "incorrect number of retained topics",
            ),
            (
                body.as_str(),
                &[][..],
                total,
                "incorrect number of retained topics",
            ),
            (body.as_str(), keep, total - 1, "invalid retained topic ID"),
        ] {
            assert_eq!(
                crate::verify_reduced_topics(text, ids, n).map_err(|e| e.to_string()),
                Err(message.to_owned())
            );
        }
        let altered = body.replace("X.", "Y.");
        assert_eq!(body.len(), altered.len());
        assert_eq!(
            crate::verify_reduced_topics(&altered, keep, total).map_err(|e| e.to_string()),
            Err("retained topic differs from compiler output".to_owned())
        );
        assert_eq!(
            verify_body(&json!(receipt), &metrics, &altered).map_err(|e| e.to_string()),
            Err(String::from("invalid compiler output mode"))
        );
        for id in [
            "",
            " ",
            "topic-0123456789abcdef-01",
            "topic-0123456789abcdef-2",
            "topic-0123456789abcde-0",
            "topic-0123456789ABCDEF-0",
            "topic-g123456789abcdef-0",
            "topic-0123456789abcdef-+1",
            "topic-0123456789aaaaaa-x",
        ] {
            assert_eq!(crate::topic_ordinal(id, 2), None, "{id}");
        }
        assert_eq!(crate::topic_ordinal("topic-0123456789abcdef-0", 1), Some(0));
        assert_eq!(crate::topic_ordinal("topic-0123456789abcdef-1", 2), Some(1));
        assert_eq!(crate::topic_ordinal("topic-0123456789abcdef-0", 0), None);
        Ok(())
    }

    #[test]
    fn duplicate_content_is_legal_only_before_reduction() -> Result<()> {
        let (body, mut receipt) = crate::degrade_review_body(
            "## Confirmed findings\n\n- Fix X.\n- Fix X.\n".to_owned(),
            6000,
            12,
            "h",
        );
        let metrics = json!({"head":"h"});
        assert_eq!(verify_body(&json!(receipt), &metrics, &body)?, receipt);
        assert_eq!(receipt.selected_mode, "full");
        receipt.original_bytes = 6001;
        receipt.selected_mode = "recompressed".to_owned();
        receipt.retained_topic_ids.sort();
        let ids = &receipt.retained_topic_ids;
        let distinct = crate::verify_reduced_topics(&body, ids, receipt.original_item_count)?;
        assert_eq!(ids.len(), 2);
        assert_eq!(distinct.len(), 1);
        assert_eq!(
            distinct,
            std::collections::BTreeSet::from(["Fix X.".to_owned()])
        );
        assert_eq!(
            reduced_mode(&receipt, &body).map_err(|e| e.to_string()),
            Err("unfolded duplicate topic".to_owned())
        );
        assert_eq!(
            verify_body(&json!(receipt), &metrics, &body).map_err(|e| e.to_string()),
            Err("invalid compiler output mode".to_owned())
        );
        Ok(())
    }

    #[test]
    fn reduction_requires_an_actual_limit_or_policy_decision() -> Result<()> {
        let head = "h";
        let metrics = json!({"head":head});
        let (body, mut receipt) =
            crate::degrade_review_body("## Findings\n- One\n- Two\n".to_owned(), 6000, 12, head);
        receipt.selected_mode = "recompressed".to_owned();
        receipt.retained_topic_ids.sort();
        assert_eq!(
            reduced_mode(&receipt, &body).map_err(|e| e.to_string()),
            Err("reduction without a budget or policy decision".into())
        );
        assert_eq!(
            verify_body(&json!(receipt), &metrics, &body).map_err(|e| e.to_string()),
            Err(String::from("invalid compiler output mode"))
        );
        let retained = std::mem::take(&mut receipt.retained_topic_ids);
        receipt.dropped_topics = retained
            .into_iter()
            .map(|topic_id| crate::ReviewOutputDroppedTopic {
                topic_id,
                reason: "public_body_policy_suppressed".into(),
            })
            .collect();
        receipt
            .dropped_topics
            .sort_by(|a, b| a.topic_id.cmp(&b.topic_id));
        receipt.selected_mode = "artifact_only".into();
        receipt.final_bytes = 0;
        receipt.final_item_count = 0;
        assert_eq!(verify_body(&json!(receipt), &metrics, "")?, receipt);
        let mut changed = receipt.clone();
        changed.selected_mode = "inline_only".into();
        assert_eq!(
            verify_body(&json!(changed), &metrics, "").map_err(|e| e.to_string()),
            Err("invalid compiler output mode".into())
        );
        changed = receipt.clone();
        changed.dropped_topics.reverse();
        assert_eq!(
            verify_body(&json!(changed), &metrics, "").map_err(|e| e.to_string()),
            Err("invalid compiler output mode".into())
        );
        changed = receipt.clone();
        changed.original_bytes = 0;
        assert_eq!(
            verify_body(&json!(changed), &metrics, "").map_err(|e| e.to_string()),
            Err("invalid compiler output mode".into())
        );
        for reason in [
            "unknown",
            "lower_evidence_value_or_bullet_budget",
            "lower_evidence_value_or_body_budget",
            "duplicate_evidence_folded_into_existing_topic",
        ] {
            let mut forged = receipt.clone();
            forged.dropped_topics[0].reason = reason.to_owned();
            assert_eq!(
                verify_body(&json!(forged), &metrics, "").map_err(|e| e.to_string()),
                Err(String::from("invalid compiler output mode"))
            );
        }
        receipt.original_bytes = 6000;
        let original = receipt.original_item_count;
        let why = "public_body_policy_suppressed";
        let suppressed = receipt
            .dropped_topics
            .iter()
            .filter(|row| row.reason == why)
            .count();
        assert_eq!(receipt.original_bytes, receipt.max_bytes);
        assert_eq!(receipt.selected_mode, "artifact_only");
        assert_eq!(suppressed, original);
        assert_eq!(original, 2);
        assert_eq!(verify_body(&json!(receipt), &metrics, "")?, receipt);
        receipt.original_bytes = 6001;
        assert_eq!(verify_body(&json!(receipt), &metrics, "")?, receipt);
        for row in &mut receipt.dropped_topics {
            row.reason = "lower_evidence_value_or_body_budget".into();
        }
        assert_eq!(
            verify_body(&json!(receipt), &metrics, "").map_err(|e| e.to_string()),
            Err("invalid compiler output mode".into())
        );
        receipt.selected_mode = "inline_only".into();
        assert_eq!(verify_body(&json!(receipt), &metrics, "")?, receipt);
        Ok(())
    }

    #[test]
    fn reduction_matches_both_limits_independently() -> Result<()> {
        let head = "h";
        let metrics = json!({"head":head});
        for n in [11, 12, 13] {
            let topics = (0..n).map(|i| format!("- Item {i}\n")).collect::<String>();
            for size in [5999, 6000, 6001] {
                let input = format!("{topics:<size$}");
                let (body, receipt) = crate::degrade_review_body(input, 6000, 12, head);
                let original = receipt.original_item_count;
                let dropped = &receipt.dropped_topics;
                assert_eq!(receipt.original_bytes, size);
                assert_eq!(original, n);
                assert_eq!(verify_body(&json!(receipt), &metrics, &body)?, receipt);
                if n == 13 {
                    assert_eq!(receipt.selected_mode, "concise_summary");
                    assert_eq!(dropped.len(), 1);
                    let row = &dropped[0];
                    let why = "lower_evidence_value_or_bullet_budget";
                    assert_eq!(row.reason, why);
                    assert_eq!(reduced_mode(&receipt, &body)?, receipt.selected_mode);
                } else if size == 6001 {
                    assert_eq!(receipt.selected_mode, "recompressed");
                    assert_eq!(reduced_mode(&receipt, &body)?, receipt.selected_mode);
                } else {
                    assert_eq!(receipt.selected_mode, "full");
                    // Keep shortened-output ID ordering valid to isolate the budget.
                    let mut claimed = receipt;
                    claimed.retained_topic_ids.sort();
                    assert_eq!(
                        reduced_mode(&claimed, &body).map_err(|e| e.to_string()),
                        Err("reduction without a budget or policy decision".into())
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn reductions_distinguish_no_topics_from_oversize_topic() -> Result<()> {
        let text = "x".repeat(6001);
        let metrics = json!({"head":"h"});
        let (body, receipt) = crate::degrade_review_body(text.clone(), 6000, 12, "h");
        let original = receipt.original_item_count;
        assert_eq!(original, 0);
        assert_eq!(receipt.selected_mode, "artifact_only");
        assert_eq!(reduced_mode(&receipt, &body)?, receipt.selected_mode);
        assert_eq!(verify_body(&json!(receipt), &metrics, "")?, receipt);

        let (body, receipt) = crate::degrade_review_body(format!("- {text}"), 6000, 12, "h");
        assert_eq!(receipt.original_item_count, 1);
        assert_eq!(receipt.selected_mode, "inline_only");
        assert_eq!(receipt.dropped_topics.len(), 1);
        assert_eq!(
            receipt.dropped_topics[0].reason,
            "lower_evidence_value_or_body_budget"
        );
        assert_eq!(reduced_mode(&receipt, &body)?, receipt.selected_mode);
        assert_eq!(verify_body(&json!(receipt), &metrics, "")?, receipt);
        let mut forged = receipt;
        forged.dropped_topics[0].reason = "duplicate_evidence_folded_into_existing_topic".into();
        assert_eq!(
            reduced_mode(&forged, &body).map_err(|e| e.to_string()),
            Err("inconsistent folded or over-budget topics".into())
        );
        Ok(())
    }

    #[test]
    fn bounded_bodies_keep_their_compiler_decision() -> Result<()> {
        let head = "head-a";
        for (mode, text) in [
            (
                "concise_summary",
                format!(
                    "## Findings\n{}",
                    (0..14)
                        .map(|i| format!("- Change {i}\n"))
                        .collect::<String>()
                ),
            ),
            (
                "recompressed",
                format!("## Findings\n- Fix the price.\n{}\n", " ".repeat(6100)),
            ),
        ] {
            let (body, receipt) = crate::degrade_review_body(text, 6000, 12, head);
            let metrics =
                json!({"head":head,"github_review_body_sha256":crate::sha256_hex(body.as_bytes())});
            assert_eq!(receipt.selected_mode, mode);
            assert_eq!(verify_body(&json!(receipt), &metrics, &body)?, receipt);
            assert_eq!(receipt.final_bytes, body.len());
            assert_eq!(receipt.final_item_count, receipt.retained_topic_ids.len());
            assert_eq!(
                receipt.original_item_count,
                receipt.retained_topic_ids.len() + receipt.dropped_topics.len()
            );
        }
        Ok(())
    }

    #[test]
    fn prepared_summary_requires_model_eligibility_and_exact_utf8_bytes() -> Result<()> {
        let mut surface = surface();
        let body = "## Findings\né";
        let intent = json!({"event":"COMMENT","body":body,"comments":[]});
        let mut metrics = metrics();
        metrics["prepared_review_body"] = json!(true);
        metrics["github_review_body_bytes"] = json!(body.len());
        assert_eq!(prepared(&surface, &intent)?, (body.to_owned(), 0));
        let has_payload = intent["event"] == "COMMENT";
        assert_eq!(
            initial_kind(&surface, &metrics, &intent, has_payload)?,
            Initial::PREPARED
        );
        assert!(initial_kind(&surface, &metrics, &intent, !has_payload).is_err());
        for bad in [json!(body.chars().count()), json!(false), Value::Null] {
            metrics["github_review_body_bytes"] = bad;
            assert!(initial_kind(&surface, &metrics, &intent, true).is_err());
        }
        for bad in ["", " ", "Check this alone."] {
            let mut invalid = intent.clone();
            invalid["body"] = json!(bad);
            assert!(prepared(&surface, &invalid).is_err());
        }
        surface.terminal["model_mode"] = json!("off");
        assert!(prepared(&surface, &intent).is_err());
        Ok(())
    }

    #[test]
    fn prepared_inline_only_checks_selection_body_and_applicable_edit() -> Result<()> {
        let mut surface = surface();
        let body = "[correctness] The caller expects 41.";
        let inline =
            json!({"body":body,"side":"RIGHT","path":"b/x.rs","line":2,"suggestion":"    41"});
        let intent = json!({"event":"COMMENT","body":"","comments":[inline]});
        let mut row = inline.clone();
        row["lane"] = json!("correctness");
        row["severity"] = json!("high");
        row["confidence"] = json!("high");
        row["evidence"] = json!("executed test");
        row["body"] = json!(format!("{body} Please run cargo test."));
        let mut other = row.clone();
        other["line"] = json!(1);
        other["evidence"] = json!("diff");
        let mut internal = row.clone();
        internal["body"] = json!("Duplicate inline");
        let rows: Vec<crate::ReviewInlineComment> =
            serde_json::from_value(json!([other, internal, row]))?;
        let (all, selected) = crate::public_inline_candidates(&rows, 1);
        assert_eq!((all.len(), selected.len()), (2, 1));
        assert_eq!(selected[0].line, 2);
        assert_eq!(selected[0].body, body);
        let anchors = crate::right_side_diff_line_text_matching(surface.patch, |path, n| {
            path == "b/x.rs" && n == 2
        });
        assert_eq!(
            anchors
                .get(&(String::from("b/x.rs"), 2))
                .map(String::as_str),
            Some("    42")
        );
        assert!(crate::right_side_diff_line_text_matching(surface.patch, |_, n| n != 2).is_empty());
        surface.selected = selected;
        surface.terminal["inline_comments"] = json!(1);
        let mut metrics = metrics();
        metrics["prepared_inline_comments"] = json!(1);
        metrics["github_review_comments"] = json!(1);
        assert_eq!(prepared(&surface, &intent)?, (String::new(), 1));
        assert_eq!(
            initial_kind(&surface, &metrics, &intent, true)?,
            Initial::PREPARED
        );
        for (field, changed) in [
            ("path", json!("x.rs")),
            ("line", json!(3)),
            ("line", json!(true)),
            ("body", json!("[correctness] Ignore the check.")),
            ("suggestion", json!("    40")),
            ("side", json!("LEFT")),
            ("body", json!("No prefix")),
            ("extra", json!(0)),
        ] {
            let mut invalid = intent.clone();
            invalid["comments"][0][field] = changed;
            assert!(prepared(&surface, &invalid).is_err(), "{field}");
        }
        surface.patch = "+++ b/x.rs\n@@ -2 +2 @@\n+    42\n";
        assert!(prepared(&surface, &intent).is_err());
        Ok(())
    }

    #[test]
    fn skipped_value_distinguishes_proof_only_withheld_and_unavailable() -> Result<()> {
        let mut surface = surface();
        let metrics = metrics();
        let intent = json!({"schema_version":1,"status":"skipped","reason":"No public payload.",
            "review_payload_status":"skipped_empty_smoke","terminal_state":"needs-reviewer-attention",
            "github_review_json":null,"model_mode":"auto","run_pass":"opened",
            "inline_comments":0,"summary_only_findings":0,
            "missing_or_failed_sensor_evidence":0,"missing_or_failed_model_evidence":0});
        assert_eq!(
            initial_kind(&surface, &metrics, &intent, false)?,
            Initial::QUIET
        );
        for (key, bad) in [
            ("reason", json!("  ")),
            ("inline_comments", json!(1)),
            ("summary_only_findings", json!(1)),
            ("missing_or_failed_model_evidence", json!(1)),
            ("missing_or_failed_sensor_evidence", json!(1)),
            ("extra", Value::Null),
        ] {
            let mut invalid = intent.clone();
            invalid[key] = bad;
            assert!(
                skipped(&surface.terminal, &metrics, &invalid).is_err(),
                "{key}"
            );
        }
        for (present, error) in [
            (json!(false), "contradictory reviewer value"),
            (json!(1), "missing reviewer value"),
            (Value::Null, "missing reviewer value"),
        ] {
            surface.terminal["reviewer_value_present"] = present;
            assert_eq!(
                initial_kind(&surface, &metrics, &intent, false).map_err(|e| e.to_string()),
                Err(error.to_owned())
            );
        }
        for (status, value, kind) in [
            ("artifact-only", false, Initial::QUIET),
            ("sufficient", false, Initial::QUIET),
            ("failed-to-review", false, Initial::UNKNOWN),
            ("failed-to-review", true, Initial::UNKNOWN),
        ] {
            let mut skip = intent.clone();
            skip["terminal_state"] = json!(status);
            surface.terminal["status"] = json!(status);
            surface.terminal["reviewer_value_present"] = json!(value);
            assert_eq!(initial_kind(&surface, &metrics, &skip, false)?, kind);
        }
        let mut withheld = intent;
        surface.terminal["status"] = json!("needs-reviewer-attention");
        surface.terminal["summary_only_findings"] = json!(1);
        surface.terminal["substantive_summary_only_findings"] = json!(1);
        withheld["summary_only_findings"] = json!(1);
        assert_eq!(
            initial_kind(&surface, &metrics, &withheld, false)?,
            Initial::WITHHELD
        );
        Ok(())
    }
}
