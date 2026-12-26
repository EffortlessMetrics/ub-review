//! Check what the compiler could actually have prepared. The initial delivery
//! is immutable, independent of any later post attempt or retained response.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Delivery, ReviewSurface, initial_delivery};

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
