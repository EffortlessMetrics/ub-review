use std::collections::BTreeMap;
use std::process::Command;

use anyhow::{Context, Result, ensure};

// Read only the Action's flat input metadata, before outputs/runs. This bounded
// YAML scalar reader accepts the current one-line scalar schema, including
// quoted empty defaults and doubled single quotes, and rejects other forms.
fn action_inputs(text: &str) -> Result<BTreeMap<String, BTreeMap<String, String>>> {
    let inputs = text
        .split_once("\ninputs:\n")
        .and_then(|(_, rest)| rest.split_once("\noutputs:\n"))
        .ok_or_else(|| anyhow::anyhow!("missing Action input metadata boundaries"))?
        .0;
    let mut parsed = BTreeMap::<String, BTreeMap<String, String>>::new();
    let mut current = String::new();
    for line in inputs.lines().filter(|line| !line.trim().is_empty()) {
        if line.starts_with("  ") && !line.starts_with("   ") {
            current = line
                .trim()
                .strip_suffix(':')
                .ok_or_else(|| anyhow::anyhow!("unsupported Action input heading: {line}"))?
                .to_owned();
            ensure!(
                parsed.insert(current.clone(), BTreeMap::new()).is_none(),
                "duplicate input"
            );
        } else {
            ensure!(
                line.starts_with("    ") && !line.starts_with("     "),
                "unsupported metadata indentation"
            );
            let (key, value) = line
                .trim()
                .split_once(": ")
                .ok_or_else(|| anyhow::anyhow!("unsupported Action metadata scalar: {line}"))?;
            let value = if let Some(quoted) = value.strip_prefix('\'') {
                quoted
                    .strip_suffix('\'')
                    .ok_or_else(|| anyhow::anyhow!("unclosed scalar"))?
                    .replace("''", "'")
            } else {
                ensure!(
                    !value.starts_with(['"', '|', '>', '[', '{']),
                    "unsupported YAML scalar"
                );
                value.to_owned()
            };
            let fields = parsed
                .get_mut(&current)
                .ok_or_else(|| anyhow::anyhow!("field without input"))?;
            ensure!(
                fields.insert(key.to_owned(), value).is_none(),
                "duplicate metadata field"
            );
        }
    }
    Ok(parsed)
}

fn help(args: &[&str]) -> Result<String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ub-review"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("UB_REVIEW_") {
            command.env_remove(key);
        }
    }
    let output = command.args(args).output()?;
    ensure!(
        output.status.success(),
        "help failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn option(help: &str, name: &str) -> Result<String> {
    let start = help
        .find(&format!("\n      --{name} "))
        .or_else(|| help.find(&format!("\n      --{name}\n")))
        .ok_or_else(|| anyhow::anyhow!("missing option --{name}"))?;
    let tail = &help[start + 1..];
    Ok(tail
        .split_once("\n      --")
        .map_or(tail, |(option, _)| option)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" "))
}

#[test]
fn current_package_and_built_help_describe_bounded_review() -> Result<()> {
    let manifest: toml::Value = toml::from_str(include_str!("../Cargo.toml"))?;
    let description = manifest["package"]["description"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing description"))?;
    let top = help(&["--help"])?;
    for (surface, text) in [("Cargo", description), ("CLI", top.as_str())] {
        for concept in [
            "bounded",
            "evidence",
            "configured",
            "review",
            "optional",
            "GitHub",
        ] {
            assert!(text.contains(concept), "{surface} omits {concept}");
        }
        assert!(
            !text.contains("No-token"),
            "{surface} has obsolete no-token description"
        );
        assert!(
            !text.contains("UB-focused"),
            "{surface} has obsolete UB-only boundary"
        );
    }
    Ok(())
}

#[test]
fn metadata_reader_and_option_lookup_reject_ambiguous_surfaces() -> Result<()> {
    let text = "\ninputs:\n  posting:\n    description: 'It''s local.'\n    default: ''\n    required: false\n\noutputs:\n";
    let parsed = action_inputs(text)?;
    assert_eq!(parsed["posting"]["description"], "It's local.");
    assert_eq!(parsed["posting"]["default"], "");
    assert!(
        action_inputs(&text.replace("    default: ''", "    default: ''\n    default: review"))
            .is_err()
    );
    assert!(action_inputs(&text.replace("    default: ''", "    default: >-")).is_err());
    assert!(action_inputs(&text.replace("    default: ''", "    default: 'unclosed")).is_err());
    assert!(option("\n      --model-mode <MODEL_MODE>\n          auto", "mode").is_err());
    Ok(())
}

#[test]
fn option_lookup_truncates_at_next_heading_and_normalizes_whitespace() -> Result<()> {
    // Synthetic output is independent of Clap and the product's descriptions:
    // later options must never supply words/defaults missing from the first.
    let help = "\n      --posting <POSTING>\n          First\tparagraph.\n\n          Second   line.\n          [default: artifact-only]\n\n      --mode <MODE>\n          Later option must stay separate.\n          [default: review-byok]\n";
    assert_eq!(
        option(help, "posting")?,
        "--posting <POSTING> First paragraph. Second line. [default: artifact-only]"
    );
    assert_eq!(
        option(help, "mode")?,
        "--mode <MODE> Later option must stay separate. [default: review-byok]"
    );
    Ok(())
}

#[test]
fn action_recommendation_is_explicit_and_compatibility_defaults_are_preserved() -> Result<()> {
    let action = include_str!("../action.yml");
    let inputs = action_inputs(action)?;
    for (name, expected) in [
        ("posting", "review"),
        ("mode", "review-byok"),
        ("review-mode", ""),
        ("model-mode", "auto"),
        ("fail-on-gate", "auto"),
    ] {
        assert_eq!(
            inputs[name]["default"], expected,
            "Action {name} default changed"
        );
        assert_eq!(inputs[name]["required"], "false");
    }
    let posture = &inputs["review-mode"]["description"];
    for concept in [
        "advisory",
        "artifact-only",
        "model-mode=off",
        "existing required CI",
        "gate",
        "strict",
        "legacy",
        "shadow",
        "Unset",
    ] {
        assert!(posture.contains(concept), "Action posture omits {concept}");
    }
    assert!(!posture.contains("check (recommended)"));
    assert!(inputs["posting"]["description"].contains("Default: review"));
    assert!(inputs["model-mode"]["description"].contains("Default: auto"));
    assert!(inputs["model-mode"]["description"].contains("semantic review was not performed"));
    assert!(inputs["posting"]["description"].contains("not successful remote delivery"));
    assert!(inputs["fail-on-gate"]["description"].contains("legacy conclusion"));
    // Top-level folded description is separate from the scalar input map.
    let description = action
        .split_once("description: >-\n")
        .and_then(|(_, rest)| rest.split_once("\n\n"))
        .ok_or_else(|| anyhow::anyhow!("missing Action description"))?
        .0;
    for concept in [
        "bounded",
        "evidence",
        "configured",
        "review",
        "optional",
        "GitHub",
    ] {
        assert!(
            description.contains(concept),
            "Action description omits {concept}"
        );
    }
    Ok(())
}

#[test]
fn built_run_and_enable_help_preserve_options_and_distinguish_recommendation() -> Result<()> {
    let run = help(&["run", "--help"])?;
    for (name, expected) in [
        ("posting", "artifact-only"),
        ("mode", "review-byok"),
        ("model-mode", "auto"),
        ("fail-on-gate", "auto"),
    ] {
        assert!(
            option(&run, name)?.contains(&format!("[default: {expected}]")),
            "run {name} default changed"
        );
    }
    let posture = option(&run, "review-mode")?;
    assert!(
        !posture.contains("[default:"),
        "review-mode must remain unset"
    );
    for concept in [
        "advisory",
        "--posting artifact-only",
        "--model-mode off",
        "existing required CI",
        "gate",
        "strict",
        "legacy",
        "shadow",
        "Unset",
    ] {
        assert!(posture.contains(concept), "run posture omits {concept}");
    }
    assert!(!posture.contains("check (recommended)"));
    assert!(option(&run, "fail-on-gate")?.contains("exactly `pass`"));
    assert!(option(&run, "model-mode")?.contains("semantic review was not performed"));
    let enable = help(&["enable", "--help"])?;
    let mode = option(&enable, "mode")?;
    assert!(mode.contains("advisory (recommended initial posture)"));
    assert!(mode.contains("gate (opt-in"));
    assert!(!mode.contains("check (recommended)"));
    assert!(option(&enable, "model")?.contains("[default: minimax]"));
    assert!(option(&enable, "model")?.contains("not automatically model-off or artifact-only"));
    assert!(option(&enable, "inspect")?.contains("before writing"));
    Ok(())
}

// These checks compile the Action itself into the test harness. Keep
// that production input out of the run/post CLI regression binary.
/// Pins source-install admission and, on Unix, executes the copied Action
/// runner against valid, invalid, and stale lockfile fixtures.
#[test]
fn source_runner_requires_committed_regular_lockfile_before_locked_build() {
    let action = include_str!("../action.yml");
    assert!(
        !action.contains("cargo generate-lockfile"),
        "source mode must not mutate dependency resolution"
    );

    let missing = action.len();
    let lockfile = action
        .find("lockfile=\"$workdir/Cargo.lock\"")
        .unwrap_or(missing);
    let guard = action
        .find("if [[ -L \"$lockfile\" || ! -f \"$lockfile\" ]]; then")
        .unwrap_or(missing);
    let build = action
        .find("cargo build --manifest-path \"$workdir/Cargo.toml\" --locked --release --target-dir \"$cargo_target_dir\"")
        .unwrap_or(missing);
    assert_ne!(
        lockfile, missing,
        "source runner must name the copied Cargo.lock"
    );
    assert_ne!(
        guard, missing,
        "source runner must reject symlinked and non-regular lockfiles"
    );
    assert_ne!(
        build, missing,
        "source runner must execute one locked build"
    );
    assert!(
        lockfile < guard && guard < build,
        "lock admission must precede Cargo execution"
    );
    assert!(
        action.contains("source install requires a committed regular Cargo.lock"),
        "missing lockfile failure must be actionable"
    );

    #[cfg(unix)]
    assert!(
        Command::new("bash")
            .arg("fixtures/action-source-lockfile/contract.sh")
            .arg("action.yml")
            .status()
            .is_ok_and(|status| status.success()),
        "source lockfile fixture failed"
    );
}

#[test]
fn action_exposes_publication_only_after_post_and_keeps_legacy_enforcement() -> Result<()> {
    let action = include_str!("../action.yml");
    let (_, run) = action
        .split_once("- name: Build UB review packet")
        .context("run step")?;
    let (build, post) = run
        .split_once("- name: Post grouped PR review")
        .context("post step")?;
    let (send, rest) = post
        .split_once("- name: Publish gate result outputs")
        .context("publication step")?;
    let (publish, enforce) = rest
        .split_once("- name: Enforce gate outcome")
        .context("legacy gate step")?;
    assert!(build.contains("steps.runner.outputs.bin") && build.contains("--posting"));
    assert!(send.contains("inputs.posting == 'review'"));
    assert!(send.contains("--review-json \"${{ inputs.out }}/review/github-review.json\""));
    assert!(send.contains("--out \"${{ inputs.out }}/review\""));
    assert!(send.contains("--fail-on-post-error"));
    assert!(publish.contains("if: always()"));
    assert!(publish.contains("read_field publication_result not_proven"));
    assert!(publish.contains("steps.post_review.outcome"));
    assert!(publish.contains("read_field delivery_result unknown"));
    assert!(publish.contains("publication=not_proven"));
    assert!(publish.contains("read_field conclusion missing"));
    assert!(enforce.contains("gate-check") && enforce.contains("--gate-outcome"));
    assert!(!enforce.contains("publication-result"));
    Ok(())
}

#[test]
fn shadow_action_results_are_current_independent_and_advisory() -> Result<()> {
    let action = include_str!("../action.yml");
    let (definitions, steps) = action.split_once("\nruns:\n").context("Action steps")?;
    let (prior, rest) = steps
        .split_once("- name: Verify shadow outcome")
        .context("shadow step")?;
    let (shadow, enforce) = rest
        .split_once("- name: Enforce gate outcome")
        .context("legacy enforcement step")?;
    assert!(prior.contains("id: review_packet"));
    assert!(prior.contains("- name: Post grouped PR review"));
    assert!(prior.contains("- name: Publish gate result outputs"));
    assert!(definitions.contains("value: ${{ steps.results.outputs.gate-conclusion }}"));
    for field in [
        "verified",
        "ci-evidence-result",
        "ci-inputs-sha256",
        "review-result",
        "review-availability",
        "delivery-result",
        "run-result",
        "conclusion-disagrees",
    ] {
        assert!(definitions.contains(&format!("  shadow-{field}:\n")));
        assert!(definitions.contains(&format!(
            "value: ${{{{ steps.shadow.outputs.shadow-{field} }}}}"
        )));
        assert!(shadow.contains(&format!("echo \"shadow-{field}=")));
    }
    for marker in [
        "if: always()",
        "steps.review_packet.outcome",
        "steps.post_review.outcome",
        "[[ \"$PACKET_OUTCOME\" == success ]] || return 1",
        "git -C \"$REPO_ROOT\" rev-parse --verify --end-of-options",
        "python3 -I -B \"$GITHUB_ACTION_PATH/scripts/reconcile-task-projections.py\"",
        "--require-finalized-outcome --action-outputs",
        "--expected-base",
        "--expected-reviewed",
        "--expected-pr-head",
        "--expected-posting",
        "--post-outcome",
        "--expected-model-mode",
        "--expected-mode",
        "--expected-review-mode",
        "--expected-run-pass",
        "--expected-execution",
        "RUN_PASS: ${{ inputs['run-pass'] }}",
        "EVENT_ACTION: ${{ github.event.action }}",
        "--event-name=\"$GITHUB_EVENT_NAME\"",
        "--event-action=\"$EVENT_ACTION\"",
        "RUN_MODE: ${{ inputs.mode }}",
        "REVIEW_MODE: ${{ inputs['review-mode'] }}",
        "shadow-verified=false",
        "shadow-ci-evidence-result=not_proven",
    ] {
        assert!(shadow.contains(marker), "missing {marker}");
    }
    assert!(
        !shadow
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .any(|line| line.contains("gate-check"))
    );
    assert!(enforce.contains("gate-check") && enforce.contains("--gate-outcome"));
    assert!(!enforce.contains("shadow"));
    Ok(())
}
