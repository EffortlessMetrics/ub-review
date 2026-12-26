// Validation and inline-comment test cluster, extracted from src/main.rs mod tests (#597).
// Resolves shared fixtures through `super::*` and production symbols through `crate::*`.
use super::*;
use crate::*;

#[test]
fn review_path_identity_survives_b_directory_to_written_payload() -> Result<()> {
    for path in ["src/lib.rs", "b/src/lib.rs", "b/b/src/lib.rs"] {
        let temp = tempfile::tempdir()?;
        let mut diff = test_diff();
        diff.changed_files = vec![path.to_owned()];
        diff.patch = format!(
            "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-let limit = count + 1;\n+let limit = count - 1;\n"
        );
        let right_lines = right_side_diff_lines(&diff.patch);
        let lane = model_lane("tests-oracle", "Test oracle", &[], "Check bounds.");
        let evidence = format!("{path}:1 subtracts before checking the zero boundary");
        let comment = validate_inline_candidate(
            &lane,
            ModelCandidateComment {
                severity: "high".to_owned(),
                confidence: "high".to_owned(),
                path: path.to_owned(),
                line: 1,
                body: "Subtracting from a zero count underflows before the bounds check."
                    .to_owned(),
                evidence: evidence.clone(),
                suggestion: None,
            },
            &right_lines,
        )
        .map_err(|finding| {
            anyhow::anyhow!("valid source anchor was demoted: {}", finding.reason)
        })?;
        assert_eq!(comment.evidence, evidence);
        let args = test_run_args(temp.path().to_path_buf());
        let plan = test_plan(Vec::new());
        let policy = ReviewBodyPolicy::default();
        let surface = compile_review_surface(ReviewCompilerInput {
            shared_context_id: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            review_body_policy: &policy,
            run_pass: RunPass::Manual,
            post_review_on: &[],
            args: &args,
            plan: &plan,
            diff: &diff,
            model_lanes: &[model_lane_receipt("tests-oracle", "ok")],
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            inline_comments: &[comment],
            summary_only_findings: &[],
            observations: &[],
            proof_receipts: &[],
            suggested_issues: &[],
            final_follow_up_tasks: 0,
            reporter_distillation: None,
        })?;
        assert!(surface.should_prepare_github_review);
        assert_eq!(surface.review_payload_status, "prepared");
        write_github_review_payload(
            temp.path(),
            &surface.github_review,
            &right_lines,
            &policy,
            false,
        )?;
        let public: serde_json::Value =
            serde_json::from_slice(&fs::read(temp.path().join("github-review.json"))?)?;
        assert_eq!(
            public["comments"]
                .as_array()
                .context("comments missing")?
                .len(),
            1
        );
        assert_eq!(
            public["comments"][0]["path"], path,
            "wrong location in actionable payload: {public}"
        );
        assert_eq!(public["comments"][0]["line"], 1);
        assert_eq!(public["comments"][0]["side"], "RIGHT");
        assert!(
            public["comments"][0]["body"]
                .as_str()
                .context("body missing")?
                .contains("underflows")
        );
    }
    Ok(())
}

// Joined offline proof of the artifact-only internal_audit contract. These
// invented tokens are canaries, not credentials; public finding text is not
// promised arbitrary secret detection by this contract.
#[test]
fn model_public_privacy_join_retains_private_audit_and_public_evidence() -> Result<()> {
    for has_finding in [false, true] {
        let temp = tempfile::tempdir()?;
        let model_dir = temp.path().join("model");
        let review_dir = temp.path().join("review");
        fs::create_dir_all(&review_dir)?;
        let lane = model_lane("tests-oracle", "Test oracle", &["tokmd"], "Check tests.");
        // Build the same token-shaped runtime canary without placing a literal
        // credential-shaped header in the source diff sent to shared context.
        let private_bearer = ["Bearer", "offline_rejected_hypothesis_5831"].join(" ");
        let private_tokens = [
            "SYNTHETIC_API_KEY=offline_audit_surface_7429",
            private_bearer.as_str(),
            "SYNTHETIC_PASSWORD=offline_uncertainty_9164",
        ];
        let finding_body =
            "[tests-oracle] The changed route lacks a discriminating boundary assertion.";
        let finding_evidence =
            "src/lib.rs:2 added pointer; synthetic focused receipt boundary-oracle";
        let mut wire = serde_json::json!({
            "internal_audit": {
                "surfaces_checked": [private_tokens[0]],
                "strongest_rejected_hypothesis": private_tokens[1],
                "remaining_local_uncertainty": private_tokens[2]
            },
            "candidate_findings": [],
            "observations": [],
            "proof_intents": []
        });
        if has_finding {
            wire["candidate_findings"] = serde_json::json!([{
                "severity": "medium", "confidence": "high",
                "path": "src/lib.rs", "line": 2,
                "body": finding_body, "evidence": finding_evidence
            }]);
        }
        let raw = serde_json::to_string(&wire)?;
        let output: LaneModelOutput = serde_json::from_str(&raw)?;
        assert_eq!(
            output.internal_audit_classification,
            InternalAuditClassification::ValidNonEmpty
        );
        let audit = output
            .internal_audit
            .as_ref()
            .context("private audit missing")?;
        write_internal_audit_artifact(&model_dir, &lane.id, audit)?;
        let retained = fs::read_to_string(internal_audit_artifact_path(&model_dir, &lane.id)?)?;
        for token in private_tokens {
            assert!(raw.contains(token));
            assert!(
                retained.contains(token),
                "private audit evidence must survive"
            );
        }
        let mut diff = test_diff();
        diff.patch = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,4 @@\n pub fn active_len(len: usize) -> usize {\n+    let ptr = &len as *const usize;\n     len\n }\n".to_owned();
        let right_lines = right_side_diff_lines(&diff.patch);
        let mut inline = Vec::new();
        let mut summary = Vec::new();
        let mut observations = Vec::new();
        let mut requests = Vec::new();
        let mut intents = Vec::new();
        let mut issues = Vec::new();
        apply_model_output(
            &lane,
            output,
            &right_lines,
            ModelOutputSinks {
                inline_comments: &mut inline,
                summary_only_findings: &mut summary,
                model_observations: &mut observations,
                proof_requests: &mut requests,
                proof_intents: &mut intents,
                issue_candidates: &mut issues,
            },
        );
        assert_eq!(inline.len(), usize::from(has_finding));
        assert!(summary.is_empty());
        assert!(observations.is_empty());
        assert!(requests.is_empty());
        assert!(intents.is_empty());
        assert!(issues.is_empty());
        let args = test_run_args(temp.path().to_path_buf());
        let plan = test_plan(Vec::new());
        let policy = ReviewBodyPolicy::default();
        let lanes = [model_lane_receipt("tests-oracle", "ok")];
        let surface = compile_review_surface(ReviewCompilerInput {
            shared_context_id: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            review_body_policy: &policy,
            run_pass: RunPass::Manual,
            post_review_on: &[],
            args: &args,
            plan: &plan,
            diff: &diff,
            model_lanes: &lanes,
            missing_or_failed_sensor_evidence: &[],
            missing_or_failed_model_evidence: &[],
            inline_comments: &inline,
            summary_only_findings: &summary,
            observations: &observations,
            proof_receipts: &[],
            suggested_issues: &[],
            final_follow_up_tasks: 0,
            reporter_distillation: None,
        })?;
        assert_eq!(surface.should_prepare_github_review, has_finding);
        assert_eq!(
            surface.review_payload_status,
            if has_finding {
                "prepared"
            } else {
                "skipped_empty_smoke"
            }
        );
        // Exercise the real payload validator/writer offline. The empty
        // projection must be rejected without creating a public artifact.
        let write_result = write_github_review_payload(
            &review_dir,
            &surface.github_review,
            &right_lines,
            &policy,
            false,
        );
        let public_bytes = if has_finding {
            write_result?;
            fs::read_to_string(review_dir.join("github-review.json"))?
        } else {
            let error = write_result
                .err()
                .context("empty review unexpectedly admitted")?;
            assert!(error.to_string().contains("missing reviewer-value content"));
            assert!(!review_dir.join("github-review.json").exists());
            serde_json::to_string(&surface.github_review)?
        };
        let public: serde_json::Value = serde_json::from_str(&public_bytes)?;
        for token in private_tokens {
            assert!(
                !public_bytes.contains(token),
                "private canary leaked to public JSON"
            );
            assert!(
                !surface.artifact_body.contains(token),
                "audit escaped its private lane artifact"
            );
        }
        assert_eq!(public["event"], "COMMENT");
        assert_eq!(
            public["comments"]
                .as_array()
                .context("comments missing")?
                .len(),
            usize::from(has_finding)
        );
        if has_finding {
            assert_eq!(inline[0].evidence, finding_evidence);
            assert!(surface.artifact_body.contains(finding_evidence));
            assert_eq!(public["comments"][0]["path"], "src/lib.rs");
            assert_eq!(public["comments"][0]["line"], 2);
            assert_eq!(public["comments"][0]["side"], "RIGHT");
            assert_eq!(public["comments"][0]["body"], finding_body);
        } else {
            assert_eq!(public["body"], "");
        }
        assert_eq!(
            fs::read_to_string(internal_audit_artifact_path(&model_dir, &lane.id)?)?,
            retained
        );
    }
    Ok(())
}

#[test]
fn summary_only_guard_rejects_unsupported_model_findings() -> Result<()> {
    let lane = default_lanes()
        .into_iter()
        .find(|lane| lane.id == "tests")
        .ok_or_else(|| anyhow::anyhow!("tests lane missing"))?;

    let accepted = validate_summary_only_candidate(
        &lane,
        ModelCandidateFinding {
            severity: "medium".to_owned(),
            confidence: "medium-high".to_owned(),
            reason: "The test reaches the helper but does not reveal the changed behavior."
                .to_owned(),
            evidence: "ripr summary excerpt".to_owned(),
        },
    );
    assert_eq!(accepted.severity, "medium");
    assert_eq!(accepted.confidence, "medium-high");
    assert_eq!(accepted.evidence, "ripr summary excerpt");

    let rejected = validate_summary_only_candidate(
        &lane,
        ModelCandidateFinding {
            severity: "medium".to_owned(),
            confidence: "medium-high".to_owned(),
            reason: " ".to_owned(),
            evidence: "".to_owned(),
        },
    );
    assert_eq!(rejected.severity, "low");
    assert_eq!(rejected.confidence, "medium");
    assert!(rejected.reason.contains("reason_present=false"));
    assert!(rejected.reason.contains("evidence_present=false"));
    assert_eq!(rejected.evidence, "model summary-only candidate guardrail");
    Ok(())
}

#[test]
fn sibling_source_route_prompt_requires_scan_boundaries() -> Result<()> {
    let lane = default_lanes()
        .into_iter()
        .find(|lane| lane.id == "source-route")
        .ok_or_else(|| anyhow::anyhow!("source-route lane missing"))?;

    let guidance = crate::lane_specific_prompt_guidance(&lane);

    assert!(guidance.contains("no-match scan"));
    assert!(guidance.contains("not proof that no sibling paths exist"));
    assert!(guidance.contains("checked pattern/scope"));
    assert!(guidance.contains("unscanned variants"));
    Ok(())
}

#[test]
fn sibling_summary_completeness_claim_becomes_verification_observation() -> Result<()> {
    let lane = lane_plan("sibling-paths");
    let output = LaneModelOutput {
            summary: Some(
                "No analogous sibling panic paths were found, so the fix is correctly scoped and need not be broadened."
                    .to_owned(),
            ),
            internal_audit: None,
            internal_audit_classification: InternalAuditClassification::Absent,
            inline_comments: Vec::new(),
            candidate_findings: Vec::new(),
            summary_only_findings: Vec::new(),
            observations: Vec::new(),
            failed_objections: Vec::new(),
            proof_requests: Vec::new(),
            proof_intents: Vec::new(),
            issue_candidates: Vec::new(),
            degraded: false,
        };
    let mut inline_comments = Vec::new();
    let mut summary_only_findings = Vec::new();
    let mut observations = Vec::new();
    let mut proof_requests = Vec::new();
    let mut issue_candidates = Vec::new();

    apply_model_output(
        &lane,
        output,
        &BTreeSet::new(),
        ModelOutputSinks {
            inline_comments: &mut inline_comments,
            summary_only_findings: &mut summary_only_findings,
            model_observations: &mut observations,
            proof_requests: &mut proof_requests,
            proof_intents: &mut Vec::new(),
            issue_candidates: &mut issue_candidates,
        },
    );

    assert!(inline_comments.is_empty());
    assert!(summary_only_findings.is_empty());
    assert!(proof_requests.is_empty());
    assert_eq!(observations.len(), 1);
    let observation = &observations[0];
    assert_eq!(observation.question, "sibling-path-coverage");
    assert_eq!(observation.kind, "source-route-gap");
    assert_eq!(observation.status, "open");
    assert_eq!(observation.severity, "medium");
    assert_eq!(observation.confidence, "high");
    assert_eq!(
        observation.dedupe_key,
        crate::SIBLING_COMPLETENESS_OVERCLAIM_DEDUPE_KEY
    );
    assert!(
        observation
            .evidence
            .iter()
            .any(|item| item.contains("narrow no-match scans"))
    );

    let pr_body = render_review_body(
        "shared-context-test",
        &test_plan(Vec::new()),
        &test_diff(),
        &[],
        &[],
        &[],
        &[],
        &[],
        &observations,
        &[],
        16_384,
        ReviewBodyAudience::PullRequest,
    );

    assert!(pr_body.contains("## Decision"));
    assert!(pr_body.contains("## Verification questions"));
    assert!(pr_body.contains("Check sibling-path scan coverage"));
    assert!(!pr_body.contains("## Refuted"));
    assert!(!pr_body.contains("correctly scoped"));
    assert!(!pr_body.contains("No analogous"));
    Ok(())
}

#[test]
fn sibling_failed_objection_completeness_claim_is_not_refuted() {
    let lane = lane_plan("source-route");

    let observation = validate_failed_objection(
        &lane,
        ModelFailedObjection {
            claim: "No analogous sibling panic paths were found.".to_owned(),
            reason: "The fix is correctly scoped and need not be broadened.".to_owned(),
            confidence: Some("high".to_owned()),
            kind: Some("resolved-check".to_owned()),
            evidence: vec!["single-pattern write/dispose scan".to_owned()],
        },
        0,
    );

    assert_eq!(observation.question, "sibling-path-coverage");
    assert_eq!(observation.kind, "source-route-gap");
    assert_eq!(observation.status, "open");
    assert_ne!(observation.status, "refuted");
    assert_eq!(
        observation.dedupe_key,
        crate::SIBLING_COMPLETENESS_OVERCLAIM_DEDUPE_KEY
    );
}

#[test]
fn scoped_sibling_scan_limit_remains_coverage_limited() {
    let lane = lane_plan("sibling-paths");

    let observation = validate_model_observation(
        &lane,
        ModelCandidateObservation {
            claim: "Checked write/dispose only; did not scan ptr/toBuffer or to_int64 paths."
                .to_owned(),
            question: Some("sibling-paths".to_owned()),
            kind: Some("source-route-gap".to_owned()),
            status: Some("open".to_owned()),
            severity: Some("medium".to_owned()),
            confidence: Some("medium".to_owned()),
            path: None,
            line: None,
            evidence: vec!["coverage-limited sibling scan".to_owned()],
            dedupe_key: Some("coverage-limited-sibling-scan".to_owned()),
        },
        0,
    );

    assert_eq!(
        observation.claim,
        "Checked write/dispose only; did not scan ptr/toBuffer or to_int64 paths."
    );
    assert_eq!(observation.kind, "source-route-gap");
    assert_eq!(observation.status, "open");
    assert_eq!(observation.dedupe_key, "coverage-limited-sibling-scan");
    assert_eq!(observation.source, "model-observation");
}

#[test]
fn review_patch_quoted_filename_preserves_anchor_identity() {
    let patch = concat!(
        "diff --git a/ordinary.rs b/ordinary.rs\n",
        "--- a/ordinary.rs\n+++ b/ordinary.rs\n@@ -1 +1 @@\n-old\n+ordinary\n",
        "diff --git \"a/caf\\303\\251.rs\" \"b/caf\\303\\251.rs\"\n",
        "--- \"a/caf\\303\\251.rs\"\n+++ \"b/caf\\303\\251.rs\"\n",
        "@@ -7 +7 @@\n-old\n+quoted\n",
    );
    let lines = right_side_diff_line_text(patch);
    assert_eq!(
        lines.get(&("ordinary.rs".to_owned(), 1)),
        Some(&"ordinary".to_owned())
    );
    assert_eq!(
        lines.get(&("café.rs".to_owned(), 7)),
        Some(&"quoted".to_owned())
    );
    assert!(!lines.contains_key(&("ordinary.rs".to_owned(), 7)));
}

#[test]
fn review_patch_invalid_quoted_filename_never_reuses_previous_path() {
    for header in [
        r#"+++ "b/bad\400.rs""#,
        r#"+++ "b/bad\q.rs""#,
        r#"+++ "b/with\\slash.rs""#,
    ] {
        let patch = format!(
            "diff --git a/ordinary.rs b/ordinary.rs\n+++ b/ordinary.rs\n@@ -1 +1 @@\n-old\n+ordinary\ndiff --git a/other b/other\n{header}\n@@ -7 +7 @@\n-old\n+wrong\n"
        );
        let lines = right_side_diff_line_text(&patch);
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines.get(&("ordinary.rs".to_owned(), 1)),
            Some(&"ordinary".to_owned())
        );
    }
}

#[test]
fn review_patch_git_c_escapes_preserve_exact_anchor_paths() {
    // Git uses these escapes for control bytes and quotes within a filename.
    for (encoded, expected) in [
        (r"a\ab.rs", "a\u{7}b.rs"),
        (r"a\bb.rs", "a\u{8}b.rs"),
        (r"a\tb.rs", "a\tb.rs"),
        (r"a\nb.rs", "a\nb.rs"),
        (r"a\vb.rs", "a\u{b}b.rs"),
        (r"a\fb.rs", "a\u{c}b.rs"),
        (r"a\rb.rs", "a\rb.rs"),
        (r#"a\"b.rs"#, "a\"b.rs"),
        (r"a\303\251b.rs", "aéb.rs"),
    ] {
        let patch = format!("diff --git a/x b/x\n+++ \"b/{encoded}\"\n@@ -1 +1 @@\n-old\n+new\n");
        let lines = right_side_diff_line_text(&patch);
        assert_eq!(lines.len(), 1, "{encoded}");
        assert_eq!(
            lines.get(&(expected.to_owned(), 1)),
            Some(&"new".to_owned()),
            "{encoded}"
        );
    }
}

#[test]
fn right_side_diff_keeps_marker_text_inside_a_hunk() {
    let patch = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n\
@@ -2,3 +2,3 @@\n---legacy\n+--mode=fast\n --verbose\n-flag\n+++ b/not-a-header\n\
\\ No newline at end of file\n@@ -9 +9 @@\n--- old\n+++ new\n";
    let lines = right_side_diff_line_text(patch);
    let expected = [
        (2, "--mode=fast"),
        (3, "--verbose"),
        (4, "++ b/not-a-header"),
        (9, "++ new"),
    ];
    assert_eq!(lines.len(), expected.len());
    // A deleted "--legacy" cannot consume the first new-side line.
    let new_line = lines.keys().next().map(|(_, line_no)| *line_no);
    assert_eq!(new_line, Some(2));
    for (line_no, text) in expected {
        assert_eq!(
            lines
                .get(&(String::from("src/lib.rs"), line_no))
                .map(String::as_str),
            Some(text)
        );
    }
    assert!(!lines.contains_key(&(String::from("src/lib.rs"), 5)));
    assert!(!lines.contains_key(&(String::from("not-a-header"), 9)));
    let keep = |path: &str, line_no: u32| path == "src/lib.rs" && (line_no == 3 || line_no == 9);
    let subset = right_side_diff_line_text_matching(patch, keep);
    assert_eq!(
        subset,
        std::collections::BTreeMap::from([
            ((String::from("src/lib.rs"), 3), String::from("--verbose")),
            ((String::from("src/lib.rs"), 9), String::from("++ new")),
        ])
    );
    let selected = lines
        .into_iter()
        .filter(|((path, line_no), _)| keep(path, *line_no))
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(right_side_diff_line_text_matching(patch, keep), selected);
}

#[test]
fn right_side_diff_counts_bare_blank_context_without_inventing_a_final_line() {
    for blank in [" ", ""] {
        for end in ["", "\n", "\r\n"] {
            let patch = format!(
                "+++ b/x.rs\n@@ -1,4 +1,4 @@\n context\n{blank}\n---legacy\n+--mode=fast\n --verbose{end}"
            );
            let lines = right_side_diff_line_text(&patch);
            let text = |n| lines.get(&("x.rs".to_owned(), n)).map(String::as_str);
            assert_eq!(text(1), Some("context"));
            assert_eq!(text(2), Some(""));
            assert_eq!(text(3), Some("--mode=fast"));
            assert_eq!(text(4), Some("--verbose"));
            assert_eq!(text(5), None);
            assert_eq!(lines.len(), 4);
        }
    }
}

#[test]
fn review_patch_unusable_file_headers_do_not_inherit_prior_file() {
    for header in [
        "",
        "+++ /dev/null\n",
        "+++ \"a/wrong-prefix.rs\"\n",
        "+++ \"b/invalid\\377.rs\"\n",
        "+++ \"b/unterminated.rs\n",
    ] {
        let patch = format!(
            "diff --git a/first.rs b/first.rs\n+++ b/first.rs\n@@ -1 +1 @@\n-old\n+first\ndiff --git a/second.rs b/second.rs\n{header}@@ -4 +4 @@\n-old\n+second\n"
        );
        let lines = right_side_diff_line_text(&patch);
        assert_eq!(lines.len(), 1, "{header:?}");
        assert_eq!(
            lines.get(&("first.rs".to_owned(), 1)),
            Some(&"first".to_owned())
        );
        assert!(!lines.contains_key(&("first.rs".to_owned(), 4)));
    }
}

#[test]
fn inline_guard_accepts_only_right_side_diff_lines() -> Result<()> {
    let patch = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@
 pub fn active_len(len: usize) -> usize {
+    let ptr = &len as *const usize;
     len
 }
";
    let line_map = right_side_diff_lines(patch);
    let lane = default_lanes()
        .into_iter()
        .find(|lane| lane.id == "tests")
        .ok_or_else(|| anyhow::anyhow!("tests lane missing"))?;
    let accepted = validate_inline_candidate(
        &lane,
        ModelCandidateComment {
            severity: "medium".to_owned(),
            confidence: "medium-high".to_owned(),
            path: "src/lib.rs".to_owned(),
            line: 2,
            body: "This reaches the helper but does not assert the changed boundary.".to_owned(),
            evidence: "diff hunk".to_owned(),
            suggestion: None,
        },
        &line_map,
    )
    .map_err(|finding| anyhow::anyhow!("unexpected rejection: {}", finding.reason))?;
    assert_eq!(accepted.side, "RIGHT");
    assert!(accepted.body.starts_with("[tests]"));
    assert!(accepted.suggestion.is_none());

    let model_suggestion = validate_inline_candidate(
        &lane,
        ModelCandidateComment {
            severity: "medium".to_owned(),
            confidence: "medium-high".to_owned(),
            path: "src/lib.rs".to_owned(),
            line: 2,
            body: "[tests] the assertion never observes the changed boundary".to_owned(),
            evidence: "diff hunk".to_owned(),
            suggestion: Some("assert!(proved);".to_owned()),
        },
        &line_map,
    )
    .map_err(|finding| anyhow::anyhow!("unexpected rejection: {}", finding.reason))?;
    assert_eq!(
        model_suggestion.suggestion.as_deref(),
        Some("assert!(proved);"),
        "a well-formed suggestion is admitted on content, not on lane identity"
    );

    let prose_suggestion = validate_inline_candidate(
        &lane,
        ModelCandidateComment {
            severity: "medium".to_owned(),
            confidence: "medium-high".to_owned(),
            path: "src/lib.rs".to_owned(),
            line: 2,
            body: "[tests] the assertion never observes the changed boundary".to_owned(),
            evidence: "diff hunk".to_owned(),
            suggestion: Some("Consider asserting the changed boundary here".to_owned()),
        },
        &line_map,
    )
    .map_err(|finding| anyhow::anyhow!("unexpected rejection: {}", finding.reason))?;
    assert!(
        prose_suggestion.suggestion.is_none(),
        "reviewer commentary is not committable replacement text"
    );

    let rejected = validate_inline_candidate(
        &lane,
        ModelCandidateComment {
            severity: "medium".to_owned(),
            confidence: "medium-high".to_owned(),
            path: "src/lib.rs".to_owned(),
            line: 50,
            body: "[tests] guessed stale line".to_owned(),
            evidence: "none".to_owned(),
            suggestion: None,
        },
        &line_map,
    );
    assert!(rejected.is_err());
    let missing_evidence = validate_inline_candidate(
        &lane,
        ModelCandidateComment {
            severity: "medium".to_owned(),
            confidence: "medium-high".to_owned(),
            path: "src/lib.rs".to_owned(),
            line: 2,
            body: "[tests] line-valid but unsupported claim".to_owned(),
            evidence: "".to_owned(),
            suggestion: None,
        },
        &line_map,
    );
    assert!(missing_evidence.is_err_and(|finding| {
        // A candidate rejected for having no evidence must NOT surface its
        // claim publicly: missing evidence is recorded as missing evidence,
        // never as clean evidence. The diagnostic stays in `reason`, which is
        // what keeps the finding artifact-only.
        finding.reason.contains("evidence_present=false")
            && !finding.reason.contains("line-valid but unsupported claim")
            && crate::is_pr_body_artifact_only_finding(&finding)
    }));

    let empty_body = validate_inline_candidate(
        &lane,
        ModelCandidateComment {
            severity: "medium".to_owned(),
            confidence: "medium-high".to_owned(),
            path: "src/lib.rs".to_owned(),
            line: 2,
            body: "   ".to_owned(),
            evidence: "diff hunk".to_owned(),
            suggestion: None,
        },
        &line_map,
    );
    // With no model text to preserve, the diagnostic is the only surviving text.
    assert!(empty_body.is_err_and(|finding| { finding.reason.contains("body_present=false") }));
    Ok(())
}

#[test]
fn candidate_only_lanes_cannot_emit_inline_comments() {
    let patch = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@
 pub fn active_len(len: usize) -> usize {
+    let ptr = &len as *const usize;
     len
 }
";
    let line_map = right_side_diff_lines(patch);
    let lane = model_lane(
        "source-route-fast",
        "Fast source-route candidate generation",
        &["tokmd", "ast-grep"],
        "Generate candidate-only public API route and helper caller gaps.",
    );
    let output = LaneModelOutput {
        summary: None,
        internal_audit: None,
        internal_audit_classification: InternalAuditClassification::Absent,
        inline_comments: vec![ModelCandidateComment {
            severity: "medium".to_owned(),
            confidence: "medium-high".to_owned(),
            path: "src/lib.rs".to_owned(),
            line: 2,
            body: "[source-route-fast] This is line-valid but must stay candidate-only.".to_owned(),
            evidence: "diff hunk".to_owned(),
            suggestion: None,
        }],
        candidate_findings: Vec::new(),
        summary_only_findings: Vec::new(),
        observations: Vec::new(),
        failed_objections: Vec::new(),
        proof_requests: Vec::new(),
        proof_intents: Vec::new(),
        issue_candidates: Vec::new(),
        degraded: false,
    };
    let mut inline_comments = Vec::new();
    let mut summary_only_findings = Vec::new();
    let mut model_observations = Vec::new();
    let mut proof_requests = Vec::new();
    let mut issue_candidates = Vec::new();

    apply_model_output(
        &lane,
        output,
        &line_map,
        ModelOutputSinks {
            inline_comments: &mut inline_comments,
            summary_only_findings: &mut summary_only_findings,
            model_observations: &mut model_observations,
            proof_requests: &mut proof_requests,
            proof_intents: &mut Vec::new(),
            issue_candidates: &mut issue_candidates,
        },
    );

    assert!(inline_comments.is_empty());
    assert_eq!(summary_only_findings.len(), 1);
    assert_eq!(summary_only_findings[0].lane, "source-route-fast");
    assert!(
        summary_only_findings[0]
            .reason
            .contains("src/lib.rs:2 — This is line-valid but must stay candidate-only."),
        "{}",
        summary_only_findings[0].reason
    );
    assert!(
        summary_only_findings[0]
            .evidence
            .starts_with("diff hunk [demotion diagnostic: candidate-only lane demotion"),
        "{}",
        summary_only_findings[0].evidence
    );
}

#[test]
fn lane_output_split_accepts_observations_candidates_and_proof_requests() -> Result<()> {
    let patch = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@
 pub fn active_len(len: usize) -> usize {
+    let ptr = &len as *const usize;
     len
 }
";
    let line_map = right_side_diff_lines(patch);
    let lane = model_lane(
        "tests-oracle",
        "Test oracle review",
        &["tokmd", "ripr"],
        "Check test proof.",
    );
    let json = r#"{
  "summary": "Checked red/green and route proof.",
  "observations": [
    {
      "claim": "The new test needs a witnessed old-main red run.",
      "question": "red-green",
      "kind": "missing-evidence",
      "status": "open",
      "severity": "medium",
      "confidence": "high",
      "evidence": ["PR body claims old code fails"],
      "dedupe_key": "markdown-red-green-witness"
    }
  ],
  "candidate_findings": [
    {
      "severity": "medium",
      "confidence": "medium-high",
      "path": "src/lib.rs",
      "line": 2,
      "body": "[tests-oracle] The changed pointer path needs a test oracle.",
      "evidence": "diff hunk"
    }
  ],
  "failed_objections": [
    {
      "claim": "Box::from(slice) can return None on allocation failure",
      "reason": "false premise: allocation failure does not return None",
      "confidence": "high",
      "kind": "false-premise",
      "evidence": ["Rust allocation semantics"]
    }
  ],
  "proof_requests": [
    {
      "command": "bun test test/js/bun/md/md-edge-cases.test.ts",
      "reason": "Need a focused green witness on HEAD",
      "cost": "focused-test",
      "timeout_sec": 300,
      "required": false
    }
  ]
}"#;
    let output: LaneModelOutput = serde_json::from_str(json)?;
    let mut inline_comments = Vec::new();
    let mut summary_only_findings = Vec::new();
    let mut observations = Vec::new();
    let mut proof_requests = Vec::new();
    let mut issue_candidates = Vec::new();

    apply_model_output(
        &lane,
        output,
        &line_map,
        ModelOutputSinks {
            inline_comments: &mut inline_comments,
            summary_only_findings: &mut summary_only_findings,
            model_observations: &mut observations,
            proof_requests: &mut proof_requests,
            proof_intents: &mut Vec::new(),
            issue_candidates: &mut issue_candidates,
        },
    );

    assert_eq!(inline_comments.len(), 1);
    assert_eq!(inline_comments[0].lane, "tests-oracle");
    assert_eq!(summary_only_findings.len(), 1);
    assert_eq!(observations.len(), 2);
    assert!(observations.iter().any(|observation| {
        observation.kind == "missing-evidence"
            && observation.dedupe_key == "markdown-red-green-witness"
            && observation.source == "model-observation"
    }));
    let rejected_allocation = observations
        .iter()
        .find(|observation| observation.dedupe_key == BOX_FROM_ALLOCATION_FALSE_PREMISE_DEDUPE_KEY)
        .context("allocation objection did not reach the false-premise guard")?;
    assert_eq!(rejected_allocation.kind, "false-premise");
    assert_eq!(rejected_allocation.status, "refuted");
    assert_eq!(rejected_allocation.source, MODEL_FAILED_OBJECTION_SOURCE);
    assert_eq!(proof_requests.len(), 1);
    assert_eq!(proof_requests[0].schema, "ub-review.proof_request.v1");
    assert_eq!(proof_requests[0].status, "requested");
    assert_eq!(
        proof_requests[0].requested_by,
        vec!["tests-oracle".to_owned()]
    );

    let temp = tempfile::tempdir()?;
    write_proof_request_artifacts(
        temp.path(),
        &test_diff(),
        &Profile::default(),
        &proof_requests,
        &[] as &[ProofReceipt],
        &[],
    )?;
    let proof_json: Vec<super::ProofRequest> =
        serde_json::from_slice(&fs::read(temp.path().join("review/proof_requests.json"))?)?;
    let proof_groups: Vec<ProofRequestGroup> = serde_json::from_slice(&fs::read(
        temp.path().join("review/proof_request_groups.json"),
    )?)?;
    let proof_request_file: serde_json::Value = serde_json::from_slice(&fs::read(
        temp.path()
            .join("proof_requests")
            .join(format!("{}.json", proof_requests[0].id)),
    )?)?;
    let proof_plan = fs::read_to_string(temp.path().join("review/proof_plan.md"))?;
    let proof_ndjson = fs::read_to_string(temp.path().join("proof_requests.ndjson"))?;
    assert_eq!(proof_json.len(), 1);
    assert_eq!(proof_request_file, serde_json::to_value(&proof_json[0])?);
    assert_eq!(proof_groups.len(), 1);
    assert_eq!(proof_groups[0].duplicate_count, 1);
    assert!(proof_plan.contains("## Focused proof plan"));
    assert!(proof_plan.contains("mode=`red-green`"));
    assert!(proof_plan.contains("base+tests=`cwd=target/ub-review/proof-worktrees/base-plus-tests USE_SYSTEM_BUN=1 bun test test/js/bun/md/md-edge-cases.test.ts`"));
    assert!(proof_ndjson.contains("bun test test/js/bun/md/md-edge-cases.test.ts"));
    Ok(())
}

#[test]
fn proof_intent_validation_rejects_unsafe_targets_and_clamps_value() -> Result<()> {
    let lane = model_lane(
        "tests-oracle",
        "Test oracle review",
        &["ripr"],
        "Request focused proof.",
    );
    let json = r#"{
      "proof_intents": [
        {
          "claim_id": "claim-bad",
          "question": "does traversal execute?",
          "expected_answer_shape": "the target is rejected",
          "proof_kind": "focused-test",
          "target": "../escape",
          "estimated_value": "urgent"
        },
        {
          "claim_id": "claim-good",
          "question": "does the parser test pass?",
          "expected_answer_shape": "focused pass or failure",
          "proof_kind": "focused-test",
          "target": "parser::list_item",
          "estimated_value": "urgent"
        }
      ]
    }"#;
    let parse_path = Path::new("target/ub-review/review/model/tests-oracle/content.json");
    let (output, degraded) = crate::parse_lane_model_output_or_degrade(json, parse_path)?;
    anyhow::ensure!(!degraded);

    let mut inline_comments = Vec::new();
    let mut summary_only_findings = Vec::new();
    let mut observations = Vec::new();
    let mut proof_requests = Vec::new();
    let mut proof_intents = Vec::new();
    let mut issue_candidates = Vec::new();
    apply_model_output(
        &lane,
        output,
        &BTreeSet::new(),
        ModelOutputSinks {
            inline_comments: &mut inline_comments,
            summary_only_findings: &mut summary_only_findings,
            model_observations: &mut observations,
            proof_requests: &mut proof_requests,
            proof_intents: &mut proof_intents,
            issue_candidates: &mut issue_candidates,
        },
    );
    anyhow::ensure!(proof_intents.len() == 1);
    anyhow::ensure!(proof_intents[0].target == "parser::list_item");
    anyhow::ensure!(proof_intents[0].estimated_value == "medium");
    anyhow::ensure!(observations.iter().any(|observation| {
        observation.question == "proof-intent-validation"
            && observation.kind == "missing-evidence"
            && observation
                .evidence
                .iter()
                .any(|item| item.contains("../escape"))
    }));
    Ok(())
}

#[test]
fn lane_output_split_accepts_scalar_evidence_strings() -> Result<()> {
    let lane = model_lane(
        "source-route",
        "Source route review",
        &["tokmd", "ast-grep"],
        "Check public API route proof.",
    );
    let json = r#"{
  "observations": [
    {
      "claim": "FileHandle.write route still needs proof.",
      "kind": "source-route-gap",
      "status": "open",
      "evidence": "route excerpt was scalar text"
    }
  ],
  "failed_objections": [
    {
      "claim": "writev uses the patched scalar branch",
      "reason": "sibling route still calls a separate helper",
      "evidence": "sibling-path scan was scalar text"
    }
  ]
}"#;
    let output: LaneModelOutput = serde_json::from_str(json)?;
    assert!(output.degraded);
    assert_eq!(
        output.observations[0].evidence,
        vec!["route excerpt was scalar text".to_owned()]
    );
    assert_eq!(
        output.failed_objections[0].evidence,
        vec!["sibling-path scan was scalar text".to_owned()]
    );

    let mut inline_comments = Vec::new();
    let mut summary_only_findings = Vec::new();
    let mut observations = Vec::new();
    let mut proof_requests = Vec::new();
    let mut issue_candidates = Vec::new();
    apply_model_output(
        &lane,
        output,
        &BTreeSet::new(),
        ModelOutputSinks {
            inline_comments: &mut inline_comments,
            summary_only_findings: &mut summary_only_findings,
            model_observations: &mut observations,
            proof_requests: &mut proof_requests,
            proof_intents: &mut Vec::new(),
            issue_candidates: &mut issue_candidates,
        },
    );

    assert_eq!(observations.len(), 2);
    assert!(observations.iter().any(|observation| {
        observation.source == "model-observation"
            && observation.evidence == vec!["route excerpt was scalar text".to_owned()]
    }));
    assert!(observations.iter().any(|observation| {
        observation.source == "model-failed-objection"
            && observation.evidence == vec!["sibling-path scan was scalar text".to_owned()]
    }));
    Ok(())
}

#[test]
fn lane_output_split_degrades_scalar_sequence_fields() -> Result<()> {
    let lane = model_lane(
        "tests-oracle",
        "Test oracle review",
        &["tokmd", "ripr"],
        "Check test proof.",
    );
    let json = r#"{
  "observations": "The added regression test still needs base+tests red/green proof.",
  "candidate_findings": "Malformed inline finding text should not erase the whole lane."
}"#;
    let (output, degraded) = crate::parse_lane_model_output_or_degrade(
        json,
        Path::new("target/ub-review/review/model/tests-oracle/content.json"),
    )?;
    assert!(degraded);
    assert!(output.degraded);
    assert!(output.candidate_findings.is_empty());
    assert_eq!(output.observations.len(), 2);

    let mut inline_comments = Vec::new();
    let mut summary_only_findings = Vec::new();
    let mut observations = Vec::new();
    let mut proof_requests = Vec::new();
    let mut issue_candidates = Vec::new();
    apply_model_output(
        &lane,
        output,
        &BTreeSet::new(),
        ModelOutputSinks {
            inline_comments: &mut inline_comments,
            summary_only_findings: &mut summary_only_findings,
            model_observations: &mut observations,
            proof_requests: &mut proof_requests,
            proof_intents: &mut Vec::new(),
            issue_candidates: &mut issue_candidates,
        },
    );

    assert!(inline_comments.is_empty());
    assert!(summary_only_findings.is_empty());
    assert_eq!(observations.len(), 2);
    assert!(observations.iter().any(|observation| {
        observation.source == "model-observation"
            && observation.kind == "missing-evidence"
            && observation.question == "lane-output-shape"
            && observation.dedupe_key == "lane-output-shape-observations"
            && observation.claim.contains("base+tests red/green proof")
    }));
    assert!(observations.iter().any(|observation| {
        observation.source == "model-observation"
            && observation.kind == "missing-evidence"
            && observation.dedupe_key == "lane-output-shape-candidate_findings"
            && observation
                .evidence
                .iter()
                .any(|item| item.contains("Malformed inline finding text"))
    }));
    Ok(())
}

#[test]
fn lane_output_split_degrades_contentful_malformed_output() -> Result<()> {
    let raw = "args.buffer = StringOrBuffer::EncodedSlice(ZigStringSlice::init_owned(owned)); runs synchronously pre-schedule";
    let parse_path = Path::new("target/ub-review/review/model/ub-worker-handoff/content.json");

    let (output, degraded) = crate::parse_lane_model_output_or_degrade(raw, parse_path)?;

    assert!(degraded);
    assert!(output.degraded);
    assert!(output.inline_comments.is_empty());
    assert!(output.candidate_findings.is_empty());
    assert!(output.summary_only_findings.is_empty());
    assert_eq!(output.observations.len(), 1);
    assert_eq!(
        output.observations[0].question.as_deref(),
        Some("lane-output-shape")
    );
    assert_eq!(
        output.observations[0].kind.as_deref(),
        Some("missing-evidence")
    );
    assert!(output.observations[0].claim.contains("EncodedSlice"));
    assert!(
        output.observations[0]
            .evidence
            .iter()
            .any(|item| item.contains("content.json"))
    );
    Ok(())
}

#[test]
fn lane_output_split_degrades_contentful_schema_wrong_json() -> Result<()> {
    let raw = r#"{"findings":"EncodedSlice route excerpt survived as text"}"#;
    let parse_path = Path::new("target/ub-review/review/model/ub-worker-handoff/content.json");

    let (output, degraded) = crate::parse_lane_model_output_or_degrade(raw, parse_path)?;

    assert!(degraded);
    assert!(output.degraded);
    assert!(output.inline_comments.is_empty());
    assert!(output.candidate_findings.is_empty());
    assert!(output.summary_only_findings.is_empty());
    assert_eq!(output.observations.len(), 1);
    assert!(
        output.observations[0]
            .claim
            .contains("EncodedSlice route excerpt")
    );
    assert!(
        output.observations[0]
            .evidence
            .iter()
            .any(|item| item.contains("recognized lane evidence"))
    );
    Ok(())
}

#[test]
fn lane_output_split_rejects_empty_unusable_output() -> Result<()> {
    let parse_path = Path::new("target/ub-review/review/model/ub-active-view/content.json");

    for raw in ["{}", r#"{"observations": ""}"#] {
        let err = crate::parse_lane_model_output_or_degrade(raw, parse_path)
            .err()
            .ok_or_else(|| anyhow::anyhow!("empty lane output unexpectedly parsed"))?;
        assert_eq!(crate::classify_model_error(&err), "invalid_json");
        assert!(format!("{err:#}").contains("empty or unusable"));
    }
    Ok(())
}
#[test]
fn degraded_model_lane_is_attempted_but_not_missing_evidence() {
    let mut degraded = model_lane_receipt("ub-worker-handoff", "degraded");
    degraded.reason = "contentful lane output was preserved as degraded evidence".to_owned();

    assert!(crate::model_call_attempted_status("degraded"));
    assert!(!crate::is_model_receipt_evidence_issue(&degraded));
}

/// A finding that is admissible in every way except length must not vanish.
/// GitHub renders a line comment in a narrow gutter next to one source line;
/// a wall of model prose there is what a junior reviewer posts. The guard
/// demotes it to a summary-only finding carrying its own text and the anchor
/// it lost, so the reviewer still reads the content.
#[test]
fn inline_guard_demotes_overlong_comment_to_summary_only() -> Result<()> {
    let patch = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@
 pub fn active_len(len: usize) -> usize {
+    let ptr = &len as *const usize;
     len
 }
";
    let line_map = right_side_diff_lines(patch);
    let lane = default_lanes()
        .into_iter()
        .find(|lane| lane.id == "tests")
        .ok_or_else(|| anyhow::anyhow!("tests lane missing"))?;

    // Just inside the wall: still a line comment.
    let at_limit = "x".repeat(crate::INLINE_COMMENT_MAX_REVIEWER_CHARS);
    let accepted = validate_inline_candidate(
        &lane,
        ModelCandidateComment {
            severity: "medium".to_owned(),
            confidence: "medium-high".to_owned(),
            path: "src/lib.rs".to_owned(),
            line: 2,
            body: at_limit.clone(),
            evidence: "diff hunk".to_owned(),
            suggestion: None,
        },
        &line_map,
    )
    .map_err(|finding| anyhow::anyhow!("unexpected rejection: {}", finding.reason))?;
    assert_eq!(accepted.body, format!("[tests] {at_limit}"));

    // One reviewer-facing character past the wall: no longer a line comment.
    let essay = format!(
        "The raw pointer taken here outlives the borrow. {}",
        "y".repeat(crate::INLINE_COMMENT_MAX_REVIEWER_CHARS)
    );
    let demoted = validate_inline_candidate(
        &lane,
        ModelCandidateComment {
            severity: "high".to_owned(),
            confidence: "high".to_owned(),
            path: "src/lib.rs".to_owned(),
            line: 2,
            body: essay.clone(),
            evidence: "diff hunk".to_owned(),
            suggestion: None,
        },
        &line_map,
    )
    .err()
    .ok_or_else(|| anyhow::anyhow!("overlong candidate must not become a line comment"))?;

    // Demoted, not dropped: severity, evidence, and the claim survive, and the
    // reviewer still learns where the claim points.
    assert_eq!(demoted.severity, "high");
    assert_eq!(demoted.confidence, "high");
    assert_eq!(demoted.evidence, "diff hunk");
    assert!(
        demoted
            .reason
            .starts_with("The raw pointer taken here outlives the borrow."),
        "demoted finding must carry the model's own text: {}",
        demoted.reason
    );
    assert!(
        demoted.reason.contains("(src/lib.rs:2)"),
        "demoted finding must keep the anchor it lost: {}",
        demoted.reason
    );
    // It must reach the reviewer, not be filed as an artifact-only guard receipt.
    assert!(
        !crate::is_pr_body_artifact_only_finding(&demoted),
        "a demoted finding is reviewer-facing content, not guard machinery: {}",
        demoted.reason
    );
    Ok(())
}

/// Lane identity is artifact provenance (docs/REVIEW_BODY_CONTRACT.md), not
/// something a PR author should read on their source line. The stored comment
/// keeps `[lane]`; the GitHub payload does not.
#[test]
fn github_payload_strips_lane_identity_that_artifacts_keep() -> Result<()> {
    let args = test_run_args(Path::new("target/ub-review").to_path_buf());
    let plan = test_plan(Vec::new());
    let diff = test_diff();
    let model_lanes = vec![model_lane_receipt("opposition", "ok")];
    let inline = ReviewInlineComment {
        lane: "opposition".to_owned(),
        severity: "high".to_owned(),
        confidence: "high".to_owned(),
        path: "src/lib.rs".to_owned(),
        line: 2,
        side: "RIGHT".to_owned(),
        body: "[opposition] The raw pointer outlives the borrow it was taken from.".to_owned(),
        evidence: "diff hunk".to_owned(),
        suggestion: None,
    };

    let surface = compile_review_surface(ReviewCompilerInput {
        shared_context_id: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        review_body_policy: &ReviewBodyPolicy::default(),
        run_pass: crate::RunPass::Manual,
        post_review_on: &[],
        args: &args,
        plan: &plan,
        diff: &diff,
        model_lanes: &model_lanes,
        missing_or_failed_sensor_evidence: &[],
        missing_or_failed_model_evidence: &[],
        inline_comments: std::slice::from_ref(&inline),
        summary_only_findings: &[],
        observations: &[],
        proof_receipts: &[],
        final_follow_up_tasks: 0,
        suggested_issues: &[],
        reporter_distillation: None,
    })?;

    // The artifact keeps lane provenance: `review/github-review.json` and the
    // artifact body are both read by the packet-contract checks.
    let stored = surface
        .github_review
        .comments
        .first()
        .ok_or_else(|| anyhow::anyhow!("inline candidate missing from github payload"))?;
    assert!(
        stored.body.starts_with("[opposition]"),
        "the stored payload must retain lane provenance: {}",
        stored.body
    );
    assert!(
        surface.artifact_body.contains("[opposition]"),
        "the artifact body must retain lane provenance: {}",
        surface.artifact_body
    );

    // What GitHub actually receives carries no lane identity.
    let payload = crate::github_review_post_payload(&surface.github_review)?;
    let posted = payload
        .comments
        .first()
        .ok_or_else(|| anyhow::anyhow!("inline candidate missing from post payload"))?;
    assert_eq!(
        posted.body, "The raw pointer outlives the borrow it was taken from.",
        "GitHub must receive the reviewer sentence with no lane identity"
    );
    assert_eq!(posted.path, "src/lib.rs");
    assert_eq!(posted.line, 2);
    Ok(())
}

/// The two length walls a finding crosses on its way to the reviewer, pinned
/// over the real input matrix:
///
/// 1. `INLINE_COMMENT_MAX_REVIEWER_CHARS` decides line comment vs. demotion.
/// 2. `DEMOTED_SUMMARY_MAX_CHARS` decides whether the demoted text is carried
///    whole or truncated, and the demoted `reason` always ends in the
///    `(path:line)` anchor the finding lost when it left the source line.
///
/// Both walls measure reviewer-facing text, so the `[lane]` prefix the guard
/// adds must not shift either boundary.
#[test]
fn inline_length_walls_demote_then_truncate_and_keep_the_anchor() -> Result<()> {
    let patch = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@
 pub fn active_len(len: usize) -> usize {
+    let ptr = &len as *const usize;
     len
 }
";
    let line_map = right_side_diff_lines(patch);
    let lane = default_lanes()
        .into_iter()
        .find(|lane| lane.id == "tests")
        .ok_or_else(|| anyhow::anyhow!("tests lane missing"))?;

    let inline_wall = crate::INLINE_COMMENT_MAX_REVIEWER_CHARS;
    let summary_wall = crate::DEMOTED_SUMMARY_MAX_CHARS;
    assert_eq!(
        inline_wall, 400,
        "inline wall moved without a contract update"
    );
    assert_eq!(
        summary_wall, 1_200,
        "demoted-summary wall moved without a contract update"
    );

    // (reviewer-facing length, stays a line comment, demoted text is truncated)
    let cases = [
        (1_usize, true, false),
        (inline_wall - 1, true, false),
        (inline_wall, true, false),
        (inline_wall + 1, false, false),
        (summary_wall - 1, false, false),
        (summary_wall, false, false),
        (summary_wall + 1, false, true),
        (summary_wall * 4, false, true),
    ];

    for (len, stays_inline, truncated) in cases {
        let body = "x".repeat(len);
        let outcome = validate_inline_candidate(
            &lane,
            ModelCandidateComment {
                severity: "high".to_owned(),
                confidence: "high".to_owned(),
                path: "src/lib.rs".to_owned(),
                line: 2,
                body: body.clone(),
                evidence: "diff hunk".to_owned(),
                suggestion: None,
            },
            &line_map,
        );

        assert_eq!(
            matches!(&outcome, Err(SummaryOnlyFinding { .. })),
            !stays_inline,
            "len {len}: the guard must choose between a line comment and the summary-only error variant on reviewer-facing length alone"
        );

        match (outcome, stays_inline) {
            (Ok(comment), true) => {
                // The stored body carries lane provenance on top of the
                // reviewer's budget, which is why the wall cannot be measured
                // against it.
                assert_eq!(comment.body, format!("[tests] {body}"));
                assert!(
                    comment.body.chars().count() > inline_wall || len < inline_wall,
                    "lane prefix must sit outside the reviewer budget"
                );
            }
            (Err(demoted), false) => {
                assert!(
                    !demoted.reason.starts_with("inline guard rejected"),
                    "len {len}: an over-long but otherwise admissible finding must be demoted with its own text, not a guard receipt: {}",
                    demoted.reason
                );
                assert_eq!(demoted.lane, "tests", "len {len}");
                assert_eq!(demoted.severity, "high", "len {len}");
                assert_eq!(demoted.confidence, "high", "len {len}");
                assert_eq!(demoted.evidence, "diff hunk", "len {len}");

                // Spelled out independently of the production helpers, so this
                // stays a real oracle rather than a restatement of the code.
                let expected_text = if truncated {
                    let clipped = format!("{}...", "x".repeat(summary_wall - 3));
                    assert_eq!(
                        clipped.chars().count(),
                        summary_wall,
                        "len {len}: clipped text must land exactly on the summary wall"
                    );
                    assert_eq!(
                        clipped,
                        crate::truncate_chars(&body, summary_wall),
                        "len {len}: clipping must not disagree with truncate_chars"
                    );
                    clipped
                } else {
                    body.clone()
                };
                // Pin the whole rendering, not just its parts: the demoted
                // reason is `<text> (<path>:<line>)`, with the anchor last so
                // the reviewer reads the claim before the coordinates.
                assert_eq!(
                    demoted.reason,
                    format!("{expected_text} (src/lib.rs:2)"),
                    "len {len}: demoted reason rendering drifted"
                );
            }
            (Ok(comment), false) => {
                anyhow::bail!(
                    "len {len}: expected demotion, got a line comment of {} chars",
                    comment.body.chars().count()
                );
            }
            (Err(demoted), true) => {
                anyhow::bail!(
                    "len {len}: expected a line comment, got: {}",
                    demoted.reason
                );
            }
        }
    }
    Ok(())
}

// Independent controls for the leading-b repository path defect.
#[cfg(test)]
mod independent_leading_b_path_controls {
    use crate::*;

    fn patch(path: &str) -> String {
        format!(
            "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1,2 @@\n fn load() {{\n+    consume(ptr);\n"
        )
    }

    #[test]
    fn independent_path_controls_diff_prefix_removed_once_and_real_b_preserved() {
        for path in ["module.rs", "b/module.rs", "b/b/module.rs"] {
            let lines = right_side_diff_line_text(&patch(path));
            assert_eq!(lines.len(), 2, "the fixture must contain two RIGHT lines");
            assert_eq!(
                lines.get(&(path.to_owned(), 2)).map(String::as_str),
                Some("    consume(ptr);"),
                "the diff's b/ transport prefix must be removed exactly once: {path}"
            );
        }
    }

    #[test]
    fn independent_path_controls_post_rejects_shorter_alias_with_nonempty_positive_control()
    -> Result<()> {
        for (real, alias) in [
            ("b/module.rs", "module.rs"),
            ("b/b/module.rs", "b/module.rs"),
        ] {
            let temp = tempfile::tempdir()?;
            let diff_patch = temp.path().join("diff.patch");
            fs::write(&diff_patch, patch(real))?;
            let args = PostArgs {
                review_json: temp.path().join("review/github-review.json"),
                diff_patch: Some(diff_patch),
                out: temp.path().join("post"),
                github_token: None,
                repo: None,
                pull_number: None,
                github_api_url: "https://api.github.invalid".to_owned(),
                fail_on_post_error: true,
            };
            let mut review = GitHubReview {
                event: "COMMENT".to_owned(),
                body: "The pointer consumption requires a validity guard.".to_owned(),
                comments: vec![GitHubReviewComment {
                    path: real.to_owned(),
                    line: 2,
                    side: "RIGHT".to_owned(),
                    body: "[tests] Guard pointer validity before consuming it.".to_owned(),
                    suggestion: Some("    consume_checked(ptr)?;".to_owned()),
                }],
            };
            assert_eq!(review.comments.len(), 1);
            validate_github_review_payload_for_post(&args, &review)?;
            // Keep the already validated body, line, side and suggestion;
            // only its path changes for the nonempty negative control.
            review
                .comments
                .first_mut()
                .context("positive control comment missing")?
                .path = alias.to_owned();
            assert_eq!(
                review.comments.len(),
                1,
                "negative control must remain nonempty"
            );
            let error = validate_github_review_payload_for_post(&args, &review)
                .err()
                .ok_or_else(|| {
                    anyhow::anyhow!("wrong alias {alias} passed for diff path {real}")
                })?;
            assert!(
                error
                    .to_string()
                    .contains("not a valid RIGHT-side diff line"),
                "alias must fail for its anchor, after payload validation: {error:#}"
            );
        }
        Ok(())
    }
}
