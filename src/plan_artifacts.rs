//! Plan artifact writers and resolved profile artifact construction
//! (cleanup train step 59, pure code motion).

use crate::*;

// Markdown must keep a single row and code span per file. Its display
// spelling is not a path for tools or for the trusted-diff reader.
fn display_path(path: &str) -> std::borrow::Cow<'_, str> {
    if path.contains(['`', '\u{2028}', '\u{2029}']) || path.chars().any(char::is_control) {
        format!("{path:?}").replace('`', "\\x60").into()
    } else {
        path.into()
    }
}

impl DiffContext {
    pub(crate) fn append_markdown_paths(&self, text: &mut String) {
        for path in &self.changed_files {
            text.push_str("- `");
            text.push_str(&display_path(path));
            text.push_str("`\n");
        }
    }

    fn changed_files_text(&self) -> String {
        let mut text = String::new();
        for path in &self.changed_files {
            if !text.is_empty() {
                text.push('\n');
            }
            // Keep representable paths literal for machine readers. A
            // filename containing a line break must not inject another row.
            if path.contains(['\r', '\n']) {
                text.push_str(&display_path(path));
            } else {
                text.push_str(path);
            }
        }
        text
    }
}

pub(crate) fn prepare_plan(
    args: &ReviewArgs,
    allow_heavy: bool,
    selectors: &SelectorArgs,
) -> Result<(Config, DiffContext, BoxState, Plan, RevisionAdmission)> {
    validate_selector_syntax(selectors)?;
    // Trusted admission must validate the clean base root and explicit diff
    // objects before any repository config is read. A dirty or mismatched
    // root must not get an opportunity to influence configuration parsing.
    let trusted_admission = trusted_diff_inputs(args)?
        .map(|inputs| admit_trusted_diff(&args.root, &inputs))
        .transpose()?;
    let config = Config::load_requested(
        args.config.as_deref(),
        runtime_profile_override(args.profile.as_ref(), args.runtime_profile.as_ref()),
    )?;
    // Do not lose already-known policy errors when ordinary plan construction
    // fails later. Trusted admission and config read/parse retain their earlier
    // ordering, and the original planning error remains in the error chain.
    let prepared: Result<_> = (|| {
        let profile = config.selected_profile()?;
        let box_state = BoxState::detect()?;
        let trusted_verifier = trusted_admission.as_ref().map(|(_, _, presence)| *presence);
        let (diff, revision) = if let Some((diff, revision, _)) = trusted_admission {
            (diff, revision)
        } else {
            let diff = DiffContext::from_git(&args.root, &args.base, &args.head)?;
            // A1.2 (#949): admit the exact reviewed revision next to the diff so the
            // digests bind to the same changed-file set and patch. Ambiguity here is
            // an explicit evidence failure, never a relabeled identity. Hosted
            // non-PR events render the workflow expression as an empty string, which
            // means "no metadata" exactly like an unset variable.
            let pr_head_sha = args
                .pr_head_sha
                .as_deref()
                .map(str::trim)
                .filter(|sha| !sha.is_empty());
            let revision = admit_revision(
                &args.root,
                &args.base,
                &args.head,
                pr_head_sha,
                &diff.changed_files,
                &diff.patch,
            )?;
            (diff, revision)
        };
        revision.validate()?;
        let mut plan = build_plan(&config, profile, &box_state, &diff, &args.root, allow_heavy);
        apply_plan_selectors(&mut plan, selectors)?;
        apply_repository_verifier_default(&mut plan, &config, selectors, || {
            if let Some(presence) = trusted_verifier {
                return Ok(presence);
            }
            reviewed_verifier_presence(&revision.reviewed_commit_oid, |query| {
                git_text(&args.root, &query)
            })
        })?;
        Ok((diff, box_state, plan, revision))
    })();
    let (diff, box_state, plan, revision) = prepared.map_err(|error| {
        if let Some(diagnostic) =
            crate::preflight_diagnostics::config_diagnostic(&config, args.config.as_deref())
        {
            error.context(diagnostic)
        } else {
            error
        }
    })?;
    Ok((config, diff, box_state, plan, revision))
}

pub(crate) const VERIFIER_INDETERMINATE_REASON: &str = "repository verifier availability is indeterminate: the reviewed verifier is not a regular file or its path crosses a tracked link";

/// An explicitly configured or selected verifier owns its normal execution
/// result, including a missing-script failure. Only infer applicability for
/// the built-in default in generic gh-runner repositories.
fn apply_repository_verifier_default(
    plan: &mut Plan,
    config: &Config,
    selectors: &SelectorArgs,
    lookup: impl FnOnce() -> Result<VerifierPresence>,
) -> Result<()> {
    if plan.profile_name != "gh-runner" || !selector_values_or_empty(&selectors.tools).is_empty() {
        return Ok(());
    }
    if let Some(tool) = config.tools.get("artifact-verifier")
        && !tool.provided.table
        && let Some(sensor) = plan
            .sensors
            .iter_mut()
            .find(|sensor| sensor.id == "artifact-verifier")
    {
        sensor.reason = match lookup()? {
            VerifierPresence::Present => return Ok(()),
            VerifierPresence::Absent => format!(
                "repository verifier {BUN_ARTIFACT_VERIFIER} is absent from the reviewed tree"
            ),
            VerifierPresence::Indeterminate => VERIFIER_INDETERMINATE_REASON.to_owned(),
        };
        sensor.run = false;
    }
    Ok(())
}

pub(crate) fn trusted_diff_inputs(args: &ReviewArgs) -> Result<Option<TrustedDiffInputs>> {
    match (
        &args.trusted_base_tree,
        &args.trusted_head_sha,
        &args.trusted_changed_files,
        &args.trusted_diff_patch,
    ) {
        (None, None, None, None) => Ok(None),
        (Some(base_tree), Some(head_sha), Some(changed_files), Some(diff_patch)) => {
            Ok(Some(TrustedDiffInputs {
                base_tree: base_tree.clone(),
                head_sha: head_sha.clone(),
                changed_files: changed_files.clone(),
                diff_patch: diff_patch.clone(),
                pr_head_sha: args.pr_head_sha.clone(),
            }))
        }
        _ => bail!(
            "trusted-base diff admission requires --trusted-base-tree, --trusted-head-sha, --trusted-changed-files, and --trusted-diff-patch together"
        ),
    }
}

pub(crate) fn write_plan_artifacts(
    out: &Path,
    config: &Config,
    diff: &DiffContext,
    box_state: &BoxState,
    plan: &Plan,
    revision: Option<&RevisionAdmission>,
    selectors: PlanArtifactSelectors<'_>,
) -> Result<()> {
    fs::create_dir_all(out.join("input"))?;
    let profile = config.selected_profile()?;
    fs::write(out.join("plan.json"), serde_json::to_vec_pretty(plan)?)?;
    fs::write(
        out.join("effective-config.json"),
        serde_json::to_vec_pretty(config)?,
    )?;
    fs::write(
        out.join("resolved-profile.json"),
        serde_json::to_vec_pretty(&resolved_profile_artifact(config, profile))?,
    )?;
    fs::write(
        out.join("resolved-plan.json"),
        serde_json::to_vec_pretty(&resolved_plan_artifact(
            config,
            profile,
            diff,
            plan,
            selectors.run_args,
            selectors.selectors,
        ))?,
    )?;
    write_resolved_tools_artifacts(out, config, profile, plan)?;
    fs::write(
        out.join("box-state.json"),
        serde_json::to_vec_pretty(box_state)?,
    )?;
    fs::write(
        out.join("input/diff-context.json"),
        serde_json::to_vec_pretty(diff)?,
    )?;
    if let Some(admission) = revision {
        fs::write(
            out.join("input/revision-admission.json"),
            serde_json::to_vec_pretty(admission)?,
        )?;
    }
    fs::write(
        out.join("input/changed-files.txt"),
        diff.changed_files_text(),
    )?;
    fs::write(out.join("input/diff.patch"), &diff.patch)?;
    fs::write(out.join("input/pr.md"), render_pr_packet(diff))?;
    fs::write(out.join("input/claims.md"), render_claim_prompt(diff))?;
    Ok(())
}

pub(crate) struct PlanArtifactSelectors<'a> {
    pub(crate) run_args: Option<&'a RunArgs>,
    pub(crate) selectors: &'a SelectorArgs,
}

pub(crate) fn resolved_profile_artifact(config: &Config, profile: &Profile) -> serde_json::Value {
    serde_json::json!({
        "schema": RESOLVED_PROFILE_SCHEMA,
        "selected_profile": &profile.name,
        "selected_review_profile": &config.review_profile,
        "selected_runtime_profile": &profile.name,
        "repo": &config.repo,
        "review": &config.review,
        "review_body": &config.review_body,
        "gate": &config.gate,
        "proof": &config.proof,
        "review_profile": {
            "name": &config.review_profile,
            "repo_kind": &config.repo.kind,
            "default_lanes_enabled": config.review.enable_default_lanes,
            "posting_engine": &config.review.posting_engine,
        },
        "profile": profile,
        "tools": &config.tools,
    })
}

/// One entry from a bucket in `repair-queue.json` (schema_version `"0.1"`).
///
/// Validated against real `unsafe-review 0.3.4` output. The repair queue
/// classifies each card into one of several buckets (`repairable_by_guard`,
/// `requires_witness_receipt`, `requires_human_review`, …) with per-entry
/// fields for routing and missing-evidence description.
///
/// **Honest capability assessment**: the repair queue provides guidance — it
/// names the missing evidence and classifies the repair class — but does NOT
/// supply a concrete replacement text that could power a one-click GitHub
/// suggestion block. Fields like `operation` (the unsafe expression as-is),
/// `missing_evidence` (why it lacks a guard), and `do_not_do` (negative
/// constraints) are present; a `replacement` / `new_text` / `suggestion_text`
/// field is absent. Suggestion blocks therefore cannot be emitted from this
/// source without fabricating edits. See the narrow follow-up issue:
/// "repair-queue should emit applicable edits for suggestion blocks".
///
/// That assessment is for observed `repair-queue/0.1` output. The optional
/// fields below are forward-compatible producer fields and are used only when
/// the tool supplies concrete replacement text.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct RepairQueueEntry {
    pub(crate) card_id: String,
    /// Opaque unsafe-review operation family.  Repair joins are keyed by both
    /// card ID and family so a reused card ID cannot borrow another family's
    /// guidance.
    pub(crate) operation_family: String,
    /// Bucket reason explains why this entry landed in its bucket.
    #[serde(default)]
    pub(crate) bucket_reason: Option<String>,
    /// The unsafe operation text (read-only context; not a replacement).
    #[serde(default)]
    pub(crate) operation: Option<String>,
    /// Missing evidence items (prose guidance; not a diff suggestion).
    #[serde(default)]
    pub(crate) missing_evidence: Vec<String>,
    /// Future producer fields for a concrete replacement. Current
    /// unsafe-review 0.3.4 output does not emit these.
    #[serde(default)]
    pub(crate) replacement: Option<String>,
    #[serde(default)]
    pub(crate) replacement_text: Option<String>,
    #[serde(default)]
    pub(crate) new_text: Option<String>,
    #[serde(default)]
    pub(crate) suggestion_text: Option<String>,
    #[serde(default)]
    pub(crate) applicable_edit: Option<RepairQueueApplicableEdit>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct RepairQueueApplicableEdit {
    #[serde(default)]
    replacement: Option<String>,
    #[serde(default)]
    replacement_text: Option<String>,
    #[serde(default)]
    new_text: Option<String>,
    #[serde(default)]
    suggestion_text: Option<String>,
}

impl RepairQueueApplicableEdit {
    pub(crate) fn suggestion(&self) -> Option<String> {
        [
            self.suggestion_text.as_deref(),
            self.replacement_text.as_deref(),
            self.new_text.as_deref(),
            self.replacement.as_deref(),
        ]
        .into_iter()
        .find_map(normalize_github_suggestion_text)
    }
}

impl RepairQueueEntry {
    pub(crate) fn suggestion(&self) -> Option<String> {
        [
            self.suggestion_text.as_deref(),
            self.replacement_text.as_deref(),
            self.new_text.as_deref(),
            self.replacement.as_deref(),
        ]
        .into_iter()
        .find_map(normalize_github_suggestion_text)
        .or_else(|| {
            self.applicable_edit
                .as_ref()
                .and_then(|edit| edit.suggestion())
        })
    }
}

/// Top-level shape of `repair-queue.json` (schema_version `"0.1"`).
///
/// Only the `buckets` map is consumed here; all other top-level fields are
/// silently tolerated so forward-compatible additions do not break ingestion.
#[derive(Debug, Deserialize)]
pub(crate) struct RepairQueueFile {
    /// All bucket names map to lists of `RepairQueueEntry`. Known keys:
    /// `repairable_by_guard`, `repairable_by_safety_docs`, `repairable_by_test`,
    /// `requires_witness_receipt`, `requires_human_review`, `do_not_auto_repair`.
    #[serde(default)]
    pub(crate) buckets: std::collections::BTreeMap<String, Vec<RepairQueueEntry>>,
}

#[cfg(test)]
mod tests {
    #[test]
    fn path_lists_preserve_one_item_per_name_and_exact_json() -> anyhow::Result<()> {
        let mut diff = crate::tests::test_diff();
        diff.changed_files = [
            "a.rs",
            "trailing ",
            "new\n- row",
            "carriage\rreturn",
            "tab\tfile",
            "code`span",
        ]
        .map(str::to_owned)
        .to_vec();
        let json = serde_json::to_value(&diff)?;
        assert_eq!(json["changed_files"], serde_json::json!(diff.changed_files));
        assert_eq!(
            diff.changed_files_text(),
            "a.rs\ntrailing \n\"new\\n- row\"\n\"carriage\\rreturn\"\ntab\tfile\ncode`span"
        );
        assert_eq!(super::display_path("plain 雪.rs"), "plain 雪.rs");
        for name in ["a\rb", "a\u{2028}b", "a\u{2029}b", "a\u{0b}b"] {
            let escaped = super::display_path(name);
            assert_ne!(escaped, name);
            assert!(!escaped.contains(['\r', '\u{2028}', '\u{2029}', '\u{0b}']));
        }
        let mut list = String::new();
        diff.append_markdown_paths(&mut list);
        assert_eq!(list.lines().count(), diff.changed_files.len());
        assert!(
            list.lines()
                .all(|line| line.starts_with("- `") && line.matches('`').count() == 2)
        );
        Ok(())
    }

    use super::*;

    #[test]
    fn verifier_defaults_distinguish_absence_from_unknown_and_query_errors() -> Result<()> {
        use crate::tests::{sensor_plan, test_plan};
        let config = Config::default();
        let selectors = SelectorArgs::default();
        let sensor = sensor_plan("artifact-verifier", "python", true);
        let mut plan = test_plan(vec![sensor.clone()]);
        for (presence, expected_run, reason) in [
            (VerifierPresence::Present, true, "test reason"),
            (
                VerifierPresence::Absent,
                false,
                "repository verifier scripts/verify-bun-review-artifacts.py is absent from the reviewed tree",
            ),
            (
                VerifierPresence::Indeterminate,
                false,
                VERIFIER_INDETERMINATE_REASON,
            ),
        ] {
            plan.sensors[0] = sensor.clone();
            apply_repository_verifier_default(&mut plan, &config, &selectors, || Ok(presence))?;
            assert_eq!(plan.sensors[0].run, expected_run, "{presence:?}");
            assert_eq!(plan.sensors[0].reason, reason);
        }
        plan.sensors[0] = sensor;
        let Err(error) = apply_repository_verifier_default(&mut plan, &config, &selectors, || {
            bail!("ls-tree failed")
        }) else {
            bail!("failed git lookup became a verifier decision");
        };
        assert_eq!(error.to_string(), "ls-tree failed");
        assert!(plan.sensors[0].run);
        Ok(())
    }

    #[test]
    fn trusted_diff_inputs_are_absent_or_complete() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut review = crate::tests::test_run_args(temp.path().join("out")).review;
        assert!(trusted_diff_inputs(&review)?.is_none());

        review.trusted_base_tree = Some("a".repeat(40));
        let Err(error) = trusted_diff_inputs(&review) else {
            bail!("partial trusted-diff inputs must fail closed");
        };
        assert!(error.to_string().contains("requires --trusted-base-tree"));

        review.trusted_head_sha = Some("b".repeat(40));
        review.trusted_changed_files = Some(temp.path().join("changed-files.txt"));
        review.trusted_diff_patch = Some(temp.path().join("diff.patch"));
        let inputs = trusted_diff_inputs(&review)?
            .ok_or_else(|| anyhow::anyhow!("complete trusted-diff inputs were not admitted"))?;
        assert_eq!(inputs.base_tree, "a".repeat(40));
        assert_eq!(inputs.head_sha, "b".repeat(40));
        Ok(())
    }
}
