//! Summary rendering: lane packet summaries, review efficiency
//! section, evidence sections, and PR number detection (cleanup
//! train step 53, pure code motion).

use crate::*;

pub(crate) fn detect_pull_number_from_event() -> Option<u64> {
    let path = std::env::var_os("GITHUB_EVENT_PATH")?;
    let text = fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value
        .pointer("/pull_request/number")
        .and_then(serde_json::Value::as_u64)
}

pub(crate) struct LanePacketSummaryRow {
    id: String,
    model_display: String,
}

pub(crate) fn lane_packet_summary_rows(out: &Path, plan: &Plan) -> Vec<LanePacketSummaryRow> {
    if let Some(ids) = resolved_effective_model_lane_ids(out) {
        return ids
            .into_iter()
            .map(|id| LanePacketSummaryRow {
                model_display: lane_packet_model_display(out, &id)
                    .or_else(|| plan_lane_model_display(plan, &id))
                    .unwrap_or_else(|| "unknown".to_owned()),
                id,
            })
            .collect();
    }
    plan.lanes
        .iter()
        .map(|lane| LanePacketSummaryRow {
            id: lane.id.clone(),
            model_display: lane.model_display.clone(),
        })
        .collect()
}

pub(crate) fn lane_packet_count(out: &Path) -> usize {
    fs::read_dir(out.join("lanes"))
        .ok()
        .into_iter()
        .flat_map(|entries| entries.filter_map(std::result::Result::ok))
        .filter(|entry| {
            entry
                .path()
                .extension()
                .and_then(|extension| extension.to_str())
                == Some("md")
        })
        .count()
}

pub(crate) fn resolved_effective_model_lane_ids(out: &Path) -> Option<Vec<String>> {
    let value: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("resolved-plan.json")).ok()?).ok()?;
    let lanes = value
        .pointer("/selectors/effective_model_lanes")?
        .as_array()?
        .iter()
        .filter_map(|lane| lane.as_str().map(ToOwned::to_owned))
        .collect::<Vec<_>>();
    Some(lanes)
}

pub(crate) fn lane_packet_model_display(out: &Path, lane_id: &str) -> Option<String> {
    let text = fs::read_to_string(
        out.join("lanes")
            .join(format!("{}.md", sanitize_artifact_name(lane_id))),
    )
    .ok()?;
    text.lines().find_map(|line| {
        line.strip_prefix("Model: `")
            .and_then(|rest| rest.strip_suffix('`'))
            .map(ToOwned::to_owned)
    })
}

pub(crate) fn plan_lane_model_display(plan: &Plan, lane_id: &str) -> Option<String> {
    plan.lanes
        .iter()
        .find(|lane| lane.id == lane_id)
        .map(|lane| lane.model_display.clone())
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct SummaryRun {
    pub(crate) run_pass: String,
    pub(crate) dry_run: bool,
    // Older event records can still delimit a legacy summary.
    #[serde(default, deserialize_with = "present_policy_digest")]
    pub(crate) run_policy_sha256: Option<String>,
    // Only an actual event between start and finish can supply this.
    #[serde(skip)]
    terminal: Option<serde_json::Value>,
    base: Option<String>,
    head: Option<String>,
    profile: Option<String>,
}

// Only an omitted field can describe an event from before policy admission.
fn present_policy_digest<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    String::deserialize(deserializer).map(Some)
}

impl SummaryRun {
    pub(crate) fn describes(
        &self,
        resolved: &serde_json::Value,
        policy: Option<&str>,
        metrics: &serde_json::Value,
    ) -> bool {
        self.run_policy_sha256.as_deref() == policy
            && (policy.is_none()
                || self.terminal
                    == Some(serde_json::json!({
                        "status": metrics["terminal_state"],
                        "review_payload_status": metrics["review_payload_status"],
                    })))
            && resolved["dry_run"] == self.dry_run
            && resolved["run_pass"] == self.run_pass
            && self
                .base
                .as_ref()
                .is_some_and(|base| resolved["base"] == *base)
            && self
                .head
                .as_ref()
                .is_some_and(|head| resolved["head"] == *head)
            && self
                .profile
                .as_ref()
                .is_some_and(|name| resolved["profile_name"] == *name)
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Boundary {
    RunStarted {
        payload: SummaryRun,
    },
    TerminalState {
        payload: serde_json::Value,
    },
    RunFinished,
    #[serde(other)]
    Other,
}

fn run_event(index: usize, line: &[u8]) -> Result<Boundary> {
    if index >= 16_384 {
        bail!("too many run events");
    }
    let event = receipt_json::decode(line)?;
    let kind = event["kind"].as_str().context("missing event kind")?;
    // Derived struct visitors also accept arrays of positional fields.
    if matches!(kind, "run_started" | "terminal_state") {
        anyhow::ensure!(event["payload"].is_object(), "expected {kind} object");
    }
    Ok(serde_json::from_value(event)?)
}

/// Events append across retries. Only a finish after the latest start can
/// make its terminal files eligible for reconstruction. A later successful
/// retry supersedes an interrupted one, even on an unchanged revision.
pub(crate) fn latest_completed_summary_run(out: &Path) -> Result<SummaryRun> {
    let bytes = finalized_outcome::shadow::read_run_events(out)?;
    let events = bytes
        .split(|b| *b == b'\n')
        .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
        .enumerate()
        .map(|(index, line)| run_event(index, line));
    let mut active = None;
    let mut finished = None;
    for event in events {
        match event? {
            Boundary::RunStarted { payload } => {
                active = Some(payload);
                finished = None;
            }
            Boundary::TerminalState { payload } => {
                let run = active
                    .as_mut()
                    .context("terminal_state without run_started")?;
                anyhow::ensure!(
                    run.terminal.replace(payload).is_none(),
                    "duplicate terminal_state"
                );
            }
            Boundary::RunFinished => {
                finished = Some(active.take().context("run_finished without run_started")?);
            }
            Boundary::Other => {}
        }
    }
    finished.context("no run_finished for the latest run_started")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SummaryPhase {
    Plan,
    Preliminary { late_pool_started: bool },
    Complete,
}

impl SummaryPhase {
    fn pending(self, sensor: &SensorPlan) -> bool {
        matches!(
            self,
            Self::Preliminary {
                late_pool_started: true
            }
        ) && sensor.run
            && matches!(sensor.phase, SensorPhase::Late)
    }
}

pub(crate) fn render_summary(out: &Path, plan: &Plan, diff: &DiffContext) -> Result<String> {
    render_summary_for_phase(out, plan, diff, SummaryPhase::Complete)
}

pub(crate) fn render_plan_summary(out: &Path, plan: &Plan, diff: &DiffContext) -> Result<String> {
    render_summary_for_phase(out, plan, diff, SummaryPhase::Plan)
}

pub(crate) fn render_preliminary_summary(
    out: &Path,
    plan: &Plan,
    diff: &DiffContext,
    late_pool_started: bool,
) -> Result<String> {
    render_summary_for_phase(
        out,
        plan,
        diff,
        SummaryPhase::Preliminary { late_pool_started },
    )
}

fn render_summary_for_phase(
    out: &Path,
    plan: &Plan,
    diff: &DiffContext,
    phase: SummaryPhase,
) -> Result<String> {
    let mut text = String::new();
    text.push_str("# UB Review Packet\n\n");
    text.push_str("This is an advisory evidence packet plus review compiler. Posting is a separate grouped Pull Request Review step.\n\n");
    text.push_str(&format!("- Profile: `{}`\n", plan.profile_name));
    text.push_str(&format!("- Base: `{}`\n", plan.base));
    text.push_str(&format!("- Head: `{}`\n", plan.head));
    text.push_str(&format!(
        "- Changed files: `{}`\n",
        diff.changed_files.len()
    ));
    text.push_str(&format!("- Diff class: `{}`\n", diff.diff_class.key()));
    if phase == SummaryPhase::Complete {
        render_review_efficiency_section(&mut text, out);
    }
    text.push_str("\n## Sensors\n\n");
    text.push_str("| Sensor | Planned | Status | Reason | Receipt |\n");
    text.push_str("|---|---:|---|---|---|\n");
    for sensor in &plan.sensors {
        let status_path = out
            .join("sensors")
            .join(&sensor.id)
            .join("ub-review-sensor-status.json");
        let receipt = if phase == SummaryPhase::Plan || phase.pending(sensor) {
            None
        } else {
            read_sensor_receipt(&status_path)
        };
        let status = receipt
            .as_ref()
            .map(|receipt| receipt.status.clone())
            .unwrap_or_else(|| {
                if phase.pending(sensor) {
                    "scheduled-late".to_owned()
                } else if sensor.run && phase == SummaryPhase::Plan {
                    "planned".to_owned()
                } else if sensor.run {
                    "receipt-absent".to_owned()
                } else {
                    "skipped".to_owned()
                }
            });
        let reason = receipt
            .as_ref()
            .map(|receipt| receipt.reason.as_str())
            .unwrap_or(&sensor.reason);
        let planned = if sensor.run { "yes" } else { "no" };
        let receipt = format!("`sensors/{}/`", sensor.id);
        text.push_str(&format!(
            "| `{}` | {} | `{}` | {} | {} |\n",
            sensor.id,
            planned,
            status,
            escape_md(reason),
            receipt
        ));
    }
    if phase == SummaryPhase::Plan {
        text.push_str("\nPlan only. No execution evidence was evaluated.\n");
    } else {
        render_evidence_for_phase(&mut text, out, plan, phase);
    }
    if phase == SummaryPhase::Complete {
        render_model_status_sections(&mut text, out);
    }
    if phase == SummaryPhase::Plan {
        // A plan can reuse a directory without regenerating lane packets.
        // Old packet text and links do not describe the newly planned lanes.
        text.push_str("\n## Planned lanes\n\n| Lane | Model |\n|---|---|\n");
        for lane in &plan.lanes {
            text.push_str(&format!("| `{}` | `{}` |\n", lane.id, lane.model_display));
        }
    } else {
        text.push_str("\n## Lane packets\n\n");
        text.push_str("| Lane | Model | Packet |\n");
        text.push_str("|---|---|---|\n");
        for lane in lane_packet_summary_rows(out, plan) {
            text.push_str(&format!(
                "| `{}` | `{}` | `lanes/{}.md` |\n",
                lane.id,
                lane.model_display,
                sanitize_artifact_name(&lane.id)
            ));
        }
    }
    text.push_str("\n## Diff flags\n\n");
    text.push_str(&format!(
        "- Unsafe/native risk touched: `{}`\n",
        diff.flags.unsafe_or_native_risk
    ));
    text.push_str(&format!(
        "- Rust behavior or tests touched: `{}`\n",
        diff.flags.rust_changed || diff.flags.rust_tests_changed
    ));
    text.push_str(&format!(
        "- Source changed: `{}`\n",
        diff.flags.source_changed
    ));
    text.push_str("\n## Changed files\n\n");
    if diff.changed_files.is_empty() {
        text.push_str("- No changed files detected. Check checkout/base configuration.\n");
    } else {
        for file in &diff.changed_files {
            text.push_str(&format!("- `{file}`\n"));
        }
    }
    text.push_str("\n## Notes\n\n");
    if plan.notes.is_empty() {
        text.push_str("- No planner notes.\n");
    } else {
        for note in &plan.notes {
            text.push_str(&format!("- {}\n", escape_md(note)));
        }
    }
    text.push_str("\n## Review posture\n\n");
    text.push_str("A one-line approval shortcut is a failure mode. A no-finding lane must include what it checked, its strongest failed objection, and residual risk. Missing sensor evidence is not proof of safety.\n");
    Ok(text)
}

pub(crate) fn render_review_efficiency_section(text: &mut String, out: &Path) {
    // A written plan has no terminal evidence yet. Once any terminal input
    // exists, an unavailable sibling must be explicit rather than hidden.
    if ![
        "review/gate_outcome.json",
        "review/metrics.json",
        "review/calibration.json",
        "review/terminal_state.json",
        "review/review.json",
    ]
    .iter()
    .any(|path| out.join(path).try_exists().unwrap_or(true))
    {
        return;
    }

    text.push_str("\n## Review efficiency\n\n");
    match read_gate_outcome(out) {
        Ok((gate, admitted, evidence)) => {
            let scope = evidence.render(text, out, &admitted, &gate);
            render_compatibility_gate(text, &admitted, &gate, scope);
        }
        Err(reason) => {
            text.push_str(&format!(
                "- Gate: unavailable — `review/gate_outcome.json` {reason}. Recover the original packet or create a new identified run; rerendering cannot recreate gate or proof evidence.\n"
            ));
        }
    }
    match read_review_metrics(out) {
        Ok(metrics) => render_available_review_metrics(text, &metrics),
        Err(reason) => text.push_str(&format!(
            "- Review metrics: unavailable — `review/metrics.json` {reason}. Available gate evidence is reported independently.\n"
        )),
    }
    render_calibration_summary(text, out);
}

#[derive(Debug, PartialEq, Eq)]
enum ProofSummary {
    Admitted(Option<usize>),
    Partial,
    PolicyOnly,
    Invalid,
}

fn render_compatibility_gate(
    text: &mut String,
    admitted: &crate::gate::GateCheckOutcome,
    gate: &serde_json::Value,
    scope: ProofSummary,
) {
    // Policy exit status is independent of the recorded outcome. Keep
    // incomplete tasks visible after loss of unrelated telemetry, without
    // presenting a successful count from a failed modern reconstruction.
    let conclusion = admitted.conclusion.as_deref().unwrap_or("unknown");
    let blocking_reasons = admitted.reasons.len();
    if matches!(scope, ProofSummary::Invalid) {
        text.push_str("- Gate: unavailable. The proof totals could not be verified. Recover the original packet or run the checks again on this revision.\n");
        return;
    }
    if matches!(scope, ProofSummary::Partial | ProofSummary::PolicyOnly) {
        text.push_str(&format!(
            "- Unverified compatibility Gate: `{conclusion}` with `{blocking_reasons}` blocking reasons (`review/gate_outcome.json`). Recover the full packet before relying on this result.\n"
        ));
        if matches!(scope, ProofSummary::Partial) {
            render_planner_required_proofs(text, gate, false);
        }
        return;
    }
    text.push_str(&format!(
        "- Compatibility Gate: `{conclusion}` with `{blocking_reasons}` blocking reasons (`review/gate_outcome.json`)\n"
    ));
    render_planner_required_proofs(text, gate, true);
    if let ProofSummary::Admitted(Some(count)) = scope {
        let noun = if count == 1 { "policy" } else { "policies" };
        text.push_str(&format!(
            "- Advisory mode issued no requests for the `{count}` required proof {noun} matching this change. Use the trusted intelligent CI run for this revision to collect the evidence (`resolved-plan.json#/proof_policy/matched_required`).\n"
        ));
    } else {
        render_configured_required_proofs(text, gate);
    }
}

fn render_available_review_metrics(text: &mut String, metrics: &serde_json::Value) {
    let runtime = metrics
        .get("wall_clock_ms")
        .and_then(serde_json::Value::as_u64)
        .map(format_millis)
        .or_else(|| {
            metrics
                .get("wall_clock_seconds")
                .and_then(serde_json::Value::as_u64)
                .map(format_seconds)
        })
        .unwrap_or_else(|| "unknown".to_owned());
    let total_lanes = metrics
        .pointer("/models/model_lanes")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let ok_lanes = metrics
        .pointer("/models/model_lane_status_counts/ok")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let degraded_lanes = metrics
        .pointer("/models/model_lane_status_counts/degraded")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let usable_lanes = ok_lanes.saturating_add(degraded_lanes);
    let inline_comments = metrics
        .get("github_review_comments")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let max_inline_comments = metrics
        .get("max_inline_comments")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let off_diff_rejected = metrics
        .get("off_diff_candidates_rejected")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let provider_failures = metrics
        .get("provider_evidence_failures")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let follow_up_results = metrics
        .pointer("/follow_up_results/total")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let follow_up_attempted = metrics
        .pointer("/follow_up_results/calls_attempted")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let follow_up_statuses = metrics
        .pointer("/follow_up_results/status_counts")
        .and_then(serde_json::Value::as_object)
        .map(format_json_status_counts)
        .unwrap_or_else(|| "none".to_owned());
    let payload_status = metrics
        .get("review_payload_status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let post_status = metrics
        .get("post_status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let terminal_state = metrics
        .get("terminal_state")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let coordination_wall = metrics
        .pointer("/run/coordination_wall_ms")
        .and_then(serde_json::Value::as_u64)
        .map(format_millis)
        .unwrap_or_else(|| "unknown".to_owned());
    let investigation_wall = metrics
        .pointer("/run/investigation_wall_ms")
        .and_then(serde_json::Value::as_u64)
        .map(format_millis)
        .unwrap_or_else(|| "unknown".to_owned());
    let proof_stream_wall = metrics
        .pointer("/run/proof_wall_ms")
        .and_then(serde_json::Value::as_u64)
        .map(format_millis)
        .unwrap_or_else(|| "unknown".to_owned());
    let model_wall = metrics
        .pointer("/run/model_wall_ms")
        .and_then(serde_json::Value::as_u64)
        .map(format_millis)
        .unwrap_or_else(|| "unknown".to_owned());
    let proof_wall = metrics
        .pointer("/run/local_proof_wall_ms")
        .and_then(serde_json::Value::as_u64)
        .map(format_millis)
        .unwrap_or_else(|| "unknown".to_owned());
    let compiler_wall = metrics
        .pointer("/run/compiler_wall_ms")
        .and_then(serde_json::Value::as_u64)
        .map(format_millis)
        .unwrap_or_else(|| "unknown".to_owned());
    let overlap = metrics
        .pointer("/run/investigation_proof_overlap_ms")
        .or_else(|| metrics.pointer("/run/model_proof_overlap_ms"))
        .and_then(serde_json::Value::as_u64)
        .map(format_millis)
        .unwrap_or_else(|| "unknown".to_owned());
    let concurrency_model = metrics
        .pointer("/run/concurrency_model")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let scheduler_profile = metrics
        .pointer("/run/scheduler_profile")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");

    text.push_str(&format!("- Runtime: `{runtime}`\n"));
    text.push_str(&format!(
        "- Run streams: coordination `{coordination_wall}`, investigation `{investigation_wall}`, proof `{proof_stream_wall}`, investigation/proof overlap `{overlap}` (`{scheduler_profile}` via `{concurrency_model}`)\n"
    ));
    text.push_str(&format!(
        "- Loop detail: model `{model_wall}`, local proof `{proof_wall}`, compiler `{compiler_wall}`\n"
    ));
    text.push_str(&format!("- Terminal state: `{terminal_state}`\n"));
    if metrics["model_mode"] == "off" {
        text.push_str(&format!(
            "- Model review: disabled (not performed), `{total_lanes}` lane receipts retained.\n"
        ));
    } else {
        text.push_str(&format!("- Model lanes: `{usable_lanes}/{total_lanes}` usable (`{ok_lanes}` ok, `{degraded_lanes}` degraded)\n"));
    }
    text.push_str(&format!(
        "- Inline comments: `{inline_comments}/{max_inline_comments}`\n"
    ));
    text.push_str(&format!(
        "- Off-diff candidates rejected: `{off_diff_rejected}`\n"
    ));
    text.push_str(&format!(
        "- Provider evidence failures: `{provider_failures}`\n"
    ));
    text.push_str(&format!(
        "- Follow-up results: `{follow_up_results}` total, `{follow_up_attempted}` attempted ({follow_up_statuses})\n"
    ));
    text.push_str(&format!(
        "- Review payload: `{payload_status}`; post: `{post_status}` (run snapshot)\n"
    ));
}

fn render_calibration_summary(text: &mut String, out: &Path) {
    // Calibration summary (compact, scannable). Computed from
    // review/calibration.json — NOT from model prose.
    if let Some(cal) = read_calibration_summary(out) {
        text.push_str("\n## Calibration\n\n");
        if let Some(model) = cal.cohort_model {
            text.push_str(&format!(
                "- Cohort: `{}`, cache-coherent: `{}`\n",
                model, !cal.cohort_broken
            ));
        } else {
            text.push_str("- Model cohort unavailable. Cache coherence is unknown.\n");
        }
        text.push_str(&format!(
            "- Lanes: `{}` executed, `{}` continued (turn-001)\n",
            cal.lanes_executed, cal.lane_continuations
        ));
        text.push_str(&format!(
            "- Reporter: `{}` questions\n",
            cal.reporter_questions
        ));
        text.push_str(&format!(
            "- Model selected `{}` proof requests\n- Recorded `{}` proof receipts across all sources, including skips\n- Recorded `{}` lane answers\n",
            cal.proof_model_selected, cal.proof_receipts, cal.lane_answers
        ));
        text.push_str(&format!(
            "- Proof changed conclusions: `{}`\n",
            cal.proof_changed_conclusions
        ));
        text.push_str(&format!(
            "- Final review: `{}` inline, `{}` summary\n",
            cal.inline_comments, cal.summary_comments
        ));
    }
}

/// Compact calibration summary extracted from review/calibration.json.
struct CalibrationSummary {
    cohort_model: Option<String>,
    cohort_broken: bool,
    lanes_executed: usize,
    lane_continuations: usize,
    reporter_questions: usize,
    proof_model_selected: usize,
    proof_receipts: usize,
    lane_answers: usize,
    proof_changed_conclusions: usize,
    inline_comments: usize,
    summary_comments: usize,
}

fn read_calibration_summary(out: &Path) -> Option<CalibrationSummary> {
    let path = out.join("review").join("calibration.json");
    let text = fs::read_to_string(&path).ok()?;
    let cal: serde_json::Value = serde_json::from_str(&text).ok()?;
    let counts = cal.get("counts")?;
    let cohort = cal.get("cohort")?;
    Some(CalibrationSummary {
        cohort_model: cohort
            .get("model")
            .and_then(|v| v.as_str())
            .filter(|model| {
                !model.trim().is_empty()
                    && ["cohort_id", "shared_prefix_hash"].iter().all(|key| {
                        cohort
                            .get(key)
                            .and_then(|v| v.as_str())
                            .is_some_and(|s| !s.trim().is_empty())
                    })
                    && cohort.get("cohort_broken").is_some_and(|v| v.is_boolean())
            })
            .map(str::to_owned),
        cohort_broken: cohort
            .get("cohort_broken")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        lanes_executed: counts
            .get("lanes_executed")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
        lane_continuations: counts
            .get("lane_continuations")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
        reporter_questions: counts
            .get("reporter_questions")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
        proof_model_selected: counts
            .get("proof_requests_model_selected")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
        // Historical v0 names count receipt rows and lane-answer messages.
        proof_receipts: counts
            .get("proof_requests_executed")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
        lane_answers: counts
            .get("proof_receipts_routed")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
        proof_changed_conclusions: counts
            .get("lane_conclusions_changed_by_proof")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
        inline_comments: counts
            .get("inline_comments_posted")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
        summary_comments: counts
            .get("summary_comments_posted")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
    })
}

pub(crate) fn format_millis(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else {
        format_seconds(ms / 1_000)
    }
}

pub(crate) fn format_json_status_counts(
    counts: &serde_json::Map<String, serde_json::Value>,
) -> String {
    let parts = counts
        .iter()
        .filter_map(|(status, count)| count.as_u64().map(|count| format!("{status}={count}")))
        .collect::<Vec<_>>();
    if parts.is_empty() {
        "none".to_owned()
    } else {
        parts.join(", ")
    }
}

pub(crate) fn read_review_metrics(
    out: &Path,
) -> std::result::Result<serde_json::Value, &'static str> {
    let bytes = read_summary_bytes(&out.join("review/metrics.json"))?;
    let value = parse_summary_object(&bytes)?;
    // Read the original bytes so duplicate version fields cannot be collapsed.
    #[derive(Deserialize)]
    struct MetricsSchema {
        schema_version: Option<u64>,
    }
    let schema: MetricsSchema =
        serde_json::from_slice(&bytes).map_err(|_| "has an invalid metrics schema version")?;
    if schema.schema_version != Some(1) {
        return Err("has a missing or unsupported metrics schema version");
    }
    Ok(value)
}

fn read_summary_bytes(path: &Path) -> std::result::Result<Vec<u8>, &'static str> {
    fs::read(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => "is missing",
        _ => "cannot be read",
    })
}

fn parse_summary_object(bytes: &[u8]) -> std::result::Result<serde_json::Value, &'static str> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| "contains malformed JSON")?;
    if !value.is_object() {
        return Err("does not contain a JSON object");
    }
    Ok(value)
}

/// Sanitize broker-supplied plain text for the step summary (#4271 round
/// 2): portfolio fields are not trusted prose — a crafted reason could
/// forge trusted CI output with links, images, code spans, or embedded
/// newlines. Collapse line breaks to spaces and backslash-escape
/// Markdown-significant punctuation so the text renders literally.
fn sanitize_planner_summary_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\r' | '\n' => out.push(' '),
            '\\' | '`' | '*' | '_' | '[' | ']' | '(' | ')' | '#' | '!' | '|' | '<' | '>' | '~' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Keep configured policy requests separate from planner portfolio obligations.
/// This reports evidence completeness; the artifact's enforcement conclusion
/// still follows repository policy (skips are advisory unless opted in).
fn render_configured_required_proofs(text: &mut String, gate: &serde_json::Value) {
    let counts = gate.get("required_proof").and_then(|accounting| {
        let matched = accounting.get("matched")?.as_u64()?;
        let passed = accounting.get("passed")?.as_u64()?;
        let failed = accounting.get("failed")?.as_u64()?;
        let skipped = accounting.get("skipped")?.as_u64()?;
        (passed.checked_add(failed)?.checked_add(skipped)? == matched)
            .then_some((matched, passed, failed, skipped))
    });
    let Some((matched, passed, failed, skipped)) = counts else {
        text.push_str("- Configured Required proofs: accounting unavailable (`review/gate_outcome.json`); qualification cannot be inferred.\n");
        return;
    };
    text.push_str(&format!(
        "- Configured Required proofs: `{passed}/{matched}` passed (`{failed}` failed, `{skipped}` skipped); gate-required `[[proof.required]]` requests, separate from planner obligations (`review/gate_outcome.json`).\n"
    ));
    if failed > 0 || skipped > 0 {
        text.push_str("- Required proof evidence is incomplete. A skipped or missing proof supplies no passing execution evidence; an advisory gate pass does not qualify these obligations. Inspect `review/proof_requests.json` and `review/proof_receipts.json`, resolve failed or unavailable execution, then obtain passing request-bound proof on the candidate revision.\n");
    }
}

/// Retained planner-required proof obligations (#4271): the
/// `planner_required_proofs` accounting from `review/gate_outcome.json`,
/// rendered right after the Gate line so a deferred required portfolio task
/// (task/request ids, deferral reason, receipt absence, revision digest) is
/// reachable from the final summary text. Every copied planner field is
/// sanitized (`init_markdown_inline_code` for inline-code fields,
/// `sanitize_planner_summary_text` for the reason) so portfolio text can
/// never forge trusted summary output. Only unproven tasks render per-task
/// lines; nothing here ever claims a task is satisfied.
fn render_planner_required_proofs(text: &mut String, gate: &serde_json::Value, verified: bool) {
    let Some(accounting) = gate.get("planner_required_proofs") else {
        return;
    };
    let total = accounting
        .get("total")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let proven = accounting
        .get("proven")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let unproven = accounting
        .get("unproven")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    if verified || proven == 0 {
        text.push_str(&format!(
        "- Required planner proofs: `{proven}/{total}` proven (`{unproven}` unproven; planner/broker denominator from `review/proof_portfolio.json`, distinct from gate-required `[[proof.required]]` requests)\n"
    ));
    }
    let digest = crate::init_markdown_inline_code(
        gate.get("revision")
            .and_then(|revision| revision.get("digest"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown"),
    );
    let tasks = accounting
        .get("unproven_tasks")
        .and_then(serde_json::Value::as_array);
    let Some(tasks) = tasks else { return };
    for task in tasks {
        let task_id = crate::init_markdown_inline_code(
            task.get("task_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown"),
        );
        let kind = crate::init_markdown_inline_code(
            task.get("kind")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown"),
        );
        let status = crate::init_markdown_inline_code(
            task.get("status")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown"),
        );
        let reason = sanitize_planner_summary_text(
            task.get("reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown"),
        );
        let request_ids = task
            .get("request_ids")
            .and_then(serde_json::Value::as_array)
            .map(|ids| {
                ids.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(crate::init_markdown_inline_code)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_else(|| "unknown".to_owned());
        text.push_str(&format!(
            "- Required planner proof unproven: `{task_id}` ({kind}, {status}): {reason}; requests: {request_ids}; satisfying receipts: none; revision `{digest}` (`review/proof_portfolio.json`, `review/gate_outcome.json`)\n"
        ));
    }
}

// Parse from the original gate bytes, just like the compatibility verdict.
// A Value round-trip would collapse duplicate keys and let an ambiguous
// packet display an apparently definitive result.
#[derive(Deserialize)]
struct RecordedModelCoverage {
    disposition: Option<String>,
    lanes_total: Option<usize>,
    lanes_usable: Option<usize>,
    budget_exhausted: Option<bool>,
    budget_exhausted_lanes: Option<usize>,
}

#[derive(Deserialize)]
struct RecordedTerminal {
    inline_comments: usize,
    substantive_summary_only_findings: usize,
    model_mode: String,
    model_lanes: usize,
    usable_model_lanes: usize,
    review_payload_status: String,
}

impl RecordedModelCoverage {
    fn agrees_with(&self, terminal: &RecordedTerminal) -> bool {
        let total = terminal.model_lanes;
        let usable = terminal.usable_model_lanes;
        let expected = match terminal.model_mode.as_str() {
            "off" if usable == 0 && self.budget_exhausted == Some(false) => "disabled",
            "auto" if total == 0 => "unscheduled",
            "auto" if usable == 0 => "unavailable",
            "auto" if usable < total => "partial",
            "auto" => "available",
            _ => return false,
        };
        usable <= total
            && self.lanes_total == Some(total)
            && self.lanes_usable == Some(usable)
            && self.disposition.as_deref() == Some(expected)
            && self
                .budget_exhausted_lanes
                .is_some_and(|count| self.budget_exhausted == Some(count > 0))
    }
}

#[derive(Deserialize)]
struct RecordedEvidence {
    revision: crate::RevisionRef,
    gate_result: Option<String>,
    analysis_result: Option<String>,
    publication_result: Option<String>,
    model_coverage: Option<RecordedModelCoverage>,
    sensor_coverage: Option<crate::gate_truth::GateSensorCoverage>,
    evidence_gaps_blocking: Option<usize>,
    evidence_gaps_advisory: Option<usize>,
    not_proven_reasons: Option<Vec<String>>,
}

impl RecordedEvidence {
    fn validate(&self, raw: &serde_json::Value) -> std::result::Result<(), &'static str> {
        self.revision
            .validate()
            .map_err(|_| "has a missing or invalid revision")?;
        if ["gate_result", "analysis_result", "publication_result"]
            .iter()
            .any(|field| raw.get(field).is_some())
            && !(matches!(
                self.gate_result.as_deref(),
                Some("pass" | "finding" | "not_proven")
            ) && matches!(
                self.analysis_result.as_deref(),
                Some("clean" | "findings" | "limited" | "not_proven")
            ) && matches!(
                self.publication_result.as_deref(),
                Some("posted" | "not_needed" | "failed" | "not_proven")
            ))
        {
            return Err("has missing or invalid recorded evidence");
        }
        if raw.pointer("/model_coverage/disposition").is_some()
            && !matches!(
                self.model_disposition(),
                Some("disabled" | "unscheduled" | "unavailable" | "partial" | "available")
            )
        {
            return Err("has an invalid model disposition");
        }
        Ok(())
    }

    fn model_disposition(&self) -> Option<&str> {
        self.model_coverage.as_ref()?.disposition.as_deref()
    }

    // Only display combinations admitted by the v1 verifier. This is a
    // consistency check on the saved fields, never a new gate calculation.
    fn coherent(
        &self,
        out: &Path,
        conclusion: &str,
        gate: &serde_json::Value,
        current: bool,
    ) -> bool {
        let (Some(result), Some(analysis), Some(publication)) = (
            self.gate_result.as_deref(),
            self.analysis_result.as_deref(),
            self.publication_result.as_deref(),
        ) else {
            return false;
        };
        let Some(terminal) = fs::read(out.join("review/terminal_state.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<RecordedTerminal>(&bytes).ok())
        else {
            return false;
        };
        let prepared = terminal.review_payload_status == "prepared";
        if current {
            let intended = gate["prepared_delivery"]["kind"] == "prepared";
            let expected = match (publication, gate["delivery_result"].as_str()) {
                ("posted", Some("confirmed")) if prepared => {
                    gate["code_gate_result"].as_str().unwrap_or_default()
                }
                ("not_needed", Some("not_needed")) if !prepared => {
                    gate["code_gate_result"].as_str().unwrap_or_default()
                }
                ("failed", Some("failed")) | ("not_proven", Some("unknown")) => "not_proven",
                ("not_proven", Some("prepared")) if prepared => "not_proven",
                _ => return false,
            };
            if intended != prepared || result != expected {
                return false;
            }
        } else if (publication == "posted") != prepared {
            return false;
        }
        if self
            .model_coverage
            .as_ref()
            .is_some_and(|model| model.disposition.is_some() && !model.agrees_with(&terminal))
            || ((terminal.inline_comments > 0 || terminal.substantive_summary_only_findings > 0)
                && (analysis != "findings" || publication == "not_needed"))
        {
            return false;
        }
        let (Some(reasons), Some(coverage)) = (&self.not_proven_reasons, self.sensor_coverage)
        else {
            return false;
        };
        let unproven = result == "not_proven"
            || analysis == "not_proven"
            || matches!(publication, "failed" | "not_proven");
        if (unproven && reasons.is_empty())
            || reasons.iter().any(|reason| reason.trim().is_empty())
            || coverage.required_completed > coverage.required_total
            || coverage.optional_completed > coverage.optional_total
            || coverage.total().saturating_sub(coverage.completed()) != coverage.lost()
            || (analysis == "clean"
                && ((result == "pass" && !reasons.is_empty())
                    || coverage.lost() > 0
                    || self.evidence_gaps_advisory != Some(0)
                    || self.evidence_gaps_blocking != Some(0)))
        {
            return false;
        }
        if current {
            // A delivered finding does not fulfill missing Required proof.
            // Publication can change the combined result but never code_gate_result.
            return match gate["code_gate_result"].as_str() {
                Some("finding") => conclusion == "fail" || analysis == "findings",
                Some("not_proven") => {
                    conclusion != "fail"
                        && reasons
                            .iter()
                            .any(|reason| !reason.starts_with("publication:"))
                }
                Some("pass") => conclusion == "pass" && analysis != "not_proven",
                _ => false,
            };
        }
        match (publication, conclusion, analysis) {
            ("failed" | "not_proven", _, _) => result == "not_proven",
            (_, "fail", _) => result == "finding",
            (_, "inconclusive", _) | (_, _, "not_proven") => result == "not_proven",
            (_, _, "findings") => matches!(result, "pass" | "finding"),
            _ => result == "pass",
        }
    }

    fn render(
        &self,
        text: &mut String,
        out: &Path,
        admitted: &crate::gate::GateCheckOutcome,
        gate: &serde_json::Value,
    ) -> ProofSummary {
        use crate::finalized_outcome::shadow;
        let recorded = shadow::recorded(out, gate);
        let mut scope = if matches!(recorded, Ok(None)) {
            ProofSummary::Admitted(None)
        } else if let Ok(planner) = shadow::check_summary_proofs(out, gate) {
            if planner.unproven > 0 {
                ProofSummary::Partial
            } else {
                ProofSummary::PolicyOnly
            }
        } else if self.gate_result.is_none() {
            // A policy-only receipt can report its raw compatibility
            // field, but cannot restore missing modern proof evidence.
            ProofSummary::PolicyOnly
        } else {
            ProofSummary::Invalid
        };
        if !matches!(scope, ProofSummary::Invalid)
            && let Ok(recorded) = recorded
            && self.coherent(
                out,
                admitted.conclusion.as_deref().unwrap_or_default(),
                gate,
                recorded.is_some(),
            )
            && let (Some(result), Some(analysis), Some(publication)) = (
                &self.gate_result,
                &self.analysis_result,
                self.publication_result.as_deref(),
            )
        {
            let delivery = if let Some(outcome) = &recorded {
                if outcome.historical {
                    text.push_str("- Historical replay only. This packet predates admission of review and posting policy.\n");
                }
                scope = ProofSummary::Admitted(outcome.advisory_unrequested);
                render_shadow_result(
                    text,
                    &outcome.result,
                    &outcome.guidance,
                    outcome.ripr_preview,
                );
                gate["delivery_result"].as_str().unwrap_or("unknown")
            } else if publication == "posted" {
                // Historical v1 wrote "posted" before a transport result existed.
                "prepared, delivery unconfirmed"
            } else {
                publication
            };
            text.push_str(&format!(
                "- Recorded evidence `{}` · analysis `{analysis}` · publication `{delivery}` · model review `{}`\n",
                result.to_ascii_uppercase(),
                self.model_disposition().unwrap_or("unknown")
            ));
            if let Some(record) = recorded {
                if let Some(head) = record.publication_head {
                    text.push_str(&format!(
                        "- Confirmed on PR head `{head}` (`review/post-current.json`).\n"
                    ));
                } else if delivery == "failed" {
                    let guidance = match gate["delivery_reason"].as_str() {
                        Some("stale_head") => "Refresh the PR head and review the new revision.",
                        Some("missing_token") => {
                            "Posting was blocked before delivery. See `review/post-error.json`."
                        }
                        Some("public_value_withheld") => {
                            "See `review/github-review-skip.json` for the withheld review."
                        }
                        _ => {
                            "Check `review/post-current.json` and reconcile any prior delivery before retrying."
                        }
                    };
                    text.push_str(&format!("- {guidance}\n"));
                }
            }
            if let Some(coverage) = self.sensor_coverage {
                let action = if coverage.completed() == 0
                    && latest_completed_summary_run(out).is_ok_and(|run| run.dry_run)
                {
                    " Dry run. Run the checks on this revision before relying on this review."
                } else if coverage.required_completed < coverage.required_total {
                    " Inspect missing or failed checks in the sensor table."
                } else {
                    ""
                };
                text.push_str(&format!(
                    "- Required sensors completed `{}/{}`.{action}\n",
                    coverage.required_completed, coverage.required_total
                ));
            }
        } else if self.gate_result.is_some() {
            text.push_str("- Recorded evidence unavailable. Check the gate and terminal records for conflicting or missing fields.\n");
        } else {
            text.push_str("- Recorded evidence unavailable in this legacy packet.\n");
        }
        text.push_str(&format!(
            "- Reviewed `{}` `{}`. This packet applies only to its recorded revision.\n",
            self.revision.semantics, self.revision.reviewed_commit
        ));
        scope
    }
}

fn preview_gaps(minimum: u64) -> String {
    if minimum == 0 {
        return String::new();
    }
    if minimum == 1 {
        return "At least 1 unsuppressed exposure gap. ".to_owned();
    }
    format!("At least {minimum} unsuppressed exposure gaps. ")
}

// Only values recomputed from the current sealed packet reach this surface.
// Keep detailed receipts available without printing arbitrary command text.
fn render_shadow_result(
    text: &mut String,
    outcome: &serde_json::Value,
    guidance: &BTreeMap<String, crate::finalized_outcome::shadow::Guidance>,
    ripr_preview: Option<(u64, &'static str)>,
) {
    use crate::finalized_outcome::shadow::{Guidance, Problem};
    let ci = outcome["ci_evidence_result"]
        .as_str()
        .unwrap_or("not_proven")
        .to_ascii_uppercase();
    let review = outcome["review_result"].as_str().unwrap_or("not_proven");
    text.push_str(&format!(
        "- Shadow CI `{ci}` · review `{review}` (`review/finalized_outcome.json`)\n"
    ));
    let Some(obligations) = outcome["obligations"].as_array() else {
        return;
    };
    // A deterministic violation must remain visible when many earlier
    // obligations are missing. Preserve each original JSON pointer.
    let unmet = || {
        obligations
            .iter()
            .enumerate()
            .filter(|(_, item)| item["result"] != "satisfied")
    };
    let remaining = unmet().count();
    let ordered = unmet()
        .filter(|(_, item)| item["result"] == "violation")
        .chain(unmet().filter(|(_, item)| item["result"] != "violation"));
    for (index, item) in ordered.take(5) {
        let status = &item["result"];
        let id = item["id"]
            .as_str()
            .filter(|id| id.len() <= 96)
            .unwrap_or("see receipt");
        let reason = if status == "violation" {
            "violation"
        } else {
            status["unavailable"].as_str().unwrap_or("unavailable")
        };
        text.push_str(&format!(
            "  - Required `{id}` · `{reason}` (`#/obligations/{index}`)\n"
        ));
        if id == "sensor:ripr"
            && matches!(reason, "analyzer_unavailable" | "violation")
            && let Some((minimum, language)) = ripr_preview
        {
            let gaps = preview_gaps(minimum);
            text.push_str(&format!(
                "    - {gaps}RIPR skipped {language}. The sensor completed with partial coverage. Recheck this diff with the skipped analyzers enabled (`sensors/ripr/gate-decision.json#/preview_skipped`).\n"
            ));
        }
        if status == "violation"
            && let Some(Guidance::HeadFailure {
                receipt,
                harness,
                case,
            }) = guidance.get(id)
        {
            text.push_str(&format!(
                "    - `{case}` in {harness} failed on the reviewed commit. Inspect the failure and rerun this case after the fix (`review/proof_receipts.json#/{receipt}/commands/0`).\n"
            ));
        }
        if reason == "invalid_receipt"
            && let Some(Guidance::Unproven(hint)) = guidance.get(id)
        {
            let action = match &hint.problem {
                Problem::Mixed(path) => format!("Baseline skipped. UB Review could not isolate the tests in `{path}`. Keep test edits in their own hunk or use a separate integration test that runs without the fix."),
                Problem::NoCases => "No head test ran. Check the Cargo test target and filter, then rerun a matching case.".to_owned(),
                Problem::Compilation { code, location } => {
                    let code = code.as_ref().map(|code| format!(" (`{code}`)")).unwrap_or_default();
                    let location = location.as_ref().map(|path| format!(" at `{path}`")).unwrap_or_default();
                    format!("Baseline compilation failed{code}{location}. Make the regression compile against the original API so its assertion can fail on the baseline.")
                },
                Problem::DifferentHarnesses => "The matching case names came from different test harnesses. Select the same Cargo test target and case on both revisions.".to_owned(),
                Problem::NoComparison => "The test runs did not establish a comparable failure. Check the selected Cargo inputs, harness and case on both revisions.".to_owned(),
                Problem::DifferentPasses { head, base, shared } => format!("Different sets of tests passed ({head} on head, {base} on baseline, {shared} shared). Check features and select the same regression case on both revisions."),
                Problem::PassedOnBase => "The test also passed on the baseline. Add an assertion that fails without the fix.".to_owned(),
            };
            text.push_str(&format!(
                "    - {action} (`review/proof_receipts.json#/{}`)\n",
                hint.receipt
            ));
        }
    }
    // Spend at most one remaining line on a verified regression. Unmet
    // obligations always come first and the review state stays independent.
    if remaining < 5
        && let Some(Guidance::Compared {
            receipt,
            harness,
            case,
        }) = obligations
            .iter()
            .filter(|item| item["result"] == "satisfied")
            .filter_map(|item| guidance.get(item["id"].as_str()?))
            .find(|hint| matches!(hint, Guidance::Compared { .. }))
    {
        text.push_str(&format!(
            "  - `{case}` in {harness} failed on the baseline with the selected tests and passed on the reviewed commit. (`review/proof_receipts.json#/{receipt}/commands`)\n"
        ));
    }
    if remaining > 5 {
        text.push_str(&format!(
            "  - {} more Required results need attention. See `review/finalized_outcome.json`.\n",
            remaining - 5
        ));
    }
}

fn read_gate_outcome(
    out: &Path,
) -> std::result::Result<
    (
        serde_json::Value,
        crate::gate::GateCheckOutcome,
        RecordedEvidence,
    ),
    &'static str,
> {
    let bytes = read_summary_bytes(&out.join("review/gate_outcome.json"))?;
    let value = parse_summary_object(&bytes)?;
    // Deserialize the original bytes like gate-check: a Value round-trip
    // would silently collapse duplicate schema, conclusion or reason fields.
    let admitted: crate::gate::GateCheckOutcome =
        serde_json::from_slice(&bytes).map_err(|_| "has an invalid gate shape")?;
    if admitted.schema.as_deref() != Some(crate::artifacts::GATE_OUTCOME_SCHEMA) {
        return Err("has a missing or unsupported gate schema");
    }
    if !matches!(
        admitted.conclusion.as_deref(),
        Some("pass" | "fail" | "inconclusive")
    ) {
        return Err("has a missing or unsupported gate conclusion");
    }
    let evidence: RecordedEvidence =
        serde_json::from_slice(&bytes).map_err(|_| "has invalid recorded evidence or revision")?;
    evidence.validate(&value)?;
    let admission_bytes = read_summary_bytes(&out.join("input/revision-admission.json"))
        .map_err(|_| "has no readable packet revision admission")?;
    let admission: crate::revision_admission::RevisionAdmission =
        serde_json::from_slice(&admission_bytes)
            .map_err(|_| "has an invalid packet revision admission")?;
    admission
        .validate()
        .map_err(|_| "has an invalid packet revision admission")?;
    if evidence.revision != crate::RevisionRef::from_admission(&admission) {
        return Err("does not match the packet revision admission");
    }
    if admission.worktree_dirty {
        return Err(
            "has an unverified working tree. Run again on a clean checkout of the recorded revision",
        );
    }
    Ok((value, admitted, evidence))
}

pub(crate) fn format_seconds(seconds: u64) -> String {
    let minutes = seconds / 60;
    let seconds = seconds % 60;
    if minutes == 0 {
        format!("{seconds}s")
    } else {
        format!("{minutes}m{seconds:02}s")
    }
}

#[cfg(test)]
pub(crate) fn render_evidence_sections(text: &mut String, out: &Path, plan: &Plan) {
    render_evidence_for_phase(text, out, plan, SummaryPhase::Complete);
}

fn render_evidence_for_phase(text: &mut String, out: &Path, plan: &Plan, phase: SummaryPhase) {
    let mut available = Vec::new();
    let mut missing = Vec::new();
    let mut failed = Vec::new();
    let mut scheduled_late = Vec::new();

    for sensor in &plan.sensors {
        if phase.pending(sensor) {
            scheduled_late.push(format!(
                "{} is scheduled for the late phase. See the completed packet for its result.",
                sensor.id
            ));
            continue;
        }
        let status_path = out
            .join("sensors")
            .join(&sensor.id)
            .join("ub-review-sensor-status.json");
        let Some(receipt) = read_sensor_receipt(&status_path) else {
            if sensor.run {
                // #325: keep late-phase scheduling distinct from absent fast
                // evidence. The phase alone cannot establish completion, so
                // describe the absent receipt without promising its arrival.
                if matches!(sensor.phase, SensorPhase::Late) {
                    scheduled_late.push(format!(
                        "{} scheduled in the late evidence phase; receipt absent. Check sensors/{}/ for completion; scheduling alone is not evidence.",
                        sensor.id, sensor.id
                    ));
                } else {
                    missing.push(format!(
                        "{} receipt absent; {} unavailable.",
                        sensor.id,
                        evidence_label(&sensor.id)
                    ));
                }
            }
            continue;
        };
        match receipt.status.as_str() {
            "ok" => {
                if sensor.id == "unsafe-review"
                    && let Err(gap) =
                        read_unsafe_review_artifacts(&out.join("sensors").join(&sensor.id))
                {
                    missing.push(format!(
                        "{} artifact-gap; {} unavailable; reason: {}.",
                        sensor.id,
                        evidence_label(&sensor.id),
                        gap.reason()
                    ));
                } else {
                    available.push(format!(
                        "{} ran; {} available.",
                        sensor.id,
                        evidence_label(&sensor.id)
                    ));
                }
            }
            "missing" => missing.push(format!(
                "{} not installed; {} unavailable.",
                sensor.id,
                evidence_label(&sensor.id)
            )),
            "failed" | "timed_out" => failed.push(format!(
                "{} {}; reason: {}.",
                sensor.id, receipt.status, receipt.reason
            )),
            "skipped" if is_sensor_evidence_issue(sensor, &receipt.status, &receipt.reason) => {
                missing.push(format!(
                    "{} skipped; {} unavailable; reason: {}.",
                    sensor.id,
                    evidence_label(&sensor.id),
                    receipt.reason
                ));
            }
            status if is_sensor_evidence_issue(sensor, status, &receipt.reason) => {
                missing.push(format!(
                    "{} {}; {} unavailable; reason: {}.",
                    sensor.id,
                    status,
                    evidence_label(&sensor.id),
                    receipt.reason
                ))
            }
            _ => {}
        }
    }

    // Configured-but-unevaluated required tool gates are the alarm class
    // from #316: the repo's policy text promised a threshold and the run
    // produced no verdict for it. Surface that beside missing sensor
    // evidence so the gap cannot idle quietly in artifacts again.
    if phase == SummaryPhase::Complete
        && let Ok(bytes) = fs::read(out.join("tool-gate-outcomes.json"))
        && let Ok(artifact) = serde_json::from_slice::<serde_json::Value>(&bytes)
        && let Some(outcomes) = artifact.get("outcomes").and_then(|value| value.as_array())
    {
        for entry in outcomes {
            let required = entry
                .get("required")
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            let evaluated = entry
                .get("evaluated")
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            if required && !evaluated {
                let tool = entry
                    .get("tool")
                    .and_then(|value| value.as_str())
                    .unwrap_or("unknown-tool");
                let reason = entry
                    .get("reason")
                    .and_then(|value| value.as_str())
                    .unwrap_or("no reason recorded");
                missing.push(format!(
                    "{tool} gate threshold configured but not evaluated; reason: {reason}."
                ));
            }
        }
    }

    text.push_str("\n## Available evidence\n\n");
    if available.is_empty() {
        text.push_str("- No sensor evidence completed successfully.\n");
    } else {
        for item in available {
            text.push_str(&format!("- {}\n", escape_md(&item)));
        }
    }

    text.push_str("\n## Missing evidence\n\n");
    if missing.is_empty() && !scheduled_late.is_empty() && phase != SummaryPhase::Complete {
        text.push_str("- Late evidence is outside this initial snapshot.\n");
    } else if missing.is_empty() && !scheduled_late.is_empty() {
        text.push_str("- Late-phase sensor receipts are still absent; scheduling does not establish completed evidence.\n");
    } else if missing.is_empty() {
        text.push_str("- No planned sensor evidence is currently missing.\n");
    } else {
        for item in missing {
            text.push_str(&format!("- {}\n", escape_md(&item)));
        }
    }

    if !failed.is_empty() {
        text.push_str("\n## Failed evidence\n\n");
        for item in failed {
            text.push_str(&format!("- {}\n", escape_md(&item)));
        }
    }

    if !scheduled_late.is_empty() {
        text.push_str("\n## Scheduled late evidence\n\n");
        for item in scheduled_late {
            text.push_str(&format!("- {}\n", escape_md(&item)));
        }
    }
}

#[cfg(test)]
pub(crate) use tests::{bind_gate_fixture, write_pre_transaction_gate_fixture};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_completed_summary_run_selects_named_fields_from_the_last_closed_attempt() -> Result<()>
    {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let stream = root.join("events.ndjson");
        let old = r#"{"kind":"run_started","payload":{"run_pass":"manual","dry_run":true}}"#;
        let current = r#"{"kind":"run_started","payload":{"run_pass":"opened","dry_run":false,"run_policy_sha256":"pin","base":"B","head":"H","profile":"dev"}}"#;
        let other = r#"{"kind":"sensor_finished","payload":[1,2]}"#;
        let end = r#"{"kind":"run_finished"}"#;
        fs::write(
            &stream,
            format!("{old}\n{end}\n{old}\n \t\n{current}\n{other}\n{end}\n"),
        )?;
        let last = latest_completed_summary_run(root)?;
        assert_eq!(run_event(0, end.as_bytes())?, Boundary::RunFinished);
        assert_eq!(run_event(16_383, other.as_bytes())?, Boundary::Other);
        assert_eq!(
            run_event(16_384, end.as_bytes())
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some("too many run events")
        );
        assert_eq!(
            run_event(16_385, end.as_bytes())
                .err()
                .map(|e| e.to_string())
                .as_deref(),
            Some("too many run events")
        );
        assert_eq!(last.run_pass, "opened");
        assert!(!last.dry_run);
        assert_eq!(last.run_policy_sha256.as_deref(), Some("pin"));
        assert_eq!(last.base.as_deref(), Some("B"));
        assert_eq!(last.head.as_deref(), Some("H"));
        assert_eq!(last.profile.as_deref(), Some("dev"));
        assert_eq!(
            run_event(1, current.as_bytes())?,
            Boundary::RunStarted { payload: last }
        );
        let prefix = format!("{other}\n").repeat(16_383);
        for (data, expected) in [
            (
                format!("{current}\n{end}\n{old}\n"),
                "no run_finished for the latest run_started",
            ),
            (
                format!("{old}\n{end}\n{end}"),
                "run_finished without run_started",
            ),
            (format!("{old}\n{{}}\n{end}"), "missing event kind"),
            (
                format!(
                    "{old}\n{end}\n{{\"kind\":\"run_started\",\"payload\":[\"opened\",false,\"pin\",\"B\",\"H\",\"dev\"]}}\n{end}"
                ),
                "expected run_started object",
            ),
            (format!("{prefix}{current}\n{end}\n"), "too many run events"),
        ] {
            fs::write(&stream, data)?;
            assert_eq!(
                latest_completed_summary_run(root)
                    .err()
                    .map(|e| e.to_string())
                    .as_deref(),
                Some(expected)
            );
        }
        Ok(())
    }

    #[test]
    fn terminal_state_is_single_and_bound_to_the_chosen_attempt() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let out = temp.path();
        let stream = out.join("events.ndjson");
        let start = r#"{"kind":"run_started","payload":{"run_pass":"opened","dry_run":false,"run_policy_sha256":"pin","base":"B","head":"H","profile":"dev"}}"#;
        let terminal = r#"{"kind":"terminal_state","payload":{"status":"artifact-only","review_payload_status":"skipped_empty_smoke"}}"#;
        let end = r#"{"kind":"run_finished"}"#;
        let resolved = serde_json::json!({"run_pass":"opened","dry_run":false,"base":"B","head":"H","profile_name":"dev"});
        let metrics = serde_json::json!({"terminal_state":"artifact-only","review_payload_status":"skipped_empty_smoke"});
        let payload = serde_json::json!({"status":"artifact-only","review_payload_status":"skipped_empty_smoke"});
        assert_eq!(
            run_event(1, terminal.as_bytes())?,
            Boundary::TerminalState {
                payload: payload.clone()
            }
        );
        fs::write(
            &stream,
            format!("{start}\n{terminal}\n{start}\n{terminal}\n{end}"),
        )?;
        let latest = latest_completed_summary_run(out)?;
        assert_eq!(latest.terminal, Some(payload));
        assert!(latest.describes(&resolved, Some("pin"), &metrics));
        for (key, replacement) in [
            ("terminal_state", "sufficient"),
            ("review_payload_status", "skipped_pass_policy"),
        ] {
            let mut changed = metrics.clone();
            changed[key] = serde_json::json!(replacement);
            assert!(!latest.describes(&resolved, Some("pin"), &changed));
        }
        for stream_data in [
            format!("{start}\n{terminal}\n{end}\n{start}\n{end}"),
            format!("{start}\n{terminal}\n{start}\n{end}"),
        ] {
            fs::write(&stream, stream_data)?;
            let last = latest_completed_summary_run(out)?;
            assert_eq!(last.terminal, None);
            assert!(!last.describes(&resolved, Some("pin"), &metrics));
        }
        let malformed =
            r#"{"kind":"terminal_state","payload":["artifact-only","skipped_empty_smoke"]}"#;
        for (stream_data, reason) in [
            (
                format!("{start}\n{terminal}\n{terminal}\n{end}"),
                "duplicate terminal_state",
            ),
            (
                format!("{terminal}\n{start}\n{end}"),
                "terminal_state without run_started",
            ),
            (
                format!("{start}\n{end}\n{terminal}"),
                "terminal_state without run_started",
            ),
            (
                format!("{start}\n{malformed}\n{start}\n{terminal}\n{end}"),
                "expected terminal_state object",
            ),
        ] {
            fs::write(&stream, stream_data)?;
            assert_eq!(
                latest_completed_summary_run(out)
                    .err()
                    .map(|e| e.to_string())
                    .as_deref(),
                Some(reason)
            );
        }
        Ok(())
    }

    #[test]
    fn present_policy_digest_cannot_be_deleted_by_a_null_or_duplicate_start_field() -> Result<()> {
        for record in [
            r#"{"dry_run":true,"run_pass":"manual","run_policy_sha256":null}"#,
            r#"{"dry_run":true,"run_pass":"manual","run_policy_sha256":"old","run_policy_sha256":"new"}"#,
        ] {
            assert!(serde_json::from_str::<SummaryRun>(record).is_err());
        }
        let malformed = present_policy_digest(serde_json::Value::Null);
        assert_eq!(
            malformed.err().map(|error| error.to_string()).as_deref(),
            Some("invalid type: null, expected a string")
        );
        assert_eq!(
            present_policy_digest(serde_json::json!("abc"))?,
            Some(String::from("abc"))
        );
        let mut digest = serde_json::Deserializer::from_str(r#""first-attempt""#);
        assert_eq!(
            present_policy_digest(&mut digest)?.as_deref(),
            Some("first-attempt")
        );
        let earlier: SummaryRun = serde_json::from_str(r#"{"dry_run":true,"run_pass":"manual"}"#)?;
        assert_eq!(earlier.run_policy_sha256, None);
        Ok(())
    }

    #[test]
    fn render_available_review_metrics_only_labels_explicit_off_as_disabled() {
        let render = |mode| {
            let mut text = String::new();
            let metrics = serde_json::json!({"model_mode": mode, "models": {"model_lanes": 2}});
            render_available_review_metrics(&mut text, &metrics);
            text.lines()
                .filter(|line| line.starts_with("- Model "))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            render(Some("off")),
            ["- Model review: disabled (not performed), `2` lane receipts retained."]
        );
        for mode in [Some("auto"), None] {
            assert_eq!(
                render(mode),
                ["- Model lanes: `0/2` usable (`0` ok, `0` degraded)"]
            );
        }
    }

    #[test]
    fn shadow_summary_keeps_one_current_comparison_after_unmet_obligations() {
        use crate::finalized_outcome::shadow::{Guidance, Problem};
        let comparison = |case: &str| Guidance::Compared {
            receipt: 3,
            harness: "Cargo test target `cli`".to_owned(),
            case: case.to_owned(),
        };
        let hints = BTreeMap::from([
            (
                "proof:missing".to_owned(),
                Guidance::unproven(5, Problem::NoCases),
            ),
            ("proof:other".to_owned(), comparison("unrelated")),
            ("proof:one".to_owned(), comparison("first")),
            ("proof:two".to_owned(), comparison("second")),
        ]);
        let mut result = serde_json::json!({"ci_evidence_result":"not_proven","review_result":"not_proven",
        "obligations":[
            {"id":"proof:one","result":"satisfied"},
            {"id":"proof:two","result":"satisfied"},
            {"id":"proof:missing","result":{"unavailable":"invalid_receipt"}},
        ]});
        let mut text = String::new();
        render_shadow_result(&mut text, &result, &hints, None);
        assert_eq!(
            text,
            concat!(
                "- Shadow CI `NOT_PROVEN` · review `not_proven` (`review/finalized_outcome.json`)\n",
                "  - Required `proof:missing` · `invalid_receipt` (`#/obligations/2`)\n",
                "    - No head test ran. Check the Cargo test target and filter, then rerun a matching case. (`review/proof_receipts.json#/5`)\n",
                "  - `first` in Cargo test target `cli` failed on the baseline with the selected tests and passed on the reviewed commit. (`review/proof_receipts.json#/3/commands`)\n"
            )
        );
        text.clear();
        result["obligations"] = serde_json::json!([
            {"id":"proof:one","result":"violation"},
            {"id":"proof:two","result":{"unavailable":"missing"}},
        ]);
        render_shadow_result(&mut text, &result, &hints, None);
        assert!(!text.contains("passed on the reviewed commit"));
    }

    #[test]
    fn preview_gaps_never_promises_zero_or_an_exact_total() {
        let none = preview_gaps(0);
        let one = preview_gaps(1);
        let more = preview_gaps(2);
        assert_eq!(none, "");
        assert_eq!(one, "At least 1 unsuppressed exposure gap. ");
        assert_eq!(more, "At least 2 unsuppressed exposure gaps. ");
    }

    #[test]
    fn preview_counts_only_appear_for_an_incomplete_ripr_obligation() {
        let records = serde_json::json!({
            "ci_evidence_result":"fail","review_result":"not_proven",
            "obligations":[
                {"id":"sensor:ripr","result":{"unavailable":"analyzer_unavailable"}},
                {"id":"sensor:fmt","result":"violation"}
            ]
        });
        let mut text = String::new();
        render_shadow_result(
            &mut text,
            &records,
            &BTreeMap::new(),
            Some((1, "TypeScript")),
        );
        assert_eq!(
            text,
            concat!(
                "- Shadow CI `FAIL` · review `not_proven` (`review/finalized_outcome.json`)\n",
                "  - Required `sensor:fmt` · `violation` (`#/obligations/1`)\n",
                "  - Required `sensor:ripr` · `analyzer_unavailable` (`#/obligations/0`)\n",
                "    - At least 1 unsuppressed exposure gap. RIPR skipped TypeScript. The sensor completed with partial coverage. Recheck this diff with the skipped analyzers enabled (`sensors/ripr/gate-decision.json#/preview_skipped`).\n"
            )
        );
    }

    #[test]
    fn shadow_summary_keeps_the_failing_receipt_before_missing_obligations() {
        use serde_json::json;
        let mut records = vec![json!({"id":"proof:build","result":{"unavailable":"timed_out"}}); 7];
        records.push(json!({"id":"sensor:fmt","result":"violation"}));
        let mut text = String::new();
        render_shadow_result(
            &mut text,
            &json!({"ci_evidence_result":"fail","review_result":"disabled","obligations":records}),
            &BTreeMap::new(),
            None,
        );
        assert!(text.starts_with("- Shadow CI `FAIL` · review `disabled`"));
        assert!(text.contains("Required `sensor:fmt` · `violation` (`#/obligations/7`)"));
        assert_eq!(text.matches("timed_out").count(), 4);
        assert!(text.contains("3 more Required results"));
        assert!(!text.contains("#/obligations/4"));
    }

    /// Preserve the historical gate-only format in compatibility tests.
    /// The modern format requires the retained proof sources as well.
    pub(crate) fn write_pre_transaction_gate_fixture(out: &Path) -> Result<serde_json::Value> {
        let gate_path = out.join("review/gate_outcome.json");
        let mut legacy: serde_json::Value = serde_json::from_slice(&fs::read(&gate_path)?)?;
        let fields = legacy.as_object_mut().context("gate fields")?;
        for field in [
            "code_gate_result",
            "prepared_delivery",
            "delivery_result",
            "delivery_attempt",
            "delivery_reason",
            "delivery_receipt_sha256",
            "delivery_review_sha256",
        ] {
            fields.remove(field);
        }
        fs::write(gate_path, serde_json::to_vec(&legacy)?)?;
        Ok(legacy)
    }

    pub(crate) fn bind_gate_fixture(out: &Path) -> Result<String> {
        use crate::revision_identity::{CommitTree, ReviewSemantics, RevisionIdentity};
        let base = CommitTree::new("base", &"1".repeat(40), &"2".repeat(40))?;
        let head = CommitTree::new("head", &"3".repeat(40), &"4".repeat(40))?;
        let identity = RevisionIdentity::new(
            base,
            head.clone(),
            head,
            None,
            ReviewSemantics::CandidateHead,
            &RevisionIdentity::changed_paths_digest(["src/lib.rs"]),
            &RevisionIdentity::diff_digest(b"fixture"),
        )?;
        let admission = crate::revision_admission::RevisionAdmission {
            schema: crate::revision_admission::REVISION_ADMISSION_SCHEMA.to_owned(),
            identity_canonical: identity.canonical_form(),
            identity_digest: identity.identity_digest(),
            semantics: "candidate_head".to_owned(),
            reviewed_commit_oid: "3".repeat(40),
            pr_head_commit: None,
            worktree_dirty: false,
        };
        fs::create_dir_all(out.join("input"))?;
        fs::write(
            out.join("input/revision-admission.json"),
            serde_json::to_vec(&admission)?,
        )?;
        let path = out.join("review/gate_outcome.json");
        let mut gate: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
        gate["revision"] = serde_json::to_value(crate::RevisionRef::from_admission(&admission))?;
        fs::write(path, serde_json::to_vec(&gate)?)?;
        Ok(admission.identity_digest)
    }

    #[test]
    fn bound_gate_fixture_joins_canonical_admission() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let out = temp.path();
        fs::create_dir_all(out.join("review"))?;
        fs::write(
            out.join("review/gate_outcome.json"),
            r#"{"schema":"ub-review.gate_outcome.v1","conclusion":"pass","reasons":[]}"#,
        )?;
        let digest = bind_gate_fixture(out)?;
        let admission: crate::revision_admission::RevisionAdmission =
            serde_json::from_slice(&fs::read(out.join("input/revision-admission.json"))?)?;
        let canonical = admission.validate()?;
        assert_eq!(admission.semantics, "candidate_head");
        assert!(canonical.canonical_form().contains("\nmerge=-\n"));
        assert_eq!(canonical.revision_ref().reviewed_commit, "3".repeat(40));
        let changed_paths =
            crate::revision_identity::RevisionIdentity::changed_paths_digest(["src/lib.rs"]);
        assert!(
            canonical
                .canonical_form()
                .contains(&format!("\nchanged_paths={changed_paths}\n"))
        );
        assert_eq!(
            canonical.revision_ref(),
            crate::RevisionRef::from_admission(&admission)
        );
        assert_eq!(digest, canonical.identity_digest());
        let (_, gate, _) = read_gate_outcome(out).map_err(anyhow::Error::msg)?;
        assert_eq!(gate.conclusion.as_deref(), Some("pass"));

        let path = out.join("review/gate_outcome.json");
        let mut gate: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
        gate["revision"]["reviewed_commit"] = serde_json::json!("f".repeat(40));
        fs::write(&path, serde_json::to_vec(&gate)?)?;
        assert!(read_gate_outcome(out).is_err());
        Ok(())
    }

    #[test]
    fn bound_gate_fixture_propagates_admission_write_failure() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let out = temp.path();
        let admission_path = out.join("input/revision-admission.json");
        fs::create_dir_all(&admission_path)?;
        fs::create_dir_all(out.join("review"))?;
        fs::write(
            out.join("review/gate_outcome.json"),
            r#"{"schema":"ub-review.gate_outcome.v1","conclusion":"pass","reasons":[]}"#,
        )?;
        let error = bind_gate_fixture(out)
            .err()
            .context("writing an admission over a directory must fail")?;
        assert!(
            error.downcast_ref::<std::io::Error>().is_some(),
            "{error:#}"
        );
        assert!(admission_path.is_dir());
        Ok(())
    }

    #[test]
    fn review_metrics_summary_rejects_unsupported_schema_versions() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let out = temp.path();
        fs::create_dir_all(out.join("review"))?;
        let path = out.join("review/metrics.json");
        fs::write(
            out.join("review/gate_outcome.json"),
            r#"{"schema":"ub-review.gate_outcome.v1","conclusion":"pass","reasons":[]}"#,
        )?;
        let mut metrics = serde_json::json!({
            "schema_version": 1,
            "wall_clock_seconds": 42,
            "github_review_comments": 7
        });
        fs::write(&path, serde_json::to_vec(&metrics)?)?;
        bind_gate_fixture(out)?;
        let mut valid = String::new();
        render_review_efficiency_section(&mut valid, out);
        assert!(!valid.contains("Review metrics: unavailable"), "{valid}");
        assert!(valid.contains("- Inline comments: `7/0`"), "{valid}");

        for version in [
            serde_json::json!(2),
            serde_json::json!("1"),
            serde_json::Value::Null,
        ] {
            metrics["schema_version"] = version;
            fs::write(&path, serde_json::to_vec(&metrics)?)?;
            let mut summary = String::new();
            render_review_efficiency_section(&mut summary, out);
            assert!(summary.contains("Review metrics: unavailable"), "{summary}");
            assert!(
                summary.contains("- Compatibility Gate: `pass`"),
                "{summary}"
            );
            assert!(!summary.contains("Inline comments: `7"), "{summary}");
        }
        metrics
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("metrics fixture is not an object"))?
            .remove("schema_version");
        fs::write(&path, serde_json::to_vec(&metrics)?)?;
        let mut summary = String::new();
        render_review_efficiency_section(&mut summary, out);
        assert!(summary.contains("Review metrics: unavailable"), "{summary}");
        fs::write(
            &path,
            r#"{"schema_version":2,"schema_version":1,"github_review_comments":7}"#,
        )?;
        let mut summary = String::new();
        render_review_efficiency_section(&mut summary, out);
        assert!(summary.contains("Review metrics: unavailable"), "{summary}");

        Ok(())
    }

    #[test]
    fn configured_required_proof_summary_retains_gate_accounting() -> Result<()> {
        use crate::tests::{test_plan, test_proof_receipt, test_run_args, test_terminal_state};

        for (result, command_status, blocking, expected_gate, expected_counts, incomplete) in [
            (
                "head_passed",
                "passed",
                false,
                "pass",
                "`1/1` passed (`0` failed, `0` skipped)",
                false,
            ),
            (
                "skipped_budget",
                "skipped",
                false,
                "pass",
                "`0/1` passed (`0` failed, `1` skipped)",
                true,
            ),
            (
                "skipped_profile",
                "skipped",
                true,
                "fail",
                "`0/1` passed (`0` failed, `1` skipped)",
                true,
            ),
            (
                "missing",
                "skipped",
                false,
                "pass",
                "`0/1` passed (`0` failed, `1` skipped)",
                true,
            ),
            (
                "head_failed",
                "failed",
                false,
                "fail",
                "`0/1` passed (`1` failed, `0` skipped)",
                true,
            ),
            (
                "timed_out",
                "timed_out",
                false,
                "fail",
                "`0/1` passed (`1` failed, `0` skipped)",
                true,
            ),
        ] {
            let temp = tempfile::tempdir()?;
            let out = temp.path();
            fs::create_dir_all(out.join("review"))?;
            fs::write(out.join("review/metrics.json"), "{}")?;
            let mut args = test_run_args(out.to_path_buf());
            args.mode = RunMode::IntelligentCi;
            let mut config = Config::default();
            config.gate.blocking.required_proof_unproven = blocking;
            let request = ProofRequest {
                schema: "ub-review.proof_request.v1".to_owned(),
                id: "configured-check".to_owned(),
                lane: "intelligent-ci-policy".to_owned(),
                requested_by: vec!["proof-policy:cargo-check".to_owned()],
                command: "cargo check --workspace --locked".to_owned(),
                reason: "Required check".to_owned(),
                cost: "focused-build".to_owned(),
                timeout_sec: 300,
                required: true,
                status: "requested".to_owned(),
            };
            let mut receipt = test_proof_receipt(result, command_status);
            receipt.request_ids = vec![request.id.clone()];
            let receipts = if result == "missing" {
                vec![]
            } else {
                vec![receipt]
            };
            let gate = crate::gate::build_gate_outcome(crate::gate::GateOutcomeInput {
                args: &args,
                config: &config,
                tool_gate_outcomes: &[],
                plan: &test_plan(vec![]),
                terminal_state: &test_terminal_state("sufficient"),
                proof_requests: &[request],
                proof_receipts: &receipts,
                missing_or_failed_sensor_evidence: &[],
                missing_or_failed_model_evidence: &[],
                reporter_gate: crate::ReporterGateInput::Absent,
                planner_portfolio: None,
                admitted_revision: None,
            });
            assert_eq!(gate.conclusion, expected_gate, "{result}");
            fs::write(
                out.join("review/gate_outcome.json"),
                serde_json::to_vec(&gate)?,
            )?;
            bind_gate_fixture(out)?;
            // The modern gate on its own is not a completed proof packet.
            let mut incomplete_packet = String::new();
            render_review_efficiency_section(&mut incomplete_packet, out);
            assert!(incomplete_packet.contains("Gate: unavailable"));
            assert!(!incomplete_packet.contains("Configured Required proofs:"));
            // Preserve the pre-transaction v1 gate accounting contract.
            let expected = write_pre_transaction_gate_fixture(out)?;
            let (gate, admission, evidence) = read_gate_outcome(out).map_err(anyhow::Error::msg)?;
            assert_eq!(gate, expected);
            assert_eq!(
                evidence.render(&mut String::new(), out, &admission, &gate),
                ProofSummary::Admitted(None)
            );
            let mut summary = String::new();
            render_review_efficiency_section(&mut summary, out);
            assert!(
                summary.contains(&format!("- Compatibility Gate: `{expected_gate}`")),
                "{summary}"
            );
            assert!(
                summary.contains(&format!("Configured Required proofs: {expected_counts}")),
                "{result}: {summary}"
            );
            assert_eq!(
                summary.contains("Required proof evidence is incomplete"),
                incomplete,
                "{summary}"
            );
            if incomplete {
                assert!(
                    summary.contains(
                        "A skipped or missing proof supplies no passing execution evidence"
                    ),
                    "{summary}"
                );
                assert!(summary.contains("review/proof_requests.json"), "{summary}");
                assert!(summary.contains("review/proof_receipts.json"), "{summary}");
            }
            assert!(!summary.contains("Required planner proofs:"), "{summary}");
        }

        Ok(())
    }

    #[test]
    fn unsafe_review_evidence_sections_preserve_exact_availability() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let out = temp.path();
        let sensor = crate::tests::sensor_plan("unsafe-review", "unsafe-review", true);
        let plan = crate::tests::test_plan(vec![sensor.clone()]);
        write_sensor_status(
            out,
            &sensor,
            SensorStatusWrite {
                status: "ok",
                argv: &["unsafe-review".to_owned()],
                duration_ms: 10,
                reason: "completed",
                exit_code: Some(0),
                timed_out: false,
            },
        )?;
        let mut missing = String::new();
        render_evidence_sections(&mut missing, out, &plan);
        assert_eq!(
            missing,
            concat!(
                "\n## Available evidence\n\n",
                "- No sensor evidence completed successfully.\n",
                "\n## Missing evidence\n\n",
                "- unsafe-review artifact-gap; unsafe/native reviewability packet unavailable; ",
                "reason: unsafe-review-gate.json absent; structured evidence unavailable.\n"
            )
        );

        let structured = out
            .join("sensors/unsafe-review")
            .join(UNSAFE_REVIEW_OUTPUT_SUBDIR);
        fs::create_dir_all(&structured)?;
        fs::write(
            structured.join("unsafe-review-gate.json"),
            r#"{"schema_version":"unsafe-review-gate/v1","status":"advisory","artifacts":{"comment_plan":"comment-plan.json"}}"#,
        )?;
        fs::write(
            structured.join("comment-plan.json"),
            r#"{"schema_version":"0.1","comments":[]}"#,
        )?;
        let mut available = String::new();
        render_evidence_sections(&mut available, out, &plan);
        assert_eq!(
            available,
            concat!(
                "\n## Available evidence\n\n",
                "- unsafe-review ran; unsafe/native reviewability packet available.\n",
                "\n## Missing evidence\n\n",
                "- No planned sensor evidence is currently missing.\n"
            )
        );

        // An ordinary successful sensor needs no unsafe-review artifacts.
        let tokmd = crate::tests::sensor_plan("tokmd", "tokmd", true);
        write_sensor_status(
            out,
            &tokmd,
            SensorStatusWrite {
                status: "ok",
                argv: &["tokmd".to_owned()],
                duration_ms: 10,
                reason: "completed",
                exit_code: Some(0),
                timed_out: false,
            },
        )?;
        let mut ordinary = String::new();
        render_evidence_sections(&mut ordinary, out, &crate::tests::test_plan(vec![tokmd]));
        assert_eq!(
            ordinary,
            concat!(
                "\n## Available evidence\n\n",
                "- tokmd ran; deterministic repository/diff packet available.\n",
                "\n## Missing evidence\n\n",
                "- No planned sensor evidence is currently missing.\n"
            )
        );
        Ok(())
    }

    #[test]
    fn unproven_tasks_remain_visible_with_partial_telemetry_and_mixed_results() {
        let gate = serde_json::json!({
            "revision":{"digest":"abc123"},
            "planner_required_proofs":{"total":2,"proven":1,"unproven":1,"unproven_tasks":[{
                "task_id":"outstanding","kind":"focused-test","status":"skipped","reason":"time",
                "request_ids":["request-one"],"receipt_ids":[],"receipts_present":false
            }]}
        });
        let admitted = crate::gate::GateCheckOutcome {
            schema: None,
            conclusion: Some("pass".to_owned()),
            reasons: Vec::new(),
        };
        let mut text = String::new();
        render_compatibility_gate(&mut text, &admitted, &gate, ProofSummary::Partial);
        assert!(!text.contains("`1/2` proven"));
        assert_eq!(text.matches("Required planner proof unproven:").count(), 1);
        assert!(text.contains("`outstanding` (focused-test, skipped)"));
        assert!(
            text.contains("requests: request-one; satisfying receipts: none; revision `abc123`")
        );
        text.clear();
        render_compatibility_gate(&mut text, &admitted, &gate, ProofSummary::Invalid);
        assert!(!text.contains("`outstanding`"));
        assert!(!text.contains("`pass`"));
    }

    #[test]
    fn configured_required_proof_summary_distinguishes_unknown_and_empty() {
        for accounting in [
            serde_json::Value::Null,
            serde_json::json!({}),
            serde_json::json!({"matched": 1, "passed": 0, "failed": 0}),
            serde_json::json!({"matched": 1, "passed": "hostile\n[link](url)", "failed": 0, "skipped": 1}),
            serde_json::json!({"matched": 0, "passed": 1, "failed": 0, "skipped": 0}),
            serde_json::json!({"matched": 1, "passed": u64::MAX, "failed": 2, "skipped": 0}),
        ] {
            let mut summary = String::new();
            render_configured_required_proofs(
                &mut summary,
                &serde_json::json!({"required_proof": accounting}),
            );
            assert_eq!(
                summary,
                "- Configured Required proofs: accounting unavailable (`review/gate_outcome.json`); qualification cannot be inferred.\n"
            );
        }
        let mut legacy = String::new();
        render_configured_required_proofs(&mut legacy, &serde_json::json!({}));
        assert!(legacy.contains("accounting unavailable"));
        let mut empty = String::new();
        render_configured_required_proofs(
            &mut empty,
            &serde_json::json!({"required_proof": {"matched": 0, "passed": 0, "failed": 0, "skipped": 0}}),
        );
        assert!(empty.contains("`0/0` passed (`0` failed, `0` skipped)"));
        assert!(!empty.contains("evidence is incomplete"));
    }

    #[test]
    fn lane_packet_model_display_resolves_encoded_hostile_lane_id() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let out = temp.path();
        fs::create_dir_all(out.join("lanes"))?;
        let lane = "../foo/bar é";
        let encoded = sanitize_artifact_name(lane);
        fs::write(
            out.join("lanes").join(format!("{encoded}.md")),
            "# Lane: hostile\n\nModel: `test-model`\n",
        )?;

        assert_eq!(
            lane_packet_model_display(out, lane).as_deref(),
            Some("test-model")
        );
        assert_eq!(
            fs::read_to_string(out.join("lanes").join("~2E~2E~2Ffoo~2Fbar~20~C3~A9.md"))?,
            "# Lane: hostile\n\nModel: `test-model`\n"
        );
        assert!(!out.join("foo").exists());
        assert_eq!(lane_packet_model_display(out, "missing/lane"), None);
        Ok(())
    }

    #[test]
    fn lane_packet_model_display_returns_none_for_missing_packet() -> Result<()> {
        let temp = tempfile::tempdir()?;
        assert_eq!(lane_packet_model_display(temp.path(), "missing/lane"), None);
        Ok(())
    }

    /// F5 portfolio-to-summary consistency: the rendered summary retains
    /// the deferred required task's identities, verbatim reason, receipt
    /// absence, and the exact revision digest from the gate artifact.
    #[test]
    fn deferred_required_planner_proof_reaches_summary_with_digest() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let out = temp.path();
        fs::create_dir_all(out.join("review"))?;
        fs::write(out.join("review/metrics.json"), "{}")?;
        let digest = "66e7daf76a735dc2678f4889523cd86d3dd41b1cca9976c83053c2d032322ed3";
        let gate = serde_json::json!({
            "schema": "ub-review.gate_outcome.v1",
            "conclusion": "pass",
            "reasons": [],
            "required_proof": {"matched": 0, "passed": 0, "failed": 0, "skipped": 0},
            "planner_required_proofs": {
                "denominator": "required planner proof portfolio tasks",
                "gate_required_requests": 0,
                "total": 1,
                "proven": 0,
                "unproven": 1,
                "unproven_tasks": [{
                    "task_id": "proof-red-green-b27777653387",
                    "kind": "focused-red-green",
                    "status": "deferred_by_safe_wind_down",
                    "reason": "required floor could not fit inside the remaining safe proof budget",
                    "request_ids": [
                        "proof-intent-c763f38728d999cd",
                        "proof-intent-48940c2f9ea4a58c"
                    ],
                    "receipt_ids": [],
                    "receipts_present": false
                }]
            },
            "revision": {"digest": digest, "semantics": "merge_result", "reviewed_commit": "5137d8e5"}
        });
        fs::write(
            out.join("review/gate_outcome.json"),
            serde_json::to_vec_pretty(&gate)?,
        )?;
        let digest = bind_gate_fixture(out)?;
        let mut summary = String::new();
        render_review_efficiency_section(&mut summary, out);
        for needle in [
            "proof-red-green-b27777653387",
            "proof-intent-c763f38728d999cd",
            "proof-intent-48940c2f9ea4a58c",
            "required floor could not fit inside the remaining safe proof budget",
            "receipts: none",
            digest.as_str(),
        ] {
            assert!(summary.contains(needle), "missing {needle}:\n{summary}");
        }
        assert!(!summary.contains("satisfied"), "{summary}");
        Ok(())
    }

    /// Portfolio text is untrusted: a crafted task id/reason carrying
    /// backticks, pipes, brackets, newlines, and a link/image injection
    /// must render only in escaped form, never as live Markdown.
    #[test]
    fn hostile_planner_fields_render_escaped_not_live() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let out = temp.path();
        fs::create_dir_all(out.join("review"))?;
        fs::write(out.join("review/metrics.json"), "{}")?;
        let gate = serde_json::json!({
            "schema": "ub-review.gate_outcome.v1",
            "conclusion": "pass",
            "reasons": [],
            "planner_required_proofs": {
                "denominator": "required planner proof portfolio tasks",
                "gate_required_requests": 0,
                "total": 1,
                "proven": 0,
                "unproven": 1,
                "unproven_tasks": [{
                    "task_id": "task-`x` | y",
                    "kind": "focused-red-green",
                    "status": "deferred_by_safe_wind_down",
                    "reason": "budget blew](https://evil) ![pwn](https://evil/img)\n`code` | led \\ *_#~<>+\r tail",
                    "request_ids": ["req-`z`"],
                    "receipt_ids": [],
                    "receipts_present": false
                }]
            },
            "revision": {"digest": "abc123", "semantics": "merge_result", "reviewed_commit": "c"}
        });
        fs::write(
            out.join("review/gate_outcome.json"),
            serde_json::to_vec_pretty(&gate)?,
        )?;
        bind_gate_fixture(out)?;
        let mut summary = String::new();
        render_review_efficiency_section(&mut summary, out);
        // Inline-code fields: backticks become quotes, pipes stay literal
        // inside the code span.
        assert!(summary.contains("`task-'x' | y`"), "{summary}");
        assert!(summary.contains("req-'z'"), "{summary}");
        // No raw link/image constructs survive anywhere in the task line.
        assert!(!summary.contains("](https://evil)"), "{summary}");
        assert!(!summary.contains("![pwn]"), "{summary}");
        // The reason renders backslash-escaped: brackets, parens, bang,
        // backticks, and pipes cannot form Markdown.
        assert!(
            summary.contains("budget blew\\]\\(https://evil\\)"),
            "{summary}"
        );
        assert!(summary.contains("\\!\\[pwn\\]"), "{summary}");
        assert!(summary.contains("\\`code\\` \\| led"), "{summary}");
        // The embedded newline collapsed to a space; the reason stays on
        // its single summary line.
        assert!(summary.contains("img\\) \\`code\\`"), "{summary}");
        // Every remaining escape arm renders literally: backslash, star,
        // underscore, hash, tilde, and angles; `+` stays raw mid-line and
        // the CR collapses into the single space before `tail`.
        assert!(
            summary.contains("led \\\\ \\*\\_\\#\\~\\<\\>+ tail"),
            "{summary}"
        );
        Ok(())
    }

    /// Absent accounting counters default to zero rather than failing the
    /// render: the aggregate line pins the exact `0/0` / `0` unproven text.
    #[test]
    fn planner_accounting_defaults_render_as_zero() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let out = temp.path();
        fs::create_dir_all(out.join("review"))?;
        fs::write(out.join("review/metrics.json"), "{}")?;
        let gate = serde_json::json!({
            "schema": "ub-review.gate_outcome.v1",
            "conclusion": "pass",
            "reasons": [],
            "planner_required_proofs": {
                "denominator": "required planner proof portfolio tasks",
                "gate_required_requests": 0,
                "unproven_tasks": []
            },
            "revision": {"digest": "abc123", "semantics": "merge_result", "reviewed_commit": "c"}
        });
        fs::write(
            out.join("review/gate_outcome.json"),
            serde_json::to_vec_pretty(&gate)?,
        )?;
        bind_gate_fixture(out)?;
        let mut summary = String::new();
        render_review_efficiency_section(&mut summary, out);
        assert!(summary.contains("`0/0` proven (`0` unproven"), "{summary}");
        Ok(())
    }
}
