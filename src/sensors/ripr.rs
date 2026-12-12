//! ripr gate-receipt detail: the second bounded pass and the pure
//! projection behind sensors/ripr/exposure-gaps.json (#347).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::*;

mod input;

/// Read the projection inputs without allocating ripr's per-probe assertion
/// index. Only the original raw files carry the full analyzer report.
fn read_ripr_exposure_gap_details(path: &Path) -> Result<serde_json::Value> {
    let report = input::read_report(path)?;
    ripr_exposure_gap_details_from_value(&report)
}

/// Project pinned ripr 0.10.0's full `--format json` output into complete raw,
/// pre-policy gap detail. The badge receipt remains the sole source of the
/// suppression partition and strict-zero decision (#873).
pub(crate) fn ripr_exposure_gap_details_from_value(
    value: &serde_json::Value,
) -> Result<serde_json::Value> {
    let input::GapSet { raw_count, gaps } = input::validated_gaps(value)?;
    let clip = |text: &str, max: usize| -> String {
        if text.len() <= max {
            text.to_owned()
        } else {
            let mut end = max;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            format!("{}...", &text[..end])
        }
    };
    let total = gaps.len();
    let entries: Vec<serde_json::Value> = gaps
        .iter()
        .enumerate()
        .map(|(index, finding)| {
            let probe = finding.get("probe");
            let field = |outer: Option<&serde_json::Value>, key: &str| -> String {
                outer
                    .and_then(|value| value.get(key))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            let stage = |key: &str| -> String {
                clip(
                    finding
                        .get("ripr")
                        .and_then(|value| value.get(key))
                        .and_then(|value| value.get("summary"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default(),
                    300,
                )
            };
            let line = probe
                .and_then(|value| value.get("line"))
                .and_then(serde_json::Value::as_u64);
            let file = field(probe, "file");
            serde_json::json!({
                "id": field(Some(finding), "id"),
                "classification": field(Some(finding), "classification"),
                "exposure_gap_class": field(Some(finding), "classification"),
                "family": field(probe, "family"),
                "file": file,
                "path": file,
                "line": line,
                "range": {
                    "start_line": line,
                    "end_line": line,
                },
                "expression": clip(&field(probe, "expression"), 200),
                "artifact_pointer": format!("sensors/ripr/exposure-gaps.json#/entries/{index}"),
                "reach": stage("reach"),
                "discriminate": stage("discriminate"),
            })
        })
        .collect();
    Ok(serde_json::json!({
        "schema": RIPR_EXPOSURE_GAPS_V3_SCHEMA,
        "status": "ok",
        "semantics": "raw_pre_policy",
        "policy_authority": "sensors/ripr/gate-decision.json",
        "raw_outputs": {
            "stdout": "sensors/ripr/exposure-gaps.ripr.stdout",
            "stderr": "sensors/ripr/exposure-gaps.ripr.stderr",
        },
        "source": {
            "tool": "ripr",
            "schema_version": "0.2",
            "mode": "ready",
        },
        "total_raw_findings": raw_count,
        "total_raw_gap_findings": total,
        "entries": entries,
    }))
}

/// Run the second, detail-producing ripr pass and persist
/// `sensors/ripr/exposure-gaps.json`. A failed tool or invalid report becomes
/// a `detail_unavailable` receipt. Stale outputs and unconfirmed process
/// completion must still propagate to the sensor.
pub(crate) fn write_ripr_exposure_gap_details(
    root: &Path,
    dir: &Path,
    command: &str,
    timeout_sec: u64,
    observe_process: &mut dyn FnMut(CommandProcessObservation),
) -> Result<()> {
    write_ripr_exposure_gap_details_with_runner(
        root,
        dir,
        command,
        timeout_sec,
        observe_process,
        &mut |root, argv, env, timeout_sec, stdout_path, stderr_path, observer| {
            run_sensor_command_to_files_with_spawn_observer(
                root,
                argv,
                env,
                timeout_sec,
                stdout_path,
                stderr_path,
                observer,
            )
        },
    )
}

type RiprCommandRunner<'a> = dyn FnMut(
        &Path,
        &[String],
        &BTreeMap<String, String>,
        u64,
        &Path,
        &Path,
        &mut dyn FnMut(CommandProcessObservation),
    ) -> Result<CommandStatus>
    + 'a;

fn write_ripr_exposure_gap_details_with_runner(
    root: &Path,
    dir: &Path,
    command: &str,
    timeout_sec: u64,
    observe_process: &mut dyn FnMut(CommandProcessObservation),
    run_command: &mut RiprCommandRunner<'_>,
) -> Result<()> {
    let artifact_path = dir.join("exposure-gaps.json");
    let raw_stdout_path = dir.join("exposure-gaps.ripr.stdout");
    let raw_stderr_path = dir.join("exposure-gaps.ripr.stderr");
    let stdout_path = dir.join("exposure-gaps.stdout.tmp");
    let stderr_path = dir.join("exposure-gaps.stderr.tmp");
    // A retry cannot inherit an earlier successful projection. Unlink known
    // outputs before creating files so stale hard links cannot be truncated.
    for path in [
        &artifact_path,
        &raw_stdout_path,
        &raw_stderr_path,
        &stdout_path,
        &stderr_path,
    ] {
        remove_stale_file(path)?;
    }
    // Sidecars are part of the v3 contract even when detail fails before
    // producing output; empty files preserve that absence explicitly.
    fs::File::create_new(&raw_stdout_path).context("initialize raw ripr stdout")?;
    fs::File::create_new(&raw_stderr_path).context("initialize raw ripr stderr")?;
    let argv = vec![
        command.to_owned(),
        "check".to_owned(),
        "--root".to_owned(),
        root.display().to_string(),
        "--diff".to_owned(),
        sensor_run_input_path(dir, "diff.patch"),
        "--mode".to_owned(),
        "ready".to_owned(),
        "--format".to_owned(),
        "json".to_owned(),
    ];
    let mut completion_unconfirmed = false;
    let result = run_command(
        root,
        &argv,
        &BTreeMap::new(),
        timeout_sec,
        &stdout_path,
        &stderr_path,
        &mut |observation| {
            if observation == CommandProcessObservation::CompletionUnconfirmed {
                completion_unconfirmed = true;
            }
            observe_process(observation);
        },
    );
    // The subprocess could still be writing. Even a successful exit report
    // cannot authorize promoting these captures after an unconfirmed wait.
    if completion_unconfirmed {
        let _ = fs::remove_file(&stdout_path);
        let _ = fs::remove_file(&stderr_path);
        result.context("ripr detail subprocess completion remains unconfirmed")?;
        bail!("ripr detail subprocess completion remains unconfirmed");
    }
    let detail_result = result.and_then(|result| {
        // Promote the finished captures within the same directory, even on
        // a nonzero exit. The report can be several GiB.
        fs::rename(&stdout_path, &raw_stdout_path).context("preserve raw ripr stdout")?;
        fs::rename(&stderr_path, &raw_stderr_path).context("preserve raw ripr stderr")?;
        if result.timed_out || !result.success {
            bail!(
                "detail pass {}: {}",
                if result.timed_out {
                    "timed out"
                } else {
                    "failed"
                },
                result.reason
            );
        }
        read_ripr_exposure_gap_details(&raw_stdout_path)
    });
    let detail = detail_result.unwrap_or_else(|err| {
        serde_json::json!({
            "schema": RIPR_EXPOSURE_GAPS_V3_SCHEMA,
            "status": "detail_unavailable",
            "error": format!("{err:#}"),
            "semantics": "raw_pre_policy",
            "policy_authority": "sensors/ripr/gate-decision.json",
            "raw_outputs": {
                "stdout": "sensors/ripr/exposure-gaps.ripr.stdout",
                "stderr": "sensors/ripr/exposure-gaps.ripr.stderr",
            },
        })
    });
    let _ = fs::remove_file(&stdout_path);
    let _ = fs::remove_file(&stderr_path);
    match serde_json::to_vec_pretty(&detail) {
        Ok(bytes) => {
            if let Err(err) = fs::write(&artifact_path, bytes) {
                eprintln!("ripr exposure-gap detail write failed (tolerated): {err:#}");
            }
        }
        Err(err) => {
            eprintln!("ripr exposure-gap detail serialize failed (tolerated): {err:#}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use anyhow::{Context as _, Result, ensure};

    use super::input::read_projection_fields;
    use crate::{CommandProcessObservation, CommandStatus};
    use serde_json::json;
    use std::io::BufReader;

    #[test]
    fn preserves_projection_fields_and_drops_repeated_metadata_at_any_buffer_boundary() -> Result<()>
    {
        let expected = json!({
            "schema_version": "0.2", "tool": "ripr", "mode": "ready",
            "summary": {"findings": 2},
            "findings": [
                {
                    "id": "known", "classification": "weakly_exposed",
                    "probe": {"file": "./src/lib.rs", "line": 34, "family": "match_arm",
                              "expression": "分岐 => 42"},
                    "ripr": {"reach": {"summary": "reached"}, "discriminate": {"summary": "weak"}}
                },
                {"id": "other", "classification": "exposed", "probe": {"file": "ok.rs", "line": 1}}
            ]
        });
        let mut raw = expected.clone();
        raw["root"] = json!("./");
        raw["preview_languages"] = json!([null, false, -1, 5, 1.25, {"x":"🦀"}]);
        raw["findings"][0]["assertion_texts"] = json!({"1": "a\\b\"c\n".repeat(1024)});
        raw["findings"][1]["assertion_texts"] = json!({"2": "ignore the nested findings name"});
        raw["findings"][1]["findings"] = json!(true);
        let bytes = serde_json::to_vec(&raw)?;
        for size in [1, 17, 4096] {
            let fields = read_projection_fields(BufReader::with_capacity(size, bytes.as_slice()))?;
            assert_eq!(fields, expected);
            assert_eq!(
                super::ripr_exposure_gap_details_from_value(&fields)?,
                super::ripr_exposure_gap_details_from_value(&raw)?
            );
        }
        Ok(())
    }

    #[test]
    fn non_projected_fields_cannot_hide_malformed_json() {
        let deep = format!("{}{}", "[".repeat(150), "]".repeat(150));
        for invalid in [
            b"\"\xff\"".as_slice(),
            br#""\uD800""#,
            br#""\q""#,
            br#"{"unterminated": ["#,
            b"1e9999",
            deep.as_bytes(),
        ] {
            for (before, after) in [
                (br#"{"other":"#.as_slice(), b"}".as_slice()),
                (br#"{"findings":[{"assertion_texts":{"1":"#, b"}}]}"),
            ] {
                let input = [before, invalid, after].concat();
                assert!(
                    read_projection_fields(input.as_slice()).is_err(),
                    "{input:?}"
                );
            }
        }
        for invalid in [b"{} trailing".as_slice(), br#"{"findings":[1]}"#, b"[]"] {
            assert!(read_projection_fields(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn ripr_exposure_gap_detail_pass_failure_writes_detail_unavailable() -> Result<()> {
        // The detail pass is infallible by design: a failing second pass
        // (here: a diff path that does not exist) must write a
        // detail_unavailable artifact naming the error, never alter the
        // sensor outcome, and never leave tmp capture files behind.
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("sensors/ripr");
        std::fs::create_dir_all(&dir)?;
        super::write_ripr_exposure_gap_details(
            temp.path(),
            &dir,
            "ub-review-test-missing-ripr",
            30,
            &mut |_| {},
        )?;
        let detail: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("exposure-gaps.json"))?)?;
        assert_eq!(detail["schema"], "ub-review.ripr_exposure_gaps.v3");
        assert_eq!(detail["status"], "detail_unavailable");
        assert!(
            detail["error"]
                .as_str()
                .is_some_and(|error| !error.is_empty()),
            "error names the failure: {detail}"
        );
        assert!(detail.get("total_raw_gap_findings").is_none());
        assert!(detail.get("entries").is_none());
        assert!(!dir.join("exposure-gaps.stdout.tmp").exists());
        assert!(!dir.join("exposure-gaps.stderr.tmp").exists());
        Ok(())
    }

    #[test]
    fn ripr_detail_unconfirmed_completion_propagates_to_the_sensor() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("sensors/ripr");
        std::fs::create_dir_all(&dir)?;
        for reports_success in [false, true] {
            std::fs::write(dir.join("exposure-gaps.json"), r#"{"status":"ok"}"#)?;
            let mut observations = Vec::new();
            let mut run_command = |_root: &Path,
                                   _argv: &[String],
                                   _env: &BTreeMap<String, String>,
                                   _timeout_sec: u64,
                                   stdout_path: &Path,
                                   stderr_path: &Path,
                                   observe_process: &mut dyn FnMut(CommandProcessObservation)|
             -> Result<CommandStatus> {
                observe_process(CommandProcessObservation::Spawned);
                std::fs::write(stdout_path, "possibly incomplete")?;
                std::fs::write(stderr_path, "partial diagnostic")?;
                observe_process(CommandProcessObservation::CompletionUnconfirmed);
                if reports_success {
                    return Ok(CommandStatus {
                        exit_code: Some(0),
                        timed_out: false,
                        success: true,
                        reason: "completed".to_owned(),
                        duration_ms: 1,
                    });
                }
                Err(anyhow::anyhow!("injected unconfirmed detail completion"))
            };

            let result = super::write_ripr_exposure_gap_details_with_runner(
                temp.path(),
                &dir,
                "ripr",
                30,
                &mut |event| observations.push(event),
                &mut run_command,
            );

            let error = result
                .err()
                .context("unconfirmed detail completion must propagate")?;
            assert_eq!(
                error.to_string(),
                "ripr detail subprocess completion remains unconfirmed"
            );
            if !reports_success {
                ensure!(format!("{error:#}").contains("injected unconfirmed detail completion"));
            }
            ensure!(
                observations
                    == [
                        CommandProcessObservation::Spawned,
                        CommandProcessObservation::CompletionUnconfirmed,
                    ]
            );
            ensure!(!dir.join("exposure-gaps.json").exists());
            for stream in ["stdout", "stderr"] {
                assert!(!dir.join(format!("exposure-gaps.{stream}.tmp")).exists());
                assert!(
                    std::fs::read(dir.join(format!("exposure-gaps.ripr.{stream}")))?.is_empty()
                );
            }
        }
        Ok(())
    }

    #[test]
    fn ripr_exposure_gap_details_project_filter_cap_and_unavailable_shape() -> Result<()> {
        let finding = |id: &str, class: &str| {
            serde_json::json!({
                "id": id,
                "classification": class,
                "probe": {
                    "family": "call_deletion",
                    "file": "./src/config.rs",
                    "line": 40,
                    "expression": "pub(crate) struct IssuesConfig {",
                },
                "ripr": {
                    "reach": {"summary": "Related tests appear to reach changed owner"},
                    "discriminate": {"summary": "Only relational oracle found"},
                },
            })
        };
        let value = serde_json::json!({
            "schema_version": "0.2",
            "tool": "ripr",
            "mode": "ready",
            "summary": {"findings": 4},
            "findings": [
                finding("probe:a:1:call_deletion", "weakly_exposed"),
                finding("probe:b:2:side_effect", "exposed"),
                finding("probe:c:3:field_construction", "no_static_path"),
                finding("probe:suppressed:4:error_path", "reachable_unrevealed"),
            ],
        });
        let detail = super::ripr_exposure_gap_details_from_value(&value)?;
        assert_eq!(
            detail,
            super::ripr_exposure_gap_details_from_value(&value)?,
            "stable raw IDs and entry order must reproduce byte-equivalent values"
        );
        assert_eq!(detail["schema"], "ub-review.ripr_exposure_gaps.v3");
        assert_eq!(detail["status"], "ok");
        assert_eq!(detail["semantics"], "raw_pre_policy");
        assert_eq!(
            detail["policy_authority"],
            "sensors/ripr/gate-decision.json"
        );
        assert_eq!(
            detail["raw_outputs"],
            serde_json::json!({
                "stdout": "sensors/ripr/exposure-gaps.ripr.stdout",
                "stderr": "sensors/ripr/exposure-gaps.ripr.stderr",
            })
        );
        assert_eq!(detail["source"]["schema_version"], "0.2");
        // Count the exposed finding in the raw population even though the
        // entries below include only the three canonical gaps.
        assert_eq!(detail["total_raw_findings"], 4);
        assert_eq!(detail["total_raw_gap_findings"], 3);
        let entries = detail["entries"].as_array().context("entries")?;
        assert_eq!(entries.len(), 3);
        assert_eq!(
            entries.len(),
            detail["total_raw_gap_findings"]
                .as_u64()
                .context("total raw gap findings")? as usize
        );
        assert!(detail.get("entry_cap").is_none());
        assert!(detail.get("truncated").is_none());
        assert_eq!(entries[0]["id"], "probe:a:1:call_deletion");
        assert_eq!(entries[0]["classification"], "weakly_exposed");
        assert_eq!(entries[0]["exposure_gap_class"], "weakly_exposed");
        assert_eq!(entries[0]["family"], "call_deletion");
        assert_eq!(entries[0]["file"], "./src/config.rs");
        assert_eq!(entries[0]["path"], "./src/config.rs");
        assert_eq!(entries[0]["line"], 40);
        assert_eq!(entries[0]["range"]["start_line"], 40);
        assert_eq!(entries[0]["range"]["end_line"], 40);
        assert_eq!(entries[0]["expression"], "pub(crate) struct IssuesConfig {");
        assert!(entries[0].get("suppression_state").is_none());
        assert!(entries[0].get("threshold_contribution").is_none());
        assert_eq!(
            entries[0]["artifact_pointer"],
            "sensors/ripr/exposure-gaps.json#/entries/0"
        );
        assert!(entries[2].get("suppression_state").is_none());
        assert!(entries[2].get("threshold_contribution").is_none());
        assert_eq!(
            entries[2]["artifact_pointer"],
            "sensors/ripr/exposure-gaps.json#/entries/2"
        );
        assert!(
            entries[0]["reach"]
                .as_str()
                .is_some_and(|s| s.contains("reach changed owner"))
        );
        assert!(
            entries[0]["discriminate"]
                .as_str()
                .is_some_and(|s| s.contains("relational oracle"))
        );

        // The receipt must retain every gap, including inputs larger than the
        // former 200-entry presentation cap.
        for total in [200, 201, 250] {
            let many: Vec<serde_json::Value> = (0..total)
                .map(|i| finding(&format!("probe:x:{i}:call_deletion"), "no_static_path"))
                .collect();
            let capped = super::ripr_exposure_gap_details_from_value(&serde_json::json!({
                "schema_version": "0.2",
                "tool": "ripr",
                "mode": "ready",
                "summary": {"findings": total},
                "findings": many,
            }))?;
            assert_eq!(capped["total_raw_gap_findings"], total);
            assert_eq!(
                capped["entries"]
                    .as_array()
                    .context("complete entries")?
                    .len(),
                total
            );
        }

        let empty = super::ripr_exposure_gap_details_from_value(&serde_json::json!({
            "schema_version": "0.2",
            "tool": "ripr",
            "mode": "ready",
            "summary": {"findings": 0},
            "findings": [],
        }))?;
        assert_eq!(empty["status"], "ok");
        assert_eq!(empty["total_raw_findings"], 0);
        assert_eq!(empty["total_raw_gap_findings"], 0);

        // Long fields clip with an ellipsis: expression at 200 bytes, stage
        // summaries at 300; at exactly the limit nothing is clipped.
        let mut long = finding("probe:long:1:call_deletion", "weakly_exposed");
        long["probe"]["expression"] = serde_json::Value::String("x".repeat(201));
        long["ripr"]["reach"]["summary"] = serde_json::Value::String("r".repeat(301));
        let clipped = super::ripr_exposure_gap_details_from_value(&serde_json::json!({
            "schema_version": "0.2",
            "tool": "ripr",
            "mode": "ready",
            "summary": {"findings": 1},
            "findings": [long],
        }))?;
        let entry = &clipped["entries"][0];
        assert_eq!(
            entry["expression"].as_str().context("expression")?,
            format!("{}...", "x".repeat(200))
        );
        assert_eq!(
            entry["reach"].as_str().context("reach")?,
            format!("{}...", "r".repeat(300))
        );
        let mut exact = finding("probe:exact:1:call_deletion", "weakly_exposed");
        exact["probe"]["expression"] = serde_json::Value::String("y".repeat(200));
        let kept = super::ripr_exposure_gap_details_from_value(&serde_json::json!({
            "schema_version": "0.2",
            "tool": "ripr",
            "mode": "ready",
            "summary": {"findings": 1},
            "findings": [exact],
        }))?;
        assert_eq!(
            kept["entries"][0]["expression"].as_str().context("kept")?,
            "y".repeat(200)
        );
        Ok(())
    }

    #[test]
    fn ripr_detail_rejects_unknown_classifications_before_filtering() -> Result<()> {
        for class in ["", "   ", "future_class", "Weakly_exposed"] {
            for classes in [vec![class], vec!["weakly_exposed", class]] {
                let findings: Vec<_> = classes
                    .iter()
                    .enumerate()
                    .map(|(index, class)| {
                        serde_json::json!({
                            "id": format!("probe:{index}"),
                            "classification": class,
                            "probe": {"file": "src/lib.rs", "line": 1},
                        })
                    })
                    .collect();
                let input = serde_json::json!({
                    "schema_version": "0.2", "tool": "ripr", "mode": "ready",
                    "summary": {"findings": findings.len()}, "findings": findings,
                });
                let error = super::ripr_exposure_gap_details_from_value(&input)
                    .err()
                    .with_context(|| format!("classification {class:?} was silently filtered"))?;
                let message = error.to_string();
                ensure!(message.contains("unsupported classification"), "{message}");
                ensure!(message.contains(class), "{message}");
                ensure!(
                    message.contains(&format!("probe:{}", classes.len() - 1)),
                    "{message}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn ripr_detail_writer_preserves_classification_gaps_and_recovers() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("sensors/ripr");
        std::fs::create_dir_all(&dir)?;
        let prior = temp.path().join("prior-report");
        std::fs::write(&prior, "unrelated data")?;
        for name in [
            "exposure-gaps.json",
            "exposure-gaps.ripr.stdout",
            "exposure-gaps.ripr.stderr",
            "exposure-gaps.stdout.tmp",
            "exposure-gaps.stderr.tmp",
        ] {
            std::fs::hard_link(&prior, dir.join(name))?;
        }
        // Reuse one output directory to distinguish unavailable detail from
        // both a valid empty projection and stale results of a prior write.
        for (class, expected_gaps) in [
            ("exposed", Some(0)),
            ("future_class", None),
            ("weakly_exposed", Some(1)),
            ("", None),
            ("reachable_unrevealed", Some(1)),
            ("no_static_path", Some(1)),
            ("infection_unknown", Some(0)),
            ("propagation_unknown", Some(0)),
            ("static_unknown", Some(0)),
        ] {
            let stdout = serde_json::to_vec(&serde_json::json!({
                "schema_version": "0.2", "tool": "ripr", "mode": "ready",
                "summary": {"findings": 1},
                "findings": [{
                    "id": "probe:classification", "classification": class,
                    "probe": {"file": "src/lib.rs", "line": 7},
                }],
            }))?;
            let stderr = format!("classification fixture: {class}\n");
            let mut runner =
                |_root: &Path,
                 _argv: &[String],
                 _env: &BTreeMap<String, String>,
                 _timeout: u64,
                 stdout_path: &Path,
                 stderr_path: &Path,
                 _observer: &mut dyn FnMut(CommandProcessObservation)| {
                    std::fs::write(stdout_path, &stdout)?;
                    std::fs::write(stderr_path, &stderr)?;
                    Ok(CommandStatus {
                        exit_code: Some(0),
                        timed_out: false,
                        success: true,
                        reason: "completed".to_owned(),
                        duration_ms: 1,
                    })
                };
            super::write_ripr_exposure_gap_details_with_runner(
                temp.path(),
                &dir,
                "ripr",
                30,
                &mut |_| {},
                &mut runner,
            )?;
            assert_eq!(std::fs::read_to_string(&prior)?, "unrelated data");
            let detail: serde_json::Value =
                serde_json::from_slice(&std::fs::read(dir.join("exposure-gaps.json"))?)?;
            assert_eq!(
                std::fs::read(dir.join("exposure-gaps.ripr.stdout"))?,
                stdout
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("exposure-gaps.ripr.stderr"))?,
                stderr
            );
            assert_eq!(detail["semantics"], "raw_pre_policy");
            assert_eq!(
                detail["policy_authority"],
                "sensors/ripr/gate-decision.json"
            );
            if let Some(count) = expected_gaps {
                assert_eq!(detail["status"], "ok", "{class:?}");
                assert_eq!(detail["total_raw_findings"], 1);
                assert_eq!(detail["total_raw_gap_findings"], count);
                assert_eq!(detail["entries"].as_array().map(Vec::len), Some(count));
                if count == 1 {
                    assert_eq!(detail["entries"][0]["classification"], class);
                }
            } else {
                assert_eq!(detail["status"], "detail_unavailable", "{class:?}");
                assert!(
                    detail["error"]
                        .as_str()
                        .is_some_and(|error| error.contains("unsupported classification")
                            && error.contains("probe:classification"))
                );
                assert!(detail.get("total_raw_gap_findings").is_none());
                assert!(detail.get("entries").is_none());
            }
            assert!(!dir.join("exposure-gaps.stdout.tmp").exists());
            assert!(!dir.join("exposure-gaps.stderr.tmp").exists());
        }
        Ok(())
    }

    #[test]
    fn ripr_exposure_gap_details_reject_malformed_pinned_input() -> Result<()> {
        let valid = serde_json::json!({
            "schema_version": "0.2",
            "tool": "ripr",
            "mode": "ready",
            "summary": {"findings": 1},
            "findings": [{
                "id": "probe:src_x.rs:return_value:12345678",
                "classification": "no_static_path",
                "probe": {"file": "src/x.rs", "line": 1},
            }],
        });
        let mut scalar = valid.clone();
        scalar["findings"][0] = json!(1);
        let error = super::ripr_exposure_gap_details_from_value(&scalar)
            .err()
            .context("accepted a scalar finding")?;
        assert_eq!(error.to_string(), "ripr finding[0] must be an object");
        for (name, malformed) in [
            ("version", serde_json::json!({"schema_version": "0.1"})),
            (
                "findings",
                serde_json::json!({
                    "schema_version": "0.2", "tool": "ripr", "mode": "ready",
                    "summary": {"findings": 0}
                }),
            ),
            ("summary", {
                let mut value = valid.clone();
                value["summary"]["findings"] = serde_json::json!(2);
                value
            }),
            ("duplicate-id", {
                let mut value = valid.clone();
                value["summary"]["findings"] = serde_json::json!(2);
                value["findings"] =
                    serde_json::json!([value["findings"][0].clone(), value["findings"][0].clone()]);
                value
            }),
            ("whitespace-id", {
                let mut value = valid.clone();
                value["findings"][0]["id"] = serde_json::json!("   ");
                value
            }),
            ("classification", {
                let mut value = valid.clone();
                value["findings"][0]
                    .as_object_mut()
                    .context("fixture finding object")?
                    .remove("classification");
                value
            }),
            ("path", {
                let mut value = valid.clone();
                value["findings"][0]["probe"]["file"] = serde_json::json!("");
                value
            }),
            ("line", {
                let mut value = valid.clone();
                value["findings"][0]["probe"]["line"] = serde_json::json!(0);
                value
            }),
        ] {
            let error = super::ripr_exposure_gap_details_from_value(&malformed)
                .err()
                .with_context(|| format!("{name} unexpectedly accepted"))?;
            assert!(!format!("{error:#}").is_empty());
        }

        let mut after_many = valid.clone();
        let first = valid["findings"][0].clone();
        after_many["findings"] = serde_json::Value::Array(
            (0..201)
                .map(|index| {
                    let mut finding = valid["findings"][0].clone();
                    finding["id"] = serde_json::json!(format!("finding-{index}"));
                    finding
                })
                .chain(std::iter::once({
                    let mut malformed = first;
                    malformed["id"] = serde_json::json!("finding-after-many");
                    malformed["probe"]["line"] = serde_json::json!(0);
                    malformed
                }))
                .collect(),
        );
        after_many["summary"]["findings"] = serde_json::json!(202);
        let error = super::ripr_exposure_gap_details_from_value(&after_many)
            .err()
            .context("malformed finding after the presentation cap was accepted")?;
        assert!(format!("{error:#}").contains("finding-after-many"));
        Ok(())
    }
}
