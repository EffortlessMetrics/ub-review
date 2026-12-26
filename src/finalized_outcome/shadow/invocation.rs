//! Capture effective review and posting intent before any lane or sensor runs.
//! The late projections describe what happened. They cannot select the policy.
use anyhow::{Result, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Config, ReviewModePreset, RunArgs};

const SCHEMA: &str = "ub-review.run_policy.v1";

// Field order is lexical so the compact encoding agrees with the independent
// reader's sorted-key encoding. Every value is drawn from a closed vocabulary.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunPolicy {
    mode: String,
    model_mode: String,
    posting: String,
    review_forward: bool,
    review_mode: Option<String>,
    schema: String,
}

impl RunPolicy {
    pub(crate) fn admitted(args: &RunArgs, config: &Config) -> Self {
        Self {
            mode: args.mode.key().to_owned(),
            model_mode: args.model_mode.key().to_owned(),
            posting: args.posting.key().to_owned(),
            review_forward: config.gate.review_forward,
            review_mode: args.review_mode.map(|mode| mode.key().to_owned()),
            schema: SCHEMA.to_owned(),
        }
    }

    pub(crate) fn digest(&self) -> Result<String> {
        super::digest(self)
    }

    pub(super) fn verified_digest(&self, metrics: &Value, config: &Value) -> Result<String> {
        // read_projection checked the three closed vocabularies. Reconstruct
        // the full declaration to include the schema and effective gate knob.
        let projected = json!({
            "schema": SCHEMA,
            "mode": metrics["mode"],
            "model_mode": metrics["model_mode"],
            "posting": metrics["posting"],
            "review_forward": config["gate"]["review_forward"],
            "review_mode": self.review_mode,
        });
        ensure!(json!(self) == projected, "run policy mismatch");
        if let Some(name) = &self.review_mode {
            let preset = ReviewModePreset::from_str(name, false)
                .map_err(|_| anyhow::anyhow!("unknown review preset"))?;
            let selected = preset.resolve();
            ensure!(
                (self.mode.as_str(), self.review_forward)
                    == (selected.mode.key(), selected.review_forward),
                "inconsistent review preset"
            );
        }
        self.digest()
    }
}

pub(super) fn read_plan(raw: &[u8]) -> Result<(Value, Option<RunPolicy>)> {
    let plan = crate::receipt_json::decode(raw)?;
    ensure!(plan.is_object(), "invalid plan");
    let Some(value) = plan.get("run_policy") else {
        return Ok((plan, None));
    };
    // Require the named object, including the nullable preset field.
    let run_policy: RunPolicy = serde_json::from_value(value.clone())?;
    ensure!(
        *value == json!(run_policy),
        "invalid run policy declaration"
    );
    Ok((plan, Some(run_policy)))
}

pub(super) fn read_projection(raw: &[u8]) -> Result<Value> {
    let copy = crate::receipt_json::decode(raw)?;
    ensure!(
        matches!(
            copy["mode"].as_str(),
            Some("intelligent-ci" | "review-byok")
        ) && matches!(copy["model_mode"].as_str(), Some("auto" | "off"))
            && matches!(copy["posting"].as_str(), Some("artifact-only" | "review")),
        "invalid run policy projection"
    );
    Ok(copy)
}

pub(super) fn verify_run_pass(
    label: &str,
    selector: &str,
    reported: &str,
) -> Result<crate::RunPass> {
    let pass = crate::parse_run_pass(label).map_err(|_| anyhow::anyhow!("unknown run pass"))?;
    ensure!(
        !matches!(pass, crate::RunPass::Auto) && label.eq(pass.key()),
        "unresolved run pass"
    );
    ensure!(selector == label, "inconsistent selector pass");
    ensure!(reported == label, "inconsistent review pass");
    Ok(pass)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admitted_preset_and_each_effective_choice_bind_the_terminal_projection() -> Result<()> {
        let selected = RunPolicy {
            schema: SCHEMA.into(),
            mode: "intelligent-ci".into(),
            model_mode: "off".into(),
            posting: "artifact-only".into(),
            review_mode: Some("strict".into()),
            review_forward: true,
        };
        let metrics =
            json!({"mode":"intelligent-ci", "model_mode":"off", "posting":"artifact-only"});
        let config = json!({"gate":{"review_forward":true}});
        assert_eq!(
            selected.verified_digest(&metrics, &config)?,
            "0a475ee60fc5aaaaa3d046bfbbca378861f3e63c1428dd0c04b37260ba4ad962"
        );
        let resolved = json!({"base":"A", "run_policy":selected});
        let (actual, loaded) = read_plan(&serde_json::to_vec(&resolved)?)?;
        assert_eq!(actual, resolved);
        let actual = loaded.ok_or_else(|| anyhow::anyhow!("policy missing"))?;
        assert_eq!(actual.schema, "ub-review.run_policy.v1");
        assert_eq!(metrics["mode"], actual.mode);
        assert_eq!(metrics["model_mode"], actual.model_mode);
        assert_eq!(metrics["posting"], actual.posting);
        assert_eq!(config["gate"]["review_forward"], actual.review_forward);
        assert_eq!(actual.review_mode.as_deref(), Some("strict"));
        let preset = ReviewModePreset::Strict.resolve();
        assert_eq!(actual.mode, preset.mode.key());
        assert_eq!(actual.review_forward, preset.review_forward);
        assert_eq!(actual, selected);
        for (key, other) in [
            ("mode", "review-byok"),
            ("posting", "review"),
            ("model_mode", "auto"),
        ] {
            let mut changed = metrics.clone();
            changed[key] = json!(other);
            assert_eq!(
                selected
                    .verified_digest(&changed, &config)
                    .err()
                    .map(|e| e.to_string())
                    .as_deref(),
                Some("run policy mismatch"),
                "{key}"
            );
        }
        let relaxed = json!({"gate":{"review_forward":false}});
        assert_eq!(
            selected
                .verified_digest(&metrics, &relaxed)
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some("run policy mismatch")
        );
        for (key, value, message) in [
            ("schema", json!("future"), "run policy mismatch"),
            ("review_mode", json!("unknown"), "unknown review preset"),
            ("review_mode", json!("gate"), "inconsistent review preset"),
            ("review_forward", json!(false), "inconsistent review preset"),
            ("mode", json!("review-byok"), "inconsistent review preset"),
        ] {
            // Keep both terms equal to exercise schema and preset checks.
            let mut altered = serde_json::to_value(&selected)?;
            altered[key] = value;
            let candidate: RunPolicy = serde_json::from_value(altered.clone())?;
            let config = json!({"gate":{"review_forward":altered["review_forward"]}});
            assert_eq!(
                candidate
                    .verified_digest(&altered, &config)
                    .err()
                    .map(|e| e.to_string())
                    .as_deref(),
                Some(message),
                "{key}"
            );
        }
        Ok(())
    }

    #[test]
    fn verify_run_pass_joins_only_canonical_resolved_labels() -> Result<()> {
        use crate::RunPass;
        for (reported, expected) in [
            ("opened", RunPass::Opened),
            ("reopened", RunPass::Reopened),
            ("ready_for_review", RunPass::ReadyForReview),
            ("synchronize", RunPass::Synchronize),
            ("pull_request_other", RunPass::PullRequestOther),
            ("manual", RunPass::Manual),
        ] {
            assert_eq!(verify_run_pass(reported, reported, reported)?, expected);
        }
        assert_eq!(
            verify_run_pass("opened", "opened", "opened")?,
            RunPass::Opened
        );
        assert_eq!(
            verify_run_pass("manual", "manual", "manual")?,
            RunPass::Manual
        );
        for (pass, reason) in [
            ("auto", "unresolved run pass"),
            ("ready-for-review", "unresolved run pass"),
            ("pull-request-other", "unresolved run pass"),
            (" manual", "unresolved run pass"),
            ("plan-default", "unknown run pass"),
            ("", "unknown run pass"),
            ("future", "unknown run pass"),
        ] {
            assert_eq!(
                verify_run_pass(pass, pass, pass)
                    .err()
                    .map(|e| e.to_string())
                    .as_deref(),
                Some(reason),
                "{pass}"
            );
        }
        assert_eq!(
            verify_run_pass("opened", "manual", "opened")
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some("inconsistent selector pass")
        );
        assert_eq!(
            verify_run_pass("manual", "manual", "opened")
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some("inconsistent review pass")
        );
        Ok(())
    }

    #[test]
    fn read_plan_and_read_projection_require_unambiguous_object_fields() -> Result<()> {
        let legacy = br#"{"base":"HEAD~1"}"#;
        assert_eq!(read_plan(legacy)?, (json!({"base":"HEAD~1"}), None));
        let raw = br#"{"mode":"review-byok","model_mode":"auto","posting":"review","claims":[]}"#;
        let copy = read_projection(raw)?;
        assert_eq!(copy["mode"], "review-byok");
        assert_eq!(copy["posting"], "review");
        assert_eq!(copy["model_mode"], "auto");
        assert_eq!(copy["claims"], json!([]));
        assert_eq!(
            copy,
            json!({"mode":"review-byok","model_mode":"auto","posting":"review","claims":[]})
        );
        for field in ["mode", "model_mode", "posting"] {
            let ambiguous = format!(
                "{{\"{field}\":\"first\",{}",
                std::str::from_utf8(&raw[1..])?
            );
            assert!(read_projection(ambiguous.as_bytes()).is_err(), "{field}");
        }
        for (key, value) in [
            ("posting", "skip"),
            ("model_mode", "disabled"),
            ("mode", "review-direct"),
            ("mode", "agent-patch"),
        ] {
            let mut changed = copy.clone();
            changed[key] = json!(value);
            assert_eq!(
                read_projection(&serde_json::to_vec(&changed)?)
                    .err()
                    .map(|e| e.to_string())
                    .as_deref(),
                Some("invalid run policy projection")
            );
        }
        assert!(read_projection(br#"["review-byok","off","review"]"#).is_err());
        let cases = [
            r#"{"run_policy":null}"#,
            r#"{"run_policy":{"schema":"ub-review.run_policy.v1","mode":"review-byok","posting":"review","model_mode":"off","review_forward":false}}"#,
            r#"{"run_policy":["review-byok","off","review",false,null,"ub-review.run_policy.v1"]}"#,
            r#"{"run_policy":{"mode":"review-byok","mode":"intelligent-ci","posting":"review","model_mode":"off","review_forward":false,"review_mode":null,"schema":"ub-review.run_policy.v1"}}"#,
        ];
        for (record, expected) in cases.into_iter().zip([
            "invalid type: null, expected struct RunPolicy",
            "invalid run policy declaration",
            "invalid run policy declaration",
            "duplicate JSON key",
        ]) {
            let reason = read_plan(record.as_bytes())
                .err()
                .map(|error| error.to_string());
            assert_eq!(
                reason
                    .as_deref()
                    .and_then(|text| text.split(" at line").next()),
                Some(expected),
                "{record}"
            );
        }
        Ok(())
    }
}
