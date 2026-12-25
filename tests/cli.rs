use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

#[test]
fn gh_runner_tool_installer_pins_core_rust_sensor_versions() -> Result<()> {
    let script = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install-gh-runner-tools.sh"),
    )?;
    assert!(script.contains("UB_REVIEW_TOKMD_VERSION:-1.15.0"));
    assert!(script.contains("UB_REVIEW_CARGO_ALLOW_VERSION:-0.1.8"));
    assert!(script.contains("install_cargo_bin tokmd tokmd \"$tokmd_version\""));
    assert!(script.contains("install_cargo_bin cargo-allow cargo-allow \"$cargo_allow_version\""));
    assert!(
        !script.contains("install_cargo_bin tokmd tokmd\n"),
        "hosted fallback must not install crates.io latest tokmd implicitly"
    );
    assert!(
        !script.contains("install_cargo_bin cargo-allow cargo-allow\n"),
        "hosted fallback must not install crates.io latest cargo-allow implicitly"
    );
    Ok(())
}

#[test]
fn review_image_tool_installer_uses_tool_dir_as_install_prefix() -> Result<()> {
    let script = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install-review-image-tools.sh"),
    )?;
    assert!(script.contains("UB_REVIEW_TOKMD_VERSION:-1.15.0"));
    assert!(script.contains("UB_REVIEW_CARGO_ALLOW_VERSION:-0.1.8"));
    assert!(script.contains("UB_REVIEW_RIPR_VERSION:-0.10.0"));
    let github_runner_script = std::fs::read_to_string("scripts/install-gh-runner-tools.sh")?;
    let doctor_source = std::fs::read_to_string("src/post_run_utils.rs")?;
    assert!(github_runner_script.contains("UB_REVIEW_RIPR_VERSION:-0.10.0"));
    assert!(doctor_source.contains("STANDARD_IMAGE_RIPR_VERSION: &str = \"0.10.0\""));
    assert!(script.contains("UB_REVIEW_UNSAFE_REVIEW_VERSION:-0.3.4"));
    assert!(script.contains(
        "install_tool cargo-allow cargo-allow \"${UB_REVIEW_CARGO_ALLOW_VERSION:-0.1.8}\""
    ));
    assert!(script.contains("prefix=\"${UB_REVIEW_TOOL_DIR:-/opt/ub-review}\""));
    assert!(script.contains("export PATH=\"$prefix/bin:\\$PATH\""));
    assert!(script.contains("export UB_REVIEW_TOOL_DIR=\"$prefix\""));
    assert!(
        !script.contains("export UB_REVIEW_TOOL_DIR=\"$prefix/bin\""),
        "UB_REVIEW_TOOL_DIR is the install prefix; PATH points at its bin directory"
    );
    Ok(())
}

#[test]
fn ast_grep_bootstrap_identity_is_pinned_across_installers_and_doctor() -> Result<()> {
    let github_runner_script = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install-gh-runner-tools.sh"),
    )?;
    assert!(github_runner_script.contains("UB_REVIEW_AST_GREP_VERSION:-0.51.1"));
    assert!(
        github_runner_script
            .contains("install_npm_bin ast-grep @ast-grep/cli \"$ast_grep_version\"")
    );
    assert!(
        !github_runner_script.contains("install_npm_bin ast-grep @ast-grep/cli\n"),
        "hosted fallback must not install npm latest ast-grep implicitly"
    );
    let image_script = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install-review-image-tools.sh"),
    )?;
    assert!(image_script.contains("UB_REVIEW_AST_GREP_VERSION:-0.51.1"));
    assert!(
        image_script
            .contains("install_tool ast-grep ast-grep \"${UB_REVIEW_AST_GREP_VERSION:-0.51.1}\"")
    );
    let doctor_source = fs::read_to_string("src/post_run_utils.rs")?;
    assert!(doctor_source.contains("STANDARD_IMAGE_AST_GREP_VERSION: &str = \"0.51.1\""));
    assert!(
        !doctor_source.contains("\"npm install -g @ast-grep/cli\".to_owned()"),
        "doctor must not hand operators the unpinned npm install command"
    );
    Ok(())
}

#[test]
fn action_forwards_prior_resolved_candidates_input() -> Result<()> {
    let action = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("action.yml"))?;
    assert!(action.contains("prior-resolved-candidates:"));
    assert!(action.contains("prior-resolved-candidates-artifact:"));
    assert!(action.contains("name: Resolve prior resolved candidates"));
    assert!(action.contains("MANUAL_PRIOR_RESOLVED_CANDIDATES"));
    assert!(action.contains("gh run list"));
    assert!(
        action
            .contains("gh run download \"$run_id\" --name \"$PRIOR_RESOLVED_CANDIDATES_ARTIFACT\"")
    );
    assert!(action.contains("review/resolved_candidates.json"));
    assert!(action.contains(".conclusion == \\\"success\\\" or .conclusion == \\\"failure\\\""));
    assert!(action.contains(
        "--prior-resolved-candidates \"${{ steps.prior_resolved_candidates.outputs.path }}\""
    ));
    Ok(())
}

#[test]
fn action_forwards_complete_trusted_diff_admission_inputs() -> Result<()> {
    let action = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("action.yml"))?;
    for input in [
        "trusted-base-tree",
        "trusted-head-sha",
        "trusted-changed-files",
        "trusted-diff-patch",
    ] {
        assert!(action.contains(&format!("  {input}:")), "missing {input}");
        let env_name = format!(
            "ACTION_TRUSTED_{}",
            input
                .strip_prefix("trusted-")
                .ok_or_else(|| anyhow::anyhow!("unexpected trusted input name: {input}"))?
                .replace('-', "_")
                .to_ascii_uppercase()
        );
        assert!(
            action.contains(&format!(
                "UB_REVIEW_{env_name}: ${{{{ inputs['{input}'] }}}}"
            )),
            "action does not bind {input} through the step environment"
        );
        assert!(
            action.contains(&format!("--{input} \"$UB_REVIEW_{env_name}\"")),
            "action does not forward {input} from its environment binding"
        );
        assert!(
            !action.contains(&format!("--{input} \"${{{{ inputs['{input}'] }}}}\"")),
            "action must not interpolate {input} directly into shell source"
        );
    }
    let trusted_block = action
        .split_once("if [[ -n \"$UB_REVIEW_ACTION_TRUSTED_BASE_TREE\" ]]")
        .map(|(_, suffix)| suffix)
        .ok_or_else(|| anyhow::anyhow!("trusted-base action block is missing"))?;
    assert!(
        trusted_block
            .lines()
            .take(6)
            .any(|line| line.contains("extra+=(--dry-run)")),
        "trusted-base action block must force dry-run packet construction"
    );
    assert!(
        action
            .contains("id: prior_resolved_candidates\n      if: inputs['trusted-base-tree'] == ''")
    );
    Ok(())
}

#[test]
fn release_resolver_validates_binary_version_before_acceptance() -> Result<()> {
    let action = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("action.yml"))?;
    let candidate = action
        .find("expected_version=\"${release_version#v}\"")
        .ok_or_else(|| anyhow::anyhow!("release resolver must derive the expected version"))?;
    let resolver = &action[candidate..];
    anyhow::ensure!(resolver.contains("\"$candidate\" --version"));
    anyhow::ensure!(resolver.contains("release binary --version execution failed"));
    anyhow::ensure!(resolver.contains("release binary version mismatch"));
    anyhow::ensure!(resolver.contains("expected_identity=\"ub-review $expected_version\""));
    anyhow::ensure!(
        resolver
            .find("echo \"release-url=$url\"")
            .is_some_and(|output| {
                resolver
                    .find("release binary version mismatch")
                    .is_some_and(|mismatch| mismatch < output)
            })
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn release_resolver_executes_identity_fixture_cases() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let action_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("action.yml");
    let action = fs::read_to_string(&action_path)?;
    let runner_start = action
        .find("        set -euo pipefail\n\n        mode=")
        .ok_or_else(|| anyhow::anyhow!("release runner block start is missing"))?;
    let runner_end = action[runner_start..]
        .find("\n    - name: Install advisory sensors")
        .ok_or_else(|| anyhow::anyhow!("release runner block end is missing"))?
        + runner_start;
    let runner = action[runner_start..runner_end]
        .lines()
        .map(|line| line.strip_prefix("        ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");
    let temp = tempfile::tempdir()?;
    let fake_bin = temp.path().join("fake-bin");
    fs::create_dir(&fake_bin)?;
    let curl = fake_bin.join("curl");
    write_executable_fixture(
        &curl,
        "#!/bin/sh\nset -eu\nout=\"\"\nurl=\"\"\nwhile [ \"$#\" -gt 0 ]; do\n  case \"$1\" in\n    -o) out=\"$2\"; shift 2 ;;\n    http*) url=\"$1\"; shift ;;\n    *) shift ;;\n  esac\ndone\ncase \"$url\" in\n  *.sha256) cp \"$FIXTURE_CHECKSUM\" \"$out\" ;;\n  *) cp \"$FIXTURE_ARCHIVE\" \"$out\" ;;\nesac\n",
    )?;

    let cases = [
        (
            "valid",
            "printf '%s\\n' 'ub-review 0.1.0'",
            "root",
            true,
            "",
        ),
        (
            "wrong-version",
            "printf '%s\\n' 'ub-review 9.9.9'",
            "root",
            false,
            "release binary version mismatch",
        ),
        (
            "trailing-token",
            "printf '%s\\n' 'ub-review 0.1.0 unexpected'",
            "root",
            false,
            "release binary version mismatch",
        ),
        (
            "extra-line",
            "printf '%s\\n%s\\n' 'ub-review 0.1.0' 'unexpected diagnostic'",
            "root",
            false,
            "release binary version mismatch",
        ),
        (
            "empty-output",
            ":",
            "root",
            false,
            "release binary version mismatch",
        ),
        (
            "execution-failure",
            "exit 1",
            "root",
            false,
            "release binary --version execution failed",
        ),
        (
            "nested-only",
            "printf '%s\\n' 'ub-review 0.1.0'",
            "nested",
            false,
            "archive must contain exactly one root-level ub-review executable",
        ),
        (
            "missing-candidate",
            "printf '%s\\n' 'ub-review 0.1.0'",
            "missing",
            false,
            "archive must contain exactly one root-level ub-review executable",
        ),
        (
            "root-and-nested",
            "printf '%s\\n' 'ub-review 0.1.0'",
            "root-and-nested",
            false,
            "archive must contain exactly one root-level ub-review executable",
        ),
        (
            "root-and-nested-space",
            "printf '%s\\n' 'ub-review 0.1.0'",
            "root-and-nested-space",
            false,
            "archive must contain exactly one root-level ub-review executable",
        ),
        (
            "root-and-directory",
            "printf '%s\\n' 'ub-review 0.1.0'",
            "root-and-directory",
            false,
            "archive must contain exactly one root-level ub-review executable",
        ),
        (
            "duplicate-root",
            "printf '%s\\n' 'ub-review 0.1.0'",
            "duplicate-root",
            false,
            "archive must contain exactly one root-level ub-review executable",
        ),
        (
            "root-symlink",
            "printf '%s\\n' 'ub-review 0.1.0'",
            "root-symlink",
            false,
            "archive must contain exactly one root-level ub-review executable",
        ),
        (
            "root-hard-link",
            "printf '%s\\n' 'ub-review 0.1.0'",
            "root-hard-link",
            false,
            "archive must contain exactly one root-level ub-review executable",
        ),
        (
            "malformed-archive",
            "printf '%s\\n' 'ub-review 0.1.0'",
            "malformed",
            false,
            "release binary archive listing failed",
        ),
        (
            "interrupted-archive",
            "printf '%s\\n' 'ub-review 0.1.0'",
            "truncated",
            false,
            "release binary archive listing failed",
        ),
        (
            "escaping-entry",
            "printf '%s\\n' 'ub-review 0.1.0'",
            "escaping",
            false,
            "archive must contain exactly one root-level ub-review executable",
        ),
        (
            "checksum-mismatch",
            "printf '%s\\n' 'ub-review 0.1.0'",
            "root",
            false,
            "release binary checksum mismatch",
        ),
    ];

    for (name, version_body, layout, expected_success, expected_error) in cases {
        let candidate_dir = temp.path().join(format!("candidate-{name}"));
        fs::create_dir(&candidate_dir)?;
        let candidate = candidate_dir.join("ub-review");
        let candidate_script = format!("#!/bin/sh\n{version_body}\n");
        write_executable_fixture(&candidate, &candidate_script)?;
        if matches!(layout, "nested" | "root-and-nested") {
            let nested = candidate_dir.join("nested");
            fs::create_dir(&nested)?;
            write_executable_fixture(&nested.join("ub-review"), &candidate_script)?;
        }
        if layout == "root-and-nested-space" {
            let nested = candidate_dir.join("nested dir");
            fs::create_dir(&nested)?;
            write_executable_fixture(&nested.join("ub-review"), &candidate_script)?;
        }
        if layout == "root-symlink" {
            let nested = candidate_dir.join("nested");
            fs::create_dir(&nested)?;
            let target = nested.join("ub-review-target");
            fs::rename(&candidate, &target)?;
            symlink("nested/ub-review-target", &candidate)?;
        }
        if layout == "root-hard-link" {
            let alias = candidate_dir.join("ub-review-alias");
            fs::hard_link(&candidate, &alias)?;
        }
        if layout == "missing" {
            fs::write(candidate_dir.join("README"), "no executable candidate\n")?;
        }
        if layout == "root-and-directory" {
            fs::create_dir(candidate_dir.join("directory-entry"))?;
        }
        let archive = temp.path().join(format!("{name}.tar.gz"));
        let mut archive_command = Command::new("tar");
        archive_command.args([
            "-czf",
            archive
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("archive path is not UTF-8"))?,
            "-C",
            candidate_dir
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("candidate path is not UTF-8"))?,
        ]);
        if layout == "escaping" {
            archive_command.args([
                "--absolute-names",
                "--transform=s#^ub-review$#../ub-review#",
            ]);
        }
        match layout {
            "root" | "nested" => {
                archive_command.arg(if layout == "root" {
                    "ub-review"
                } else {
                    "nested/ub-review"
                });
            }
            "root-and-nested" => {
                archive_command.args(["ub-review", "nested/ub-review"]);
            }
            "root-and-nested-space" => {
                archive_command.args(["ub-review", "nested dir/ub-review"]);
            }
            "root-and-directory" => {
                archive_command.args([
                    "--transform=s#^directory-entry$#ub-review/#",
                    "ub-review",
                    "directory-entry",
                ]);
            }
            "duplicate-root" => {
                archive_command.args(["ub-review", "./ub-review"]);
            }
            "root-symlink" => {
                archive_command.args(["ub-review", "nested/ub-review-target"]);
            }
            "root-hard-link" => {
                archive_command.args(["ub-review-alias", "ub-review"]);
            }
            "missing" => {
                archive_command.arg("README");
            }
            "truncated" | "escaping" => {
                archive_command.arg("ub-review");
            }
            "malformed" => {}
            _ => bail!("unknown fixture layout {layout}"),
        }
        if layout == "malformed" {
            fs::write(&archive, b"not a gzip or tar archive")?;
        } else if layout == "truncated" {
            let status = archive_command
                .fixture_status()
                .context("create release fixture archive")?;
            anyhow::ensure!(status.success(), "tar failed for fixture {name}");
            let bytes = fs::read(&archive)?;
            fs::write(&archive, &bytes[..bytes.len().min(24)])?;
        } else {
            let archive_status = archive_command
                .fixture_status()
                .context("create release fixture archive")?;
            anyhow::ensure!(archive_status.success(), "tar failed for fixture {name}");
        }
        if layout == "root-and-directory" {
            let listing = Command::new("tar")
                .args([
                    "-tzf",
                    archive
                        .to_str()
                        .ok_or_else(|| anyhow::anyhow!("archive path is not UTF-8"))?,
                ])
                .fixture_output()
                .context("list root-directory release fixture archive")?;
            anyhow::ensure!(
                listing.status.success(),
                "tar listing failed for fixture {name}"
            );
            let listing = String::from_utf8_lossy(&listing.stdout);
            anyhow::ensure!(
                listing.lines().any(|path| path.trim_end() == "ub-review/"),
                "root-directory fixture must contain ub-review/: {listing}"
            );
        }
        let checksum = temp.path().join(format!("{name}.sha256"));
        let checksum_output = Command::new("sha256sum")
            .arg(&archive)
            .fixture_output()
            .context("hash release fixture archive")?;
        anyhow::ensure!(
            checksum_output.status.success(),
            "sha256sum failed for {name}"
        );
        fs::write(&checksum, checksum_output.stdout)?;
        if name == "checksum-mismatch" {
            fs::write(
                &checksum,
                format!("{}  interrupted.tar.gz\n", "0".repeat(64)),
            )?;
        }

        let runner_path = temp.path().join(format!("runner-{name}.sh"));
        fs::write(&runner_path, format!("set -euo pipefail\n{runner}\n"))?;
        fs::set_permissions(&runner_path, fs::Permissions::from_mode(0o755))?;
        let runner_temp = temp.path().join(format!("runner-temp-{name}"));
        fs::create_dir(&runner_temp)?;
        let output_path = runner_temp.join("output");
        let output = Command::new("bash")
            .arg(&runner_path)
            .env("PATH", format!("{}:/usr/bin:/bin", fake_bin.display()))
            .env("RUNNER_TEMP", &runner_temp)
            .env("GITHUB_OUTPUT", &output_path)
            .env("GITHUB_ACTION_PATH", env!("CARGO_MANIFEST_DIR"))
            .env("UB_REVIEW_INSTALL_MODE", "release")
            .env("UB_REVIEW_BINARY_PATH", "")
            .env("UB_REVIEW_RELEASE_VERSION", "v0.1.0")
            .env(
                "UB_REVIEW_RELEASE_ASSET",
                "ub-review-x86_64-unknown-linux-gnu.tar.gz",
            )
            .env("UB_REVIEW_ACTION_REPOSITORY", "EffortlessMetrics/ub-review")
            .env("UB_REVIEW_ACTION_REF", "v0.1.0")
            .env("UB_REVIEW_SERVER_URL", "https://fixture.invalid")
            .env("FIXTURE_ARCHIVE", &archive)
            .env("FIXTURE_CHECKSUM", &checksum)
            .fixture_output()
            .context("run production release resolver fixture")?;
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if expected_success {
            anyhow::ensure!(
                output.status.success(),
                "valid fixture must be accepted: {log}"
            );
            anyhow::ensure!(
                log.contains("actual=ub-review 0.1.0"),
                "valid fixture must log its identity: {log}"
            );
            let outputs = fs::read_to_string(&output_path)?;
            for key in ["release-url=", "release-dir=", "bin="] {
                anyhow::ensure!(
                    outputs.contains(key),
                    "valid fixture missing {key}: {outputs}"
                );
            }
        } else {
            anyhow::ensure!(!output.status.success(), "fixture {name} must fail: {log}");
            anyhow::ensure!(
                log.contains(expected_error),
                "fixture {name} missing `{expected_error}`: {log}"
            );
            let outputs = fs::read_to_string(&output_path).unwrap_or_default();
            for key in ["release-url=", "release-dir=", "bin="] {
                anyhow::ensure!(
                    !outputs.contains(key),
                    "negative fixture {name} emitted {key}: {outputs}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn gate_workflow_grants_actions_read_for_prior_resolved_candidates_lookup() -> Result<()> {
    let workflow = include_str!("../.github/workflows/ub-review-gate.yml");
    assert!(workflow.contains("actions: read"));
    assert!(workflow.contains("uses: ./"));
    assert!(
        workflow.contains("id-token: write"),
        "coverage upload must retain OIDC permission"
    );
    assert!(
        workflow.contains("codecov/codecov-action@v7"),
        "self gate should use Codecov's Node 24-backed action line"
    );
    assert!(
        !workflow.contains("codecov/codecov-action@v5"),
        "Codecov v5 pulls actions/github-script on Node 20 and reintroduces hosted-runner deprecation noise"
    );
    Ok(())
}

#[test]
fn quality_backfill_workflow_is_artifact_only_not_pr_gate_noise() -> Result<()> {
    let workflow = include_str!("../.github/workflows/quality-backfill.yml");
    assert_eq!(workflow.lines().next(), Some("name: Quality Backfill"));
    assert_eq!(workflow.matches("schedule:").count(), 1);
    assert_eq!(workflow.matches("workflow_dispatch:").count(), 1);
    assert_eq!(workflow.matches("pull_request:").count(), 0);
    assert_eq!(workflow.matches("pull-requests: read").count(), 1);
    assert_eq!(workflow.matches("pull-requests: write").count(), 0);
    assert_eq!(
        workflow
            .matches("UB_REVIEW_QUALITY_WINDOW_DAYS: 30")
            .count(),
        1
    );
    assert_eq!(workflow.matches("created >= cutoff").count(), 1);
    assert_eq!(
        workflow
            .matches("GITHUB_TOKEN: ${{ github.token }}")
            .count(),
        1
    );
    assert_eq!(
        workflow.matches("ub-review quality-github-collect").count(),
        1
    );
    assert_eq!(
        workflow
            .matches("--pull-numbers-file target/ub-review-quality/source/github/pr-numbers.txt")
            .count(),
        1
    );
    assert_eq!(workflow.matches("gh api graphql").count(), 0);
    assert_eq!(workflow.matches("review-threads-${number}.json").count(), 0);
    assert_eq!(
        workflow
            .matches("ub-review quality-github-outcomes")
            .count(),
        1
    );
    assert_eq!(workflow.matches("ub-review quality-backfill").count(), 1);
    assert_eq!(workflow.matches("future GitHub thread").count(), 0);
    assert_eq!(
        workflow
            .matches("Download previous quality backfill")
            .count(),
        1
    );
    assert_eq!(
        workflow
            .matches("previous=(--previous \"$previous_file\")")
            .count(),
        1
    );
    assert_eq!(workflow.matches("actions/upload-artifact@v7").count(), 1);
    assert_eq!(workflow.matches("ub-review post").count(), 0);
    Ok(())
}

#[test]
fn quality_github_outcomes_cli_writes_thread_state_receipt() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    let source = temp.path().join("github");
    fs::create_dir_all(&source)?;
    fs::write(source.join("actions-runs.json"), "[]")?;
    fs::write(source.join("pr-state.json"), "[]")?;
    fs::write(source.join("review-threads.graphql"), "query ReviewThreads")?;
    fs::write(source.join("review-threads-request-12.json"), "{}")?;
    fs::write(
        source.join("review-threads-12.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "data": {
                "repository": {
                    "pullRequest": {
                        "number": 12,
                        "mergedAt": "2026-06-13T01:29:45Z",
                        "files": {
                            "pageInfo": {"hasNextPage": false, "endCursor": null},
                            "nodes": [
                                {
                                    "path": "tests/generated.rs",
                                    "additions": 6,
                                    "deletions": 0,
                                    "changeType": "ADDED"
                                }
                            ]
                        },
                        "reviewThreads": {
                            "pageInfo": {"hasNextPage": false, "endCursor": null},
                            "nodes": [
                                {
                                    "id": "thread-one",
                                    "isResolved": true,
                                    "comments": {
                                        "pageInfo": {"hasNextPage": false, "endCursor": null},
                                        "nodes": [
                                            {
                                                "id": "comment-one",
                                                "body": "[tests] generated by ub-review",
                                                "createdAt": "2026-06-13T01:35:00Z",
                                                "url": "https://github.example/comment-one",
                                                "author": {"login": "github-actions"}
                                            },
                                            {
                                                "id": "comment-two",
                                                "body": "not ub-review",
                                                "createdAt": "2026-06-13T01:36:00Z",
                                                "url": "https://github.example/comment-two",
                                                "author": {"login": "coderabbitai"}
                                            }
                                        ]
                                    }
                                }
                            ]
                        }
                    }
                }
            }
        }))?,
    )?;
    let out = source.join("github-quality-outcomes.json");

    let output = Command::new(bin)
        .arg("quality-github-outcomes")
        .arg("--source-dir")
        .arg(&source)
        .arg("--out")
        .arg(&out)
        .fixture_output()?;
    assert!(
        output.status.success(),
        "quality-github-outcomes failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let artifact: serde_json::Value = serde_json::from_slice(&fs::read(out)?)?;

    assert_eq!(artifact["schema"], "ub-review.github_quality_outcomes.v1");
    assert_eq!(artifact["collection_status"], "complete");
    let source_artifacts = artifact["source_artifacts"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("source_artifacts missing"))?;
    assert_eq!(source_artifacts.len(), 5);
    let comments = artifact["comments"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("comments[] missing"))?;
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0]["posted"], true);
    assert_eq!(comments[0]["accepted"], true);
    assert_eq!(comments[0]["resolved"], true);
    assert_eq!(comments[0]["reviewer_override"], false);
    let adopted = artifact["adopted_generated_tests"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("adopted_generated_tests missing"))?;
    assert_eq!(adopted.len(), 1);
    assert_eq!(adopted[0]["path"], "tests/generated.rs");
    assert_eq!(adopted[0]["source_pull_number"], 12);
    Ok(())
}

#[test]
fn onboarding_help_matches_supported_cli_contract() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let bin = env!("CARGO_BIN_EXE_ub-review");

    let init_help = run_capture_with_env(temp.path(), bin, &["init", "--help"], &[])?;
    assert!(
        init_help.contains("--profile <PROFILE>"),
        "init help should advertise the supported profile selector:\n{init_help}"
    );
    assert!(
        init_help.contains("--guide-out <GUIDE_OUT>"),
        "init help should advertise the file-driven setup guide:\n{init_help}"
    );
    assert!(
        init_help.contains("--no-guide"),
        "init help should advertise the explicit guide opt-out:\n{init_help}"
    );
    assert!(
        !init_help.contains("--mode"),
        "init help must not advertise unsupported onboarding mode flags:\n{init_help}"
    );

    let enable_help = run_capture_with_env(temp.path(), bin, &["enable", "--help"], &[])?;
    assert!(
        enable_help.contains("--inspect"),
        "enable help should advertise relevance-tuned onboarding:\n{enable_help}"
    );

    let setup_ci_help = run_capture_with_env(temp.path(), bin, &["setup-ci", "--help"], &[])?;
    assert!(
        setup_ci_help.contains("--print-pr"),
        "setup-ci help should keep the local render path visible:\n{setup_ci_help}"
    );
    assert!(
        setup_ci_help.contains("--open-pr"),
        "setup-ci help should advertise the implemented PR-opening path:\n{setup_ci_help}"
    );
    for stale in [
        "print-pr only",
        "PR opening is a later slice",
        "no network, no GitHub calls",
    ] {
        assert!(
            !setup_ci_help.contains(stale),
            "setup-ci help leaked stale onboarding text `{stale}`:\n{setup_ci_help}"
        );
    }

    Ok(())
}

#[test]
fn audit_ci_tokenless_cli_writes_receipts_without_repo_side_effects() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    let repo = temp.path().join("repo");
    write_file(
        &repo.join(".github/workflows/ci.yml"),
        r#"name: CI

on:
  pull_request:
    paths:
      - "src/**"
      - "Cargo.toml"

permissions: read-all

jobs:
  fmt:
    runs-on: ubuntu-latest
    timeout-minutes: 10
    permissions:
      contents: read
    steps:
      - run: cargo fmt --check
  integration:
    runs-on: ubuntu-latest
    timeout-minutes: 30
    steps:
      - uses: actions/checkout@v5
      - run: cargo test --workspace
  deploy:
    runs-on: ubuntu-latest
    permissions:
      contents: write
      id-token: write
    steps:
      - run: ./scripts/deploy.sh
"#,
    )
    .context("write tokenless audit-ci workflow fixture")?;
    let out = temp.path().join("target/ub-review");
    let out_arg = path_str(&out)?;
    let root_arg = path_str(&repo)?;
    let mut command = isolated_command(bin, temp.path());
    command
        .env_remove("GITHUB_REPOSITORY")
        .env_remove("GITHUB_TOKEN")
        .args([
            "audit-ci",
            "--root",
            root_arg,
            "--out",
            out_arg,
            "--repo",
            "acme/widgets",
            "--window-days",
            "45",
        ]);
    let output = command.fixture_output()?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        output.status.success(),
        "audit-ci failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("audit-ci: wrote"),
        "audit-ci should report the output directory:\n{stdout}"
    );
    assert!(
        stdout.contains("(3 jobs, inventory-only mode)"),
        "tokenless audit-ci should stay in inventory-only mode:\n{stdout}"
    );
    assert!(
        stderr.trim().is_empty(),
        "tokenless audit-ci should not write stderr noise:\n{stderr}"
    );

    let ci_audit = out.join("ci-audit");
    let files = collect_relative_file_paths(&ci_audit)?;
    assert_eq!(
        files,
        vec![
            "audit-report.md",
            "correlation.json",
            "costs.json",
            "history.json",
            "inventory.json",
            "recommendations.json",
            "runner-cancellations.json",
        ],
        "audit-ci should write only its read-only receipt set"
    );

    let inventory = read_json(&ci_audit.join("inventory.json"))?;
    assert_eq!(inventory["schema"], "ub-review.ci_inventory.v1");
    assert_eq!(inventory["repo"], "acme/widgets");
    assert_eq!(inventory["window_days"], 45);
    let inventory_jobs = json_array_field(&inventory, "jobs")?;
    assert_eq!(inventory_jobs.len(), 3);
    let inventory_job_names = inventory_jobs
        .iter()
        .map(|job| json_str_field(job, "job").map(ToOwned::to_owned))
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(inventory_job_names, vec!["deploy", "fmt", "integration"]);
    let deploy = inventory_jobs
        .iter()
        .find(|job| job["job"].as_str() == Some("deploy"))
        .context("deploy inventory job")?;
    assert_eq!(
        deploy["permissions"],
        serde_json::json!({"contents": "write", "id-token": "write"})
    );
    let fmt = inventory_jobs
        .iter()
        .find(|job| job["job"].as_str() == Some("fmt"))
        .context("fmt inventory job")?;
    assert_eq!(fmt["timeout_minutes"], 10);
    assert_eq!(fmt["required_check"], serde_json::Value::Null);
    assert_eq!(fmt["required_check_source"], "unknown");
    assert!(
        inventory["evidence_gaps"]
            .as_array()
            .is_some_and(|gaps| gaps.iter().any(|gap| gap
                .as_str()
                .is_some_and(|gap| gap.contains("no GitHub token")))),
        "inventory should receipt tokenless history limitations: {inventory:#?}"
    );

    let history = read_json(&ci_audit.join("history.json"))?;
    assert_eq!(history["schema"], "ub-review.ci_history.v1");
    assert_eq!(history["runs_fetched"], 0);
    assert_eq!(history["pages_fetched"], 0);
    assert!(json_array_field(&history, "jobs")?.is_empty());
    let costs = read_json(&ci_audit.join("costs.json"))?;
    assert_eq!(costs["schema"], "ub-review.ci_costs.v1");
    assert!(json_array_field(&costs, "jobs")?.is_empty());
    let correlation = read_json(&ci_audit.join("correlation.json"))?;
    assert_eq!(correlation["schema"], "ub-review.ci_correlation.v1");
    assert!(
        correlation["independent_failure_rule"]
            .as_str()
            .is_some_and(|rule| rule.contains("independent failure"))
    );
    assert!(json_array_field(&correlation, "jobs")?.is_empty());

    let recommendations = read_json(&ci_audit.join("recommendations.json"))?;
    assert_eq!(recommendations["schema"], "ub-review.ci_recommendations.v1");
    let recommendation_jobs = json_array_field(&recommendations, "jobs")?;
    assert_eq!(recommendation_jobs.len(), 3);
    for recommendation in recommendation_jobs {
        assert_eq!(recommendation["tier"], "flag-for-human");
        assert_eq!(recommendation["judgment"], "deterministic");
        let expected_receipt = format!(
            "ci-audit/inventory.json#{}",
            json_str_field(recommendation, "job")?
        );
        assert_eq!(
            json_array_field(recommendation, "receipts")?
                .first()
                .and_then(serde_json::Value::as_str),
            Some(expected_receipt.as_str())
        );
    }

    let runner_cancellations = read_json(&ci_audit.join("runner-cancellations.json"))?;
    assert_eq!(
        runner_cancellations["schema"],
        "ub-review.ci_runner_cancellations.v1"
    );
    assert!(json_array_field(&runner_cancellations, "classifications")?.is_empty());
    assert!(
        runner_cancellations["evidence_gaps"]
            .as_array()
            .is_some_and(|gaps| gaps.iter().any(|gap| gap
                .as_str()
                .is_some_and(|gap| gap.contains("audit-log cancellation event count")))),
        "runner cancellation receipt should preserve the audit-log gap: {runner_cancellations:#?}"
    );

    let report = fs::read_to_string(ci_audit.join("audit-report.md"))?;
    for expected in [
        "# CI audit: acme/widgets",
        "Window: 45 days. Inventory-only: no GitHub token, no run history fetched.",
        "### Human review required",
        "`ci-audit/inventory.json#fmt`",
        "`ci-audit/inventory.json#integration`",
        "required-check status unknown",
        "no GitHub token",
    ] {
        assert!(
            report.contains(expected),
            "audit report missing `{expected}`:\n{report}"
        );
    }

    for relative in [
        ".ub-review.toml",
        ".github/workflows/ub-review-gate.yml",
        "docs/ci/ub-review-migration.md",
        "docs/ci/branch-protection-change.md",
    ] {
        assert!(
            !temp.path().join(relative).exists(),
            "audit-ci must not write migration files at repo root: {relative}"
        );
    }
    assert_eq!(
        collect_relative_file_paths(&repo)?,
        vec![".github/workflows/ci.yml"],
        "audit-ci must leave the audited repo unchanged"
    );
    for forbidden in [
        "preview",
        "setup-pr-result.json",
        "setup-pr-error.json",
        "setup-pr-branch-payload.json",
        "setup-pr-pull-payload.json",
    ] {
        assert!(
            !ci_audit.join(forbidden).exists(),
            "audit-ci must not write setup-ci/open-pr artifact `{forbidden}`"
        );
    }

    Ok(())
}

#[cfg(unix)]
fn init_guide_recommended_command(guide: &str, subcommand: &str) -> Result<String> {
    let prefix = format!("ub-review {subcommand} ");
    let mut recommended = false;
    let mut lines = guide.split('\n');
    while let Some(line) = lines.next() {
        let line = line.strip_prefix("   ").unwrap_or(line);
        let fence_length = line.bytes().take_while(|byte| *byte == b'`').count();
        if fence_length >= 3 {
            let language = &line[fence_length..];
            let mut body = Vec::new();
            let mut closed = false;
            for body_line in lines.by_ref() {
                let body_line = body_line.strip_prefix("   ").unwrap_or(body_line);
                if body_line.len() >= fence_length && body_line.bytes().all(|byte| byte == b'`') {
                    closed = true;
                    break;
                }
                body.push(body_line);
            }
            anyhow::ensure!(closed, "guide fence is not closed");
            let command = body.join("\n");
            if recommended && language == "sh" && command.starts_with(&prefix) {
                return Ok(command);
            }
        } else if line == "## Recommended path" {
            recommended = true;
        } else if recommended && let Some(start) = line.find(&prefix) {
            let suffix = match subcommand {
                "doctor" => {
                    "` and fix missing tools or provider keys before trusting the standard gate image."
                }
                "audit-ci" => "` for read-only CI receipts.",
                _ => bail!("unexpected guide subcommand"),
            };
            return line[start..]
                .strip_suffix(suffix)
                .map(str::to_owned)
                .context("legacy command suffix is missing");
        }
    }
    bail!("recommended command is missing: {subcommand}")
}

#[cfg(unix)]
fn verify_init_guide_posix_paths(root_name: &str, config_name: &str) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join(root_name);
    let config = temp.path().join(config_name);
    let guide = temp.path().join("guide.md");
    let empty_path = temp.path().join("empty-path");
    fs::create_dir(&empty_path)?;
    write_file(
        &repo.join(".github/workflows/ci.yml"),
        "name: path-proof\non: [pull_request]\njobs:\n  path_witness:\n    runs-on: ubuntu-latest\n    steps:\n      - run: true\n",
    )?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    let init = Command::new(bin)
        .current_dir(temp.path())
        .env_clear()
        .env("PATH", &empty_path)
        .arg("init")
        .arg(format!("--root={root_name}"))
        .arg(format!("--path={config_name}"))
        .arg("--guide-out")
        .arg(&guide)
        .args(["--profile", "cx23"])
        .fixture_output()?;
    anyhow::ensure!(
        init.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let guide_text = fs::read_to_string(&guide)?;
    let workflow_before = fs::read(repo.join(".github/workflows/ci.yml"))?;
    for subcommand in ["doctor", "audit-ci"] {
        let command = init_guide_recommended_command(&guide_text, subcommand)?;
        let argv_path = temp.path().join(format!("{subcommand}.argv"));
        let script = format!(
            "record_ub_review() {{ printf '%s\\000' \"$@\" > \"$UB_REVIEW_TEST_ARGV\"; \"$UB_REVIEW_TEST_BINARY\" \"$@\"; }}\nalias ub-review=record_ub_review\n{command}"
        );
        let output = Command::new("/bin/sh")
            .current_dir(temp.path())
            .env_clear()
            .env("PATH", &empty_path)
            .env("UB_REVIEW_TEST_BINARY", bin)
            .env("UB_REVIEW_TEST_ARGV", &argv_path)
            .env("UB_REVIEW_TEST_EXPAND", "expanded")
            .env("GITHUB_REPOSITORY", "fixture/path-proof")
            .args(["-c", &script])
            .fixture_output()?;
        let raw_argv = fs::read(&argv_path).context("command did not invoke ub-review")?;
        anyhow::ensure!(raw_argv.last() == Some(&0), "argv is not NUL-terminated");
        let mut argv = Vec::new();
        for argument in raw_argv[..raw_argv.len() - 1].split(|byte| *byte == 0) {
            let argument = std::str::from_utf8(argument)?;
            if let Some(value) = argument.strip_prefix("--config=") {
                argv.extend(["--config".to_owned(), value.to_owned()]);
            } else if let Some(value) = argument.strip_prefix("--root=") {
                argv.extend(["--root".to_owned(), value.to_owned()]);
            } else {
                argv.push(argument.to_owned());
            }
        }
        let expected = if subcommand == "doctor" {
            vec![
                "doctor".to_owned(),
                "--config".to_owned(),
                config_name.to_owned(),
                "--root".to_owned(),
                root_name.to_owned(),
                "--require-core-tools".to_owned(),
            ]
        } else {
            vec![
                "audit-ci".to_owned(),
                "--root".to_owned(),
                root_name.to_owned(),
                "--out".to_owned(),
                "target/ub-review".to_owned(),
            ]
        };
        anyhow::ensure!(
            argv == expected,
            "{subcommand} changed path arguments: {argv:?}"
        );
        if subcommand == "doctor" {
            let stdout = String::from_utf8(output.stdout)?;
            let stderr = String::from_utf8(output.stderr)?;
            anyhow::ensure!(
                stdout.contains("Profile: cx23\n"),
                "doctor did not load the config"
            );
            anyhow::ensure!(
                stderr.contains("required core review tools missing"),
                "doctor did not reach the required-tool check: {stderr}"
            );
        } else {
            anyhow::ensure!(output.status.success(), "audit-ci failed");
            let inventory: serde_json::Value = serde_json::from_slice(&fs::read(
                temp.path().join("target/ub-review/ci-audit/inventory.json"),
            )?)?;
            anyhow::ensure!(inventory["repo"] == "fixture/path-proof");
            anyhow::ensure!(
                inventory["jobs"]
                    .as_array()
                    .is_some_and(|jobs| jobs.len() == 1)
            );
            anyhow::ensure!(inventory["jobs"][0]["job"] == "path_witness");
        }
    }
    anyhow::ensure!(config.is_file());
    anyhow::ensure!(fs::read(repo.join(".github/workflows/ci.yml"))? == workflow_before);
    Ok(())
}

#[cfg(unix)]
#[test]
fn init_guide_posix_commands_preserve_ordinary_paths() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    verify_init_guide_posix_paths("repo", "config.toml")
}

#[cfg(unix)]
#[test]
fn init_guide_posix_commands_preserve_paths_with_spaces() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    verify_init_guide_posix_paths("My Repo", "review config.toml")
}

#[cfg(unix)]
#[test]
fn init_guide_posix_commands_preserve_hostile_paths() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    for name in [
        "quotes ' \"",
        "dollar $UB_REVIEW_TEST_EXPAND $(printf injected)",
        "backticks `printf injected`",
        "separator ; printf injected #",
        "glob * ? [x] \\ tab\t",
        "newline\n```\nrest",
        "-leading-option",
        "unicode café 文",
    ] {
        verify_init_guide_posix_paths(name, &format!("{name}.toml"))?;
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn init_guide_rejects_non_utf8_command_paths_before_writes() -> Result<()> {
    use std::os::unix::ffi::OsStringExt;

    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    for invalid_root in [false, true] {
        let temp = tempfile::tempdir()?;
        let invalid = std::ffi::OsString::from_vec(b"invalid-\xff".to_vec());
        let root = if invalid_root {
            temp.path().join(&invalid)
        } else {
            temp.path().join("repo")
        };
        let config = if invalid_root {
            temp.path().join("config.toml")
        } else {
            temp.path().join(&invalid)
        };
        let guide = temp.path().join("guide.md");
        let empty_path = temp.path().join("empty-path");
        fs::create_dir(&root)?;
        fs::create_dir(&empty_path)?;
        let output = Command::new(env!("CARGO_BIN_EXE_ub-review"))
            .current_dir(temp.path())
            .env_clear()
            .env("PATH", &empty_path)
            .args(["init", "--root"])
            .arg(&root)
            .arg("--path")
            .arg(&config)
            .arg("--guide-out")
            .arg(&guide)
            .fixture_output()?;
        anyhow::ensure!(!output.status.success());
        anyhow::ensure!(
            String::from_utf8_lossy(&output.stderr)
                .contains("POSIX command paths must be valid UTF-8")
        );
        anyhow::ensure!(!config.exists());
        anyhow::ensure!(!guide.exists());
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn init_guide_rejects_carriage_return_command_paths_before_writes() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    for name in ["carriage\rreturn", "pair\r\nreturn"] {
        for invalid_root in [false, true] {
            let temp = tempfile::tempdir()?;
            let root = temp.path().join(if invalid_root { name } else { "repo" });
            let config = temp
                .path()
                .join(if invalid_root { "config.toml" } else { name });
            let guide = temp.path().join("guide.md");
            let empty_path = temp.path().join("empty-path");
            fs::create_dir(&root)?;
            fs::create_dir(&empty_path)?;
            let output = Command::new(env!("CARGO_BIN_EXE_ub-review"))
                .current_dir(temp.path())
                .env_clear()
                .env("PATH", &empty_path)
                .args(["init", "--root"])
                .arg(&root)
                .arg("--path")
                .arg(&config)
                .arg("--guide-out")
                .arg(&guide)
                .fixture_output()?;
            anyhow::ensure!(
                !output.status.success(),
                "init accepted a carriage return in a command path"
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::ensure!(
                stderr.contains("POSIX command paths must not contain carriage returns"),
                "init did not explain the path limitation: {stderr}"
            );
            anyhow::ensure!(!config.exists());
            anyhow::ensure!(!guide.exists());
        }
    }
    Ok(())
}

#[test]
fn init_writes_file_driven_setup_guide_from_repo_scan() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    let fixture_files = [
        (
            "Cargo.toml",
            "[package]\nname = \"init-guide-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "src/lib.rs",
            "#[no_mangle]\npub extern \"C\" fn exported() -> usize {\n    unsafe { 42 }\n}\n",
        ),
        (
            "tests/smoke.rs",
            "#[test]\nfn smoke() {\n    assert_eq!(2 + 2, 4);\n}\n",
        ),
        (
            ".github/workflows/ci.yml",
            "name: CI\non: [pull_request]\nconcurrency:\n  cancel-in-progress: true\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n",
        ),
        (
            "docs/specs/adoption.md",
            "# Adoption contract\n\nThis repo keeps docs claims tied to executable behavior.\n",
        ),
        ("policy/allow.toml", "# owner receipt placeholder\n"),
    ];
    for (relative, contents) in fixture_files {
        write_file(&repo.join(relative), contents)?;
    }
    for (relative, contents) in fixture_files {
        let actual = fs::read_to_string(repo.join(relative))?;
        assert_eq!(
            actual, contents,
            "fixture file `{relative}` must be written exactly before init runs"
        );
    }

    let config = repo.join(".ub-review.toml");
    let guide = repo.join("ub-review-init.md");
    run(
        temp.path(),
        bin,
        &[
            "init",
            "--root",
            path_str(&repo)?,
            "--path",
            path_str(&config)?,
            "--guide-out",
            path_str(&guide)?,
        ],
    )?;

    let config_text = fs::read_to_string(&config)?;
    assert!(
        config_text.contains("profile = \"gh-runner\""),
        "init should still write the starter config:\n{config_text}"
    );
    for forbidden in [
        "policy = \"\"",
        "mode = \"\"",
        "kind = \"bun\"",
        "/home/steven",
    ] {
        assert!(
            !config_text.contains(forbidden),
            "init starter config retained `{forbidden}`:\n{config_text}"
        );
    }
    let guide_text = fs::read_to_string(&guide)?;
    for expected in [
        "# ub-review init guide",
        "Rust package `init-guide-fixture`",
        ".github/workflows/ci.yml",
        "unsafe-review",
        "cargo-allow",
        "## File-driven config proposal",
        "cargo check --workspace --all-targets --locked",
        "Do not materialize any candidate with `setup-ci --accept`",
        "`tests`: review oracle strength",
        "`gate-semantics`",
        "`spec-honesty`",
        "ub-review doctor --config",
        "--require-core-tools",
        "before trusting the standard gate image",
        "ub-review audit-ci --root",
        "ub-review setup-ci --print-pr",
        "--accept <job>=<command>",
        "only audited `adaptive` and `move-to-ub-review-required` recommendations can become generated proof",
        "`move-to-ub-review-required` materializes as required proof",
        "`adaptive` materializes as non-required proof",
        "`keep-required`, `flag-for-human`, risk-pack, nightly, release, deploy, provenance, and compliance jobs remain manual",
        "Branch protection",
    ] {
        assert!(
            guide_text.contains(expected),
            "init guide missing `{expected}`:\n{guide_text}"
        );
    }
    assert!(
        !guide_text.contains("## Audit-ci receipt summary"),
        "fresh init without audit receipts should not add an empty audit summary:\n{guide_text}"
    );

    let failure = run_expect_failure(
        temp.path(),
        bin,
        &[
            "init",
            "--root",
            path_str(&repo)?,
            "--path",
            path_str(&config)?,
            "--guide-out",
            path_str(&guide)?,
        ],
    )?;
    assert!(
        failure.contains("already exists; pass --force"),
        "init must refuse to overwrite config or guide without --force:\n{failure}"
    );

    let collision_result = run_capture_with_env(
        &repo,
        bin,
        &[
            "init",
            "--path",
            "collision.md",
            "--guide-out",
            "./collision.md",
        ],
        &[],
    );
    let collision_failure = match collision_result {
        Ok(output) => {
            bail!("init unexpectedly allowed normalized output path collision:\n{output}")
        }
        Err(error) => error.to_string(),
    };
    assert!(
        collision_failure.contains("--path and --guide-out must name different files"),
        "init must reject normalized output path collisions:\n{collision_failure}"
    );
    assert!(
        !repo.join("collision.md").exists(),
        "collision preflight must not write either output"
    );
    Ok(())
}

#[test]
fn init_guide_summarizes_existing_audit_ci_receipts() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    write_init_audit_ci_fixture(&repo.join("target/ub-review/ci-audit"))?;

    let config = repo.join(".ub-review.toml");
    let guide = repo.join("ub-review-init.md");
    run(
        temp.path(),
        bin,
        &[
            "init",
            "--root",
            path_str(&repo)?,
            "--path",
            path_str(&config)?,
            "--guide-out",
            path_str(&guide)?,
        ],
    )?;

    let config_text = fs::read_to_string(&config)?;
    for forbidden in [
        "ci-audit",
        "integration",
        "unit",
        "move-to-ub-review-required",
        "[[proof.required]]",
    ] {
        assert!(
            !config_text.contains(forbidden),
            "init must not materialize audit recommendations into starter config (`{forbidden}` leaked):\n{config_text}"
        );
    }

    let guide_text = fs::read_to_string(&guide)?;
    for expected in [
        "## Audit-ci receipt summary",
        "Existing audit-ci receipts: `target/ub-review/ci-audit`.",
        "Inventory: 4 jobs for `acme/widgets` over 90 days.",
        "Recommendations: 4 jobs for `acme/widgets` over 90 days.",
        "Right-size to adaptive (`adaptive`):",
        "`integration` from `.github/workflows/ci.yml` - expensive and quiet on unrelated diffs. receipts: `ci-audit/correlation.json#integration`",
        "Move into ub-review/gate (`move-to-ub-review-required`):",
        "`unit` from `.github/workflows/ci.yml`",
        "Keep required (`keep-required`):",
        "Human review required (`flag-for-human`):",
        "Inventory evidence gap: required checks unreadable from tokenless audit.",
        "Recommendation evidence gap: history window truncated.",
        "Acceptable setup-ci candidates (commands still maintainer-supplied):",
        "`integration` (`adaptive`): add `--accept integration=\"<maintainer command>\"` after running the command locally; receipts: `ci-audit/correlation.json#integration`",
        "`unit` (`move-to-ub-review-required`): add `--accept unit=\"<maintainer command>\"` after running the command locally; receipts: `ci-audit/correlation.json#unit`",
        "Leave `keep-required`, `flag-for-human`, risk-pack, nightly, release, deploy, provenance, and compliance jobs manual",
        "Setup boundary: audit receipts do not record runnable commands",
        "explicit `setup-ci --accept <job>=<command>`",
        "only for audited `adaptive` or `move-to-ub-review-required` jobs",
        "## Model-assisted config proposal input",
        "Bounded deterministic inputs: `target/ub-review/ci-audit/inventory.json`, `target/ub-review/ci-audit/recommendations.json`, and `target/ub-review/ci-audit/audit-report.md` when present and readable.",
        "Human audit report: `target/ub-review/ci-audit/audit-report.md` pairs tier summaries with backticked recommendation receipt pointers.",
        "Use recommendation receipts as pointers to supporting audit artifacts; do not infer from workflow names alone.",
        "Setup-ci accepts: 2 audited `adaptive` or `move-to-ub-review-required` jobs may be proposed only with maintainer-supplied commands.",
        "Manual boundary: keep-required, flag-for-human, risk-pack, nightly, release, deploy, provenance, and compliance jobs stay manual unless later receipts retier them.",
        "Evidence gaps: convert unresolved recommendation gaps into verification questions, not config changes.",
        "Proposal boundary: a model or external agent may draft rationale and open questions from these receipts, but must not invent commands, treat model judgment as proof, enable posting/blocking, or mutate branch protection.",
    ] {
        assert!(
            guide_text.contains(expected),
            "init guide missing `{expected}`:\n{guide_text}"
        );
    }
    assert!(
        !guide_text.contains("integration=cargo test"),
        "init must not invent runnable setup-ci --accept commands:\n{guide_text}"
    );
    for forbidden in [
        "--accept fmt=\"<maintainer command>\"",
        "--accept deploy=\"<maintainer command>\"",
    ] {
        assert!(
            !guide_text.contains(forbidden),
            "init guide must not make manual-tier jobs acceptable (`{forbidden}` leaked):\n{guide_text}"
        );
    }
    Ok(())
}

#[test]
fn init_guide_flags_bad_existing_audit_ci_receipts_without_failing() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    write_bad_init_audit_ci_fixture(&repo.join("target/ub-review/ci-audit"));

    let config = repo.join(".ub-review.toml");
    let guide = repo.join("ub-review-init.md");
    run(
        temp.path(),
        bin,
        &[
            "init",
            "--root",
            path_str(&repo)?,
            "--path",
            path_str(&config)?,
            "--guide-out",
            path_str(&guide)?,
        ],
    )?;

    let guide_text = fs::read_to_string(&guide)?;
    for expected in [
        "## Audit-ci receipt summary",
        "Inventory: unavailable; rerun `ub-review audit-ci --out target/ub-review` before setup-ci materialization.",
        "Recommendations: unavailable; rerun `ub-review audit-ci --out target/ub-review` before setup-ci materialization.",
        "Audit receipt evidence gap: `target/ub-review/ci-audit/inventory.json` unreadable:",
        "expected ub-review.ci_inventory.v1",
        "`target/ub-review/ci-audit/recommendations.json` missing; rerun `ub-review audit-ci --out target/ub-review`",
        "`target/ub-review/ci-audit/audit-report.md` missing; rerun `ub-review audit-ci --out target/ub-review`",
        "## Model-assisted config proposal input",
        "Recommendations are unavailable; rerun `ub-review audit-ci --out target/ub-review` before asking a model or external agent to propose setup-ci accepts.",
        "Human audit report: unavailable; rerun `ub-review audit-ci --out target/ub-review` before asking a model or external agent to propose setup-ci accepts.",
        "Receipt gaps: treat missing or unreadable audit receipts as blockers for materialization.",
    ] {
        assert!(
            guide_text.contains(expected),
            "init guide missing `{expected}`:\n{guide_text}"
        );
    }
    Ok(())
}

#[test]
fn init_guide_lists_existing_package_scripts_as_proof_candidates() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    write_file(
        &repo.join("package.json"),
        &serde_json::to_string_pretty(&serde_json::json!({
            "name": "init-js-fixture",
            "scripts": {
                "test": "vitest run",
                "lint": "eslint .",
                "typecheck": "tsc --noEmit",
                "build": "vite build",
                "dev": "vite --host 0.0.0.0",
                "pretest": "node scripts/prepare-fixtures.js",
                "deploy": "wrangler deploy",
                "docker:build": "docker build .",
                "lint;rm": "eslint ."
            }
        }))?,
    )?;
    write_file(&repo.join("pnpm-lock.yaml"), "# lockfile fixture\n")?;
    write_file(&repo.join("src/index.ts"), "export const value = 42;\n")?;

    let config = repo.join(".ub-review.toml");
    let guide = repo.join("ub-review-init.md");
    run(
        temp.path(),
        bin,
        &[
            "init",
            "--root",
            path_str(&repo)?,
            "--path",
            path_str(&config)?,
            "--guide-out",
            path_str(&guide)?,
        ],
    )?;

    let guide_text = fs::read_to_string(&guide)?;
    for expected in [
        "JavaScript/TypeScript (`package.json`)",
        "JavaScript/TypeScript package scripts detected in `package.json`",
        "`test`: `pnpm run test` (script: `vitest run`).",
        "`lint`: `pnpm run lint` (script: `eslint .`).",
        "`typecheck`: `pnpm run typecheck` (script: `tsc --noEmit`).",
        "`build`: `pnpm run build` (script: `vite build`).",
        "No root Cargo manifest detected",
    ] {
        assert!(
            guide_text.contains(expected),
            "init guide missing `{expected}`:\n{guide_text}"
        );
    }
    for unexpected in [
        "pnpm run dev",
        "pnpm run pretest",
        "pnpm run deploy",
        "pnpm run docker:build",
        "pnpm run lint;rm",
        "cargo check --workspace",
    ] {
        assert!(
            !guide_text.contains(unexpected),
            "init guide invented or over-selected `{unexpected}`:\n{guide_text}"
        );
    }
    Ok(())
}

#[test]
fn calibration_guidance_rejects_unsupported_runs_without_changing_thresholds() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    let runs = temp.path().join("runs");
    let supported = serde_json::json!({
        "schema": "ub-review.calibration.v0",
        "repo": "test/repo", "base": "base", "head": "head",
        "run_mode": "intelligent-ci", "gate_policy": "pass",
        "cohort": {
            "provider": "test", "model": "test", "cohort_id": "cohort",
            "shared_prefix_hash": "hash", "cohort_broken": false
        },
        "counts": {
            "lanes_planned": 1, "lanes_executed": 1, "lane_continuations": 1,
            "reporter_questions": 0, "messages": 0, "proof_requests_model_selected": 1,
            "proof_requests_executed": 1, "proof_receipts_routed": 1,
            "lane_conclusions_changed_by_proof": 1,
            "inline_comments_posted": 1, "summary_comments_posted": 0
        },
        "classification": {
            "run_class": "proof-changed-conclusion",
            "suggested_class": "proof-changed-conclusion", "infra_excluded": false,
            "human_classification": "acted-on"
        }
    });
    for i in 0..5 {
        let dir = runs.join(format!("run-{i}/review"));
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("calibration.json"),
            serde_json::to_vec(&supported)?,
        )?;
    }
    for (command, chosen_mode) in [
        ("recommend", "Recommended mode: strict (strict)"),
        ("promote", "Target mode:          strict (strict)"),
    ] {
        let output = Command::new(bin)
            .args([command, "--runs-dir"])
            .arg(&runs)
            .fixture_output()?;
        assert!(output.status.success(), "{command}: {:?}", output.stderr);
        let stdout = String::from_utf8(output.stdout)?;
        assert!(
            stdout.lines().any(|line| line == chosen_mode),
            "{command}: {stdout}"
        );
        assert!(stdout.contains("5 runs"), "{command}: {stdout}");
    }

    let extra_dir = runs.join("nested/incompatible/review");
    fs::create_dir_all(&extra_dir)?;
    let extra_path = extra_dir.join("calibration.json");
    let mut extra = supported;
    extra["schema"] = serde_json::json!("ub-review.calibration.v999");
    extra["classification"]["infra_excluded"] = serde_json::json!(true);
    extra["classification"]["human_classification"] = serde_json::json!("false-positive");
    fs::write(&extra_path, serde_json::to_vec(&extra)?)?;
    for command in ["recommend", "promote"] {
        let output = Command::new(bin)
            .args([command, "--runs-dir"])
            .arg(&runs)
            .fixture_output()?;
        assert!(
            !output.status.success(),
            "{command} silently excluded an incompatible run"
        );
        assert!(
            output.stdout.is_empty(),
            "guidance must not precede admission"
        );
        let stderr = String::from_utf8(output.stderr)?;
        for needle in [
            extra_path.to_str().context("fixture path must be UTF-8")?,
            "ub-review.calibration.v999",
            "expected `ub-review.calibration.v0`",
            "cannot interpret",
        ] {
            assert!(
                stderr.contains(needle),
                "{command}: missing {needle}: {stderr}"
            );
        }
    }

    // The same adverse run under the supported schema must remain in the
    // denominator and prevent a strict recommendation using existing rules.
    extra["schema"] = serde_json::json!("ub-review.calibration.v0");
    fs::write(extra_path, serde_json::to_vec(&extra)?)?;
    for (command, chosen_mode) in [
        ("recommend", "Recommended mode: advisory (advisory)"),
        ("promote", "Target mode:          advisory (advisory)"),
    ] {
        let output = Command::new(bin)
            .args([command, "--runs-dir"])
            .arg(&runs)
            .fixture_output()?;
        assert!(output.status.success(), "{command}: {:?}", output.stderr);
        let stdout = String::from_utf8(output.stdout)?;
        assert!(stdout.contains("6 runs"), "{command}: {stdout}");
        assert!(stdout.contains("16.7%"), "{command}: {stdout}");
        assert!(
            stdout.lines().any(|line| line == chosen_mode),
            "{command}: {stdout}"
        );
    }
    Ok(())
}

#[test]
fn quality_backfill_cli_writes_rolling_artifact_with_source_receipts() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    let run_a = temp.path().join("run-a");
    let run_b = temp.path().join("run-b");
    for (dir, run_id, comments, fills_with_signal, fills_total, llm_events) in [
        (&run_a, "run-a", 2_u64, 1_u64, 2_u64, 0_u64),
        (&run_b, "run-b", 1_u64, 1_u64, 1_u64, 1_u64),
    ] {
        let review_dir = dir.join("review");
        fs::create_dir_all(&review_dir)?;
        fs::write(
            review_dir.join("quality-receipt.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "schema": "ub-review.quality_receipt.v1",
                "run_id": run_id,
                "comments_prepared": comments,
                "fills_with_signal": fills_with_signal,
                "fills_total": fills_total,
                "llm_unavailable_events": llm_events
            }))?,
        )?;
        fs::write(
            review_dir.join("quality-trend.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "schema": "ub-review.quality_trend.v1"
            }))?,
        )?;
    }
    let gh_dir = temp.path().join("github");
    fs::create_dir_all(&gh_dir)?;
    fs::write(
        gh_dir.join("review-threads.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "query": "reviewThreads",
            "nodes": []
        }))?,
    )?;
    let outcomes = gh_dir.join("github-quality-outcomes.json");
    fs::write(
        &outcomes,
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": "ub-review.github_quality_outcomes.v1",
            "source_artifacts": ["review-threads.json"],
            "comments": [
                {"posted": true, "accepted": true, "resolved": true, "reviewer_override": false},
                {"posted": true, "accepted": false, "resolved": true, "reviewer_override": true}
            ],
            "adopted_generated_tests": [{"path": "tests/generated.rs"}]
        }))?,
    )?;
    let previous = temp.path().join("previous-quality-backfill.json");
    fs::write(
        &previous,
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": "ub-review.quality_backfill.v1",
            "comment_acceptance_rate": 0.25,
            "fills_signal_rate": 0.5,
            "llm_unavailable_rate": 0.25,
            "reviewer_override_rate": 0.0
        }))?,
    )?;

    let out = temp.path().join("out");
    let output = Command::new(bin)
        .arg("quality-backfill")
        .arg("--out")
        .arg(&out)
        .arg("--run-dir")
        .arg(&run_a)
        .arg("--run-dir")
        .arg(&run_b)
        .arg("--github-outcomes")
        .arg(&outcomes)
        .arg("--previous")
        .arg(&previous)
        .arg("--window-days")
        .arg("30")
        .fixture_output()?;
    assert!(
        output.status.success(),
        "quality-backfill failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let artifact: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/quality-backfill.json"))?)?;

    assert_eq!(artifact["schema"], "ub-review.quality_backfill.v1");
    assert_eq!(artifact["window_scope"], "rolling_v1");
    assert_eq!(artifact["window_runs"], 2);
    assert_eq!(artifact["comments_prepared"], 3);
    assert_eq!(artifact["comments_posted"], 2);
    assert_eq!(artifact["comments_accepted"], 1);
    assert_eq!(artifact["comments_resolved"], 2);
    assert_eq!(artifact["comment_acceptance_rate"], 0.5);
    assert_eq!(artifact["comment_resolution_rate"], 1.0);
    assert_eq!(artifact["reviewer_overrides"], 1);
    assert_eq!(artifact["reviewer_override_rate"], 0.5);
    assert_eq!(artifact["adopted_generated_tests"], 1);
    assert_eq!(artifact["trend"]["comment_acceptance_rate_delta"], 0.25);
    assert_eq!(artifact["trend"]["llm_unavailable_rate_delta"], 0.25);
    let sources = artifact["source_artifacts"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("source_artifacts is not an array"))?;
    assert!(
        sources.len() >= 7,
        "expected run, GitHub, raw, and previous sources"
    );
    for source in sources {
        let source = source
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("source_artifacts entry is not a string"))?;
        assert!(
            out.join(source).is_file(),
            "source artifact was not copied into the backfill tree: {source}"
        );
    }
    Ok(())
}

#[test]
fn quality_backfill_cli_records_missing_trend_without_failing() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    let run = temp.path().join("run-without-trend");
    let review_dir = run.join("review");
    fs::create_dir_all(&review_dir)?;
    fs::write(
        review_dir.join("quality-receipt.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": "ub-review.quality_receipt.v1",
            "run_id": "run-without-trend",
            "comments_prepared": 1,
            "fills_with_signal": 0,
            "fills_total": 0,
            "llm_unavailable_events": 0
        }))?,
    )?;

    let out = temp.path().join("out");
    let output = Command::new(bin)
        .arg("quality-backfill")
        .arg("--out")
        .arg(&out)
        .arg("--run-dir")
        .arg(&run)
        .arg("--window-days")
        .arg("30")
        .fixture_output()?;
    assert!(
        output.status.success(),
        "quality-backfill should keep receipt-only historical runs\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let artifact: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/quality-backfill.json"))?)?;
    assert_eq!(artifact["window_runs"], 1);
    assert_eq!(artifact["comments_prepared"], 1);
    let source_artifacts = artifact["source_artifacts"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("source_artifacts is not an array"))?;
    assert_eq!(
        source_artifacts.len(),
        1,
        "missing trend provenance must not synthesize a source artifact"
    );
    let copied_receipt = source_artifacts[0]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("source_artifacts entry is not a string"))?;
    assert!(
        out.join(copied_receipt).is_file(),
        "run receipt source should still be copied: {copied_receipt}"
    );
    let missing = artifact["missing"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("missing[] is not an array"))?;
    assert!(
        missing.iter().any(|entry| {
            entry["field"] == "source_artifacts.quality_trend"
                && entry["reason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("run-without-trend"))
                && entry["source_artifact"] == copied_receipt
        }),
        "quality-backfill should receipt missing trend provenance: {missing:#?}"
    );
    Ok(())
}

#[test]
fn plan_and_dry_run_write_expected_packet_tree() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join("src"))?;
    fs::create_dir_all(repo.join("tests"))?;
    write_file(
        &repo.join("Cargo.toml"),
        r#"[package]
name = "bun-rab-mini"
version = "0.1.0"
edition = "2024"

[lib]
path = "src/lib.rs"
"#,
    )?;
    write_file(
        &repo.join("src/lib.rs"),
        r#"pub fn active_len(len: usize) -> usize {
    len
}
"#,
    )?;
    write_file(
        &repo.join("tests/rab.rs"),
        r#"#[test]
fn active_len_tracks_view() {
    assert_eq!(bun_rab_mini::active_len(4), 4);
}
"#,
    )?;

    run(&repo, "git", &["init"])?;
    run(
        &repo,
        "git",
        &["config", "user.email", "ub-review@example.invalid"],
    )?;
    run(&repo, "git", &["config", "user.name", "UB Review Test"])?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "baseline"])?;

    write_file(
        &repo.join("src/lib.rs"),
        r#"pub fn active_len(len: usize) -> usize {
    let ptr = &len as *const usize;
    unsafe { *ptr }
}
"#,
    )?;
    write_file(
        &repo.join("tests/rab.rs"),
        r#"#[test]
fn active_len_tracks_view_after_resize() {
    assert_eq!(bun_rab_mini::active_len(8), 8);
}
"#,
    )?;
    run(&repo, "git", &["add", "."])?;
    run(
        &repo,
        "git",
        &["commit", "-m", "touch rust behavior and tests"],
    )?;

    let out = temp.path().join("packet");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    run(
        temp.path(),
        bin,
        &[
            "plan",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
        ],
    )?;
    run(
        temp.path(),
        bin,
        &[
            "run",
            "--dry-run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--run-pass",
            "opened",
            "--no-github-summary",
        ],
    )?;

    for path in [
        "input/changed-files.txt",
        "input/diff.patch",
        "input/diff-context.json",
        "events.ndjson",
        "work_queue.json",
        "work_events.ndjson",
        "task_ledger_events.ndjson",
        "resolved-profile.json",
        "resolved-plan.json",
        "resolved-tools.json",
        "tool-status.json",
        "tool-gate-outcomes.json",
        "running-summary.md",
        "sensors/tokmd/ub-review-sensor-status.json",
        "sensors/cargo-allow/ub-review-sensor-status.json",
        "sensors/ripr/ub-review-sensor-status.json",
        "sensors/unsafe-review/ub-review-sensor-status.json",
        "sensors/ast-grep/ub-review-sensor-status.json",
        "sensors/actionlint/ub-review-sensor-status.json",
        "review/shared_context.md",
        "review/shared_context_cache_block.md",
        "review/shared_context_hash.txt",
        "review/cache_manifest.json",
        "review/cache_events.ndjson",
        "review/pr_thread_context.json",
        "review/terminal_state.json",
        "review/gate_outcome.json",
        "review/resolved-tools.json",
        "review/tool-status.json",
        "review/tool-gate-outcomes.json",
        "review/provider-preflight-status.json",
        "review/metrics.json",
        "review/ub-review-cost.json",
        "review/floor-trend.json",
        "review/fill-ledger.json",
        "review/quality-receipt.json",
        "review/quality-trend.json",
        "review/scheduler.json",
        "review/task_ledger_snapshot.json",
        "review/review.json",
        "review/review.md",
        "review/candidates.json",
        "review/observations.json",
        "review/unique_observations.json",
        "review/merged_observations.json",
        "review/dropped_observations.json",
        "review/orchestrator_plan.json",
        "review/final_orchestrator_plan.json",
        "review/follow_up_results.json",
        "review/follow_up_outputs.json",
        "review/follow_up_evidence.json",
        "review/resolved_candidates.json",
        "review/prior_resolved_candidates.json",
        "review/witnesses.json",
        "review/witness_registry.json",
        "review/proof_requests.json",
        "review/proof_planner_input.json",
        "review/proof_planner_output.json",
        "review/proof_receipts.json",
        "review/receipt_routes.json",
        "review/proof_plan.md",
        "review/resource_leases.json",
        "review/resource_plan.md",
        "candidates.ndjson",
        "follow_up_questions.ndjson",
        "follow_up_results.ndjson",
        "follow_up_outputs.ndjson",
        "resolved_candidates.ndjson",
        "proof_requests.ndjson",
        "proof_tasks.ndjson",
        "proof_receipts.ndjson",
        "receipt_routes.ndjson",
        "tool_gate_outcomes.ndjson",
        "witnesses.ndjson",
        "resource_leases.ndjson",
        "review/github-review-skip.json",
    ] {
        assert!(out.join(path).exists(), "missing {}", path);
    }
    assert!(out.join("candidates").is_dir());
    assert!(out.join("proof_requests").is_dir());
    assert!(out.join("questions").is_dir());

    let task_ledger: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/task_ledger_snapshot.json"))?)?;
    let task_snapshots = task_ledger["tasks"]
        .as_array()
        .context("task-ledger snapshot tasks must be an array")?;
    if task_snapshots.is_empty()
        || task_snapshots.iter().any(|task| {
            task.pointer("/state/TerminallyDeclined")
                .and_then(serde_json::Value::as_str)
                != Some("Refused")
                || task
                    .pointer("/timing/process_started_at")
                    .is_none_or(|value| !value.is_null())
        })
    {
        bail!("dry-run sensors must be declined without fabricated process timing");
    }

    assert!(!out.join("review/github-review.json").exists());
    let github_skip: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/github-review-skip.json"))?)?;
    assert_eq!(github_skip["status"], "skipped");
    assert_eq!(github_skip["review_payload_status"], "skipped_empty_smoke");
    assert_eq!(github_skip["terminal_state"], "artifact-only");
    assert!(github_skip["github_review_json"].is_null());
    assert_eq!(github_skip["run_pass"], "opened");
    let artifact_body = fs::read_to_string(out.join("review/review.md"))?;
    assert!(artifact_body.contains("## Confirmed findings"));
    assert!(artifact_body.contains("## Missing or failed evidence"));
    assert!(artifact_body.contains("## Model lanes"));
    let review: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/review.json"))?)?;
    assert_eq!(review["mode"], "review-byok");
    assert_eq!(review["review_profile"], "bun-ub-v0");
    // No --provider-policy flag and no [providers].policy in the fixture
    // config: the resolved policy stays `auto` (built-in minimax-primary
    // semantics), recorded as what it is rather than as a value nobody set.
    assert_eq!(review["provider_policy"], "auto");
    assert_eq!(review["model_provider_policy"], "auto");
    assert_eq!(review["runtime_profile"], "gh-runner");
    assert_eq!(review["run_pass"], "opened");
    assert_eq!(review["depth"], "standard");
    assert_eq!(review["lane_width"], 10);
    assert_eq!(review["model_concurrency"], 8);
    assert_eq!(review["max_model_calls"], 14);
    let resolved_profile: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("resolved-profile.json"))?)?;
    assert_eq!(resolved_profile["schema"], "ub-review.resolved_profile.v1");
    assert_eq!(resolved_profile["selected_profile"], "gh-runner");
    assert_eq!(resolved_profile["selected_review_profile"], "bun-ub-v0");
    assert_eq!(resolved_profile["selected_runtime_profile"], "gh-runner");
    assert_eq!(resolved_profile["review_profile"]["name"], "bun-ub-v0");
    assert_eq!(resolved_profile["review_profile"]["repo_kind"], "bun");
    assert_eq!(
        resolved_profile["profile"]["limits"]["tests"],
        serde_json::json!(2)
    );
    assert_eq!(
        resolved_profile["profile"]["limits"]["sensor_jobs"],
        serde_json::json!(4)
    );
    assert_eq!(
        resolved_profile["profile"]["budgets"]["proof_max_focused_tests"],
        serde_json::json!(1)
    );
    assert_eq!(
        resolved_profile["profile"]["budgets"]["proof_command_timeout_sec"],
        serde_json::json!(300)
    );
    assert_eq!(
        resolved_profile["profile"]["budgets"]["proof_cpu"],
        serde_json::json!(2)
    );
    assert_eq!(
        resolved_profile["profile"]["budgets"]["proof_memory_mb"],
        serde_json::json!(2048)
    );
    assert_eq!(
        resolved_profile["profile"]["budgets"]["default_timeout_sec"],
        serde_json::json!(1800)
    );
    assert_eq!(
        resolved_profile["profile"]["budgets"]["hard_timeout_sec"],
        serde_json::json!(3600)
    );
    assert_eq!(
        resolved_profile["profile"]["trusted_repo"]["pass_triggers"],
        serde_json::json!(["opened", "ready_for_review"])
    );
    assert_eq!(
        resolved_profile["profile"]["trusted_repo"]["synchronize"],
        serde_json::json!(false)
    );
    assert_eq!(
        resolved_profile["review_body"]["include_successful_lane_table"],
        serde_json::json!(false)
    );
    assert_eq!(
        resolved_profile["review_body"]["include_provider_table"],
        serde_json::json!("on_failure")
    );
    assert_eq!(
        resolved_profile["review_body"]["include_execution_summary"],
        serde_json::json!("none")
    );
    assert_eq!(resolved_profile["review"]["posting_engine"], "artifact");
    assert!(resolved_profile["tools"]["tokmd"]["enabled"].as_bool() == Some(true));
    let resolved_plan: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("resolved-plan.json"))?)?;
    assert_eq!(resolved_plan["schema"], "ub-review.resolved_plan.v1");
    assert_eq!(resolved_plan["review_profile"], "bun-ub-v0");
    assert_eq!(resolved_plan["profile_name"], "gh-runner");
    assert_eq!(resolved_plan["runtime_profile"], "gh-runner");
    assert_eq!(resolved_plan["run_pass"], "opened");
    assert_eq!(resolved_plan["diff_class"], "source-ub");
    assert_eq!(
        resolved_plan["language_mix"]["languages"],
        serde_json::json!(["rust"])
    );
    assert_eq!(
        resolved_plan["language_mix"]["primary_language"],
        serde_json::json!("rust")
    );
    assert_eq!(
        resolved_plan["language_mix"]["mixed_language"],
        serde_json::json!(false)
    );
    assert!(
        resolved_plan["language_mix"]["surfaces"]
            .as_array()
            .is_some_and(|surfaces| {
                surfaces.iter().any(|surface| surface == "source")
                    && surfaces.iter().any(|surface| surface == "tests")
            })
    );
    assert_eq!(resolved_plan["budgets"]["default_timeout_sec"], 1800);
    assert_eq!(resolved_plan["budgets"]["hard_timeout_sec"], 3600);
    assert_eq!(resolved_plan["budgets"]["proof_max_focused_tests"], 1);
    assert_eq!(resolved_plan["budgets"]["proof_total_timeout_sec"], 600);
    assert_eq!(resolved_plan["budgets"]["proof_disk_mb"], 1024);
    assert_eq!(
        resolved_plan["trusted_repo"]["pass_triggers"],
        serde_json::json!(["opened", "ready_for_review"])
    );
    assert_eq!(
        resolved_plan["trusted_repo"]["synchronize"],
        serde_json::json!(false)
    );
    assert_eq!(
        resolved_plan["review_body"]["include_successful_lane_table"],
        serde_json::json!(false)
    );
    assert_eq!(
        resolved_plan["review_body"]["include_sensor_table"],
        serde_json::json!("on_failure")
    );
    assert_eq!(resolved_plan["limits"]["sensor_jobs"], 4);
    assert_eq!(resolved_plan["selectors"]["run_pass"], "opened");
    assert_eq!(resolved_plan["selectors"]["depth"], "standard");
    assert_eq!(resolved_plan["selectors"]["lane_width"], 10);
    assert_eq!(resolved_plan["selectors"]["model_concurrency"], 8);
    assert_eq!(resolved_plan["selectors"]["max_model_calls"], 14);
    assert_eq!(resolved_plan["selectors"]["lanes"], serde_json::json!([]));
    assert_eq!(
        resolved_plan["selectors"]["except_lanes"],
        serde_json::json!([])
    );
    assert_eq!(resolved_plan["selectors"]["tools"], serde_json::json!([]));
    assert_eq!(
        resolved_plan["selectors"]["except_tools"],
        serde_json::json!([])
    );
    assert_eq!(
        resolved_plan["selectors"]["effective_model_lanes"]
            .as_array()
            .map(std::vec::Vec::len),
        Some(10)
    );
    assert!(out.join("lanes/ub-memory-lifetime.md").exists());
    assert!(
        !out.join("lanes/ub.md").exists(),
        "lane packets should reflect routed effective lanes, not stale default lanes"
    );
    let resolved_tools: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/resolved-tools.json"))?)?;
    assert_eq!(resolved_tools["schema"], "ub-review.resolved_tools.v1");
    assert_eq!(resolved_tools["runtime_profile"], "gh-runner");
    assert!(resolved_tools["tools"].as_array().is_some_and(|tools| {
        tools.iter().any(|tool| {
            tool["id"] == "tokmd"
                && tool["required_if"] == "always"
                && tool["planned_run"] == true
                && tool["artifact_paths"].as_array().is_some_and(|paths| {
                    paths.iter().any(|path| path == "sensors/tokmd/analyze.md")
                })
        })
    }));
    let tools = resolved_tools["tools"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("resolved tools must be an array"))?;
    let cargo_allow = tools
        .iter()
        .find(|tool| tool["id"] == "cargo-allow")
        .ok_or_else(|| anyhow::anyhow!("cargo-allow resolved tool missing"))?;
    assert_eq!(cargo_allow["class"], "static");
    assert_eq!(cargo_allow["required_if"], "source-exception-changed");
    assert_eq!(
        cargo_allow["required_reason"],
        "source-tree exception surface changed"
    );
    let cargo_allow_paths = cargo_allow["artifact_paths"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("cargo-allow artifact_paths must be an array"))?;
    assert!(
        cargo_allow_paths
            .iter()
            .any(|path| path == "sensors/cargo-allow/cargo-allow.receipt.json")
    );
    assert!(
        cargo_allow_paths
            .iter()
            .any(|path| path == "sensors/cargo-allow/cargo-allow.md")
    );
    match (
        cargo_allow["planned_run"].as_bool(),
        cargo_allow["plan_reason"].as_str(),
    ) {
        (Some(false), Some("cargo-allow policy config not found")) => {}
        (Some(false), Some(CARGO_ALLOW_FOREIGN_REASON)) => {}
        (Some(true), Some("source-tree exception surface changed")) => {}
        _ => bail!("unexpected cargo-allow plan state: {cargo_allow}"),
    }
    assert!(resolved_tools["tools"].as_array().is_some_and(|tools| {
        tools.iter().any(|tool| {
            tool["id"] == "coverage"
                && tool["class"] == "coverage"
                && tool["enabled"] == false
                && tool["required_if"] == "manual"
                && tool["planned_run"] == false
                && tool["plan_reason"] == "disabled by config"
                && tool["requires_lease"] == true
                && tool["artifact_paths"].as_array().is_some_and(|paths| {
                    paths
                        .iter()
                        .any(|path| path == "sensors/coverage/status.json")
                        && paths
                            .iter()
                            .any(|path| path == "sensors/coverage/lcov.info")
                })
        })
    }));
    let tool_status: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/tool-status.json"))?)?;
    assert_eq!(tool_status["schema"], "ub-review.tool_status.v1");
    let ripr_status = tool_status["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|tool| tool["id"] == "ripr"))
        .ok_or_else(|| anyhow::anyhow!("ripr tool status missing"))?;
    assert!(ripr_status["timeout_sec"].as_u64().is_some());
    assert!(ripr_status["artifact_budget_mb"].as_u64().is_some());
    assert!(ripr_status["requires_lease"].as_bool().is_some());
    assert_eq!(
        ripr_status["status"], "skipped",
        "dry-run must not execute ripr: {ripr_status}"
    );
    if ripr_status["planned_run"].as_bool() == Some(true) {
        assert_eq!(ripr_status["reason"], "dry-run; sensor not executed");
    } else {
        assert!(
            ripr_status["reason"]
                .as_str()
                .is_some_and(|reason| !reason.is_empty()),
            "unplanned dry-run ripr status must explain why it skipped: {ripr_status}"
        );
    }
    let cargo_allow_status = tool_status["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|tool| tool["id"] == "cargo-allow"))
        .ok_or_else(|| anyhow::anyhow!("cargo-allow tool status missing"))?;
    match (
        cargo_allow_status["planned_run"].as_bool(),
        cargo_allow_status["status"].as_str(),
        cargo_allow_status["reason"].as_str(),
    ) {
        (Some(false), Some("skipped"), Some("cargo-allow policy config not found")) => {}
        (Some(false), Some("skipped"), Some(CARGO_ALLOW_FOREIGN_REASON)) => {}
        (Some(true), Some("skipped"), Some("dry-run; sensor not executed")) => {}
        _ => bail!("unexpected cargo-allow tool status: {cargo_allow_status}"),
    }
    assert!(tool_status["tools"].as_array().is_some_and(|tools| {
        tools.iter().any(|tool| {
            tool["id"] == "coverage"
                && tool["class"] == "coverage"
                && tool["planned_run"] == false
                && tool["status"] == "skipped"
                && tool["reason"] == "disabled by config"
        })
    }));
    let root_resolved_tools: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("resolved-tools.json"))?)?;
    assert_eq!(root_resolved_tools, resolved_tools);
    let root_tool_status: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("tool-status.json"))?)?;
    assert_eq!(root_tool_status, tool_status);
    let tool_gate_outcomes: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/tool-gate-outcomes.json"))?)?;
    assert_eq!(
        tool_gate_outcomes["schema"],
        "ub-review.tool_gate_outcomes.v1"
    );
    assert_eq!(tool_gate_outcomes["runtime_profile"], "gh-runner");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(
            out.join("tool-gate-outcomes.json")
        )?)?,
        tool_gate_outcomes
    );
    let outcome_lines = fs::read_to_string(out.join("tool_gate_outcomes.ndjson"))?
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    assert_eq!(
        outcome_lines,
        tool_gate_outcomes["outcomes"]
            .as_array()
            .map(std::vec::Vec::len)
            .unwrap_or_default()
    );
    let capped_out = temp.path().join("packet-capped");
    run(
        temp.path(),
        bin,
        &[
            "run",
            "--dry-run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&capped_out)?,
            "--runtime-profile",
            "cx23",
            "--run-pass",
            "ready_for_review",
            "--model-concurrency",
            "99",
            "--model-mode",
            "off",
            "--no-github-summary",
        ],
    )?;
    let capped_review: serde_json::Value =
        serde_json::from_slice(&fs::read(capped_out.join("review/review.json"))?)?;
    assert_eq!(capped_review["runtime_profile"], "cx23");
    assert_eq!(capped_review["run_pass"], "ready_for_review");
    assert_eq!(capped_review["model_concurrency"], 12);
    let capped_resolved_plan: serde_json::Value =
        serde_json::from_slice(&fs::read(capped_out.join("resolved-plan.json"))?)?;
    assert_eq!(capped_resolved_plan["runtime_profile"], "cx23");
    assert_eq!(capped_resolved_plan["run_pass"], "ready_for_review");
    assert_eq!(capped_resolved_plan["limits"]["llm_in_flight"], 12);
    assert_eq!(capped_resolved_plan["limits"]["sensor_jobs"], 2);
    assert_eq!(
        capped_resolved_plan["budgets"]["proof_max_focused_tests"],
        2
    );
    assert_eq!(capped_resolved_plan["budgets"]["proof_cpu"], 1);
    assert_eq!(capped_resolved_plan["budgets"]["proof_memory_mb"], 1024);
    assert_eq!(capped_resolved_plan["budgets"]["hard_timeout_sec"], 3600);
    assert_eq!(capped_resolved_plan["selectors"]["model_concurrency"], 12);
    assert_eq!(
        capped_resolved_plan["selectors"]["run_pass"],
        "ready_for_review"
    );
    let full_out = temp.path().join("packet-full-profile");
    run(
        temp.path(),
        bin,
        &[
            "run",
            "--dry-run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&full_out)?,
            "--runtime-profile",
            "gh-runner-full",
            "--model-mode",
            "off",
            "--no-github-summary",
        ],
    )?;
    let full_resolved_plan: serde_json::Value =
        serde_json::from_slice(&fs::read(full_out.join("resolved-plan.json"))?)?;
    assert_eq!(full_resolved_plan["runtime_profile"], "gh-runner-full");
    assert_eq!(full_resolved_plan["budgets"]["mutation"], true);
    assert_eq!(full_resolved_plan["budgets"]["sanitizer"], true);
    assert_eq!(
        full_resolved_plan["trusted_repo"]["pass_triggers"],
        serde_json::json!(["opened", "ready_for_review"])
    );
    assert!(resolved_plan["sensors"].as_array().is_some_and(|sensors| {
        sensors
            .iter()
            .any(|sensor| sensor["id"] == "tokmd" && sensor["run"] == true)
    }));
    assert!(
        resolved_plan["lanes"]
            .as_array()
            .is_some_and(|lanes| { lanes.iter().any(|lane| lane["id"] == "source-route") })
    );
    assert_eq!(
        review["pr_thread_context"]["schema"],
        "ub-review.pr_thread_context.v1"
    );
    assert!(
        review["pr_thread_context"]["status"]
            .as_str()
            .is_some_and(|status| matches!(status, "seeded" | "absent" | "unavailable"))
    );
    let pr_thread_context: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/pr_thread_context.json"))?)?;
    assert_eq!(pr_thread_context, review["pr_thread_context"]);
    let terminal_state: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/terminal_state.json"))?)?;
    assert_eq!(terminal_state, review["terminal_state"]);
    assert_eq!(terminal_state["schema"], "ub-review.terminal_state.v1");
    assert_eq!(terminal_state["status"], "artifact-only");
    let gate_outcome: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/gate_outcome.json"))?)?;
    assert_eq!(gate_outcome["schema"], "ub-review.gate_outcome.v1");
    assert_eq!(gate_outcome["conclusion"], "pass");
    assert_eq!(gate_outcome["terminal_status"], terminal_state["status"]);
    assert_eq!(gate_outcome["reasons"], serde_json::json!([]));
    assert_eq!(gate_outcome["tool_gates"]["evaluated"], 0);
    let shared_context = fs::read_to_string(out.join("review/shared_context.md"))?;
    assert!(shared_context.contains("- Changed languages: `rust`"));
    assert!(shared_context.contains("- Changed surfaces: `source, tests`"));
    assert!(shared_context.contains("- Primary language: `rust`"));
    assert!(shared_context.contains("- Mixed-language diff: `false`"));
    assert!(shared_context.contains("## Initial Work Queue"));
    assert!(shared_context.contains("- Rule: pending work is unfinished, not missing evidence."));
    assert!(shared_context.contains("### Ready Initial Packet Receipts"));
    assert!(shared_context.contains("### Pending Initial Packet Tasks"));
    assert!(shared_context.contains("## PR Thread Context"));
    assert!(shared_context.contains("- Status: `"));
    let shared_context_cache_block =
        fs::read_to_string(out.join("review/shared_context_cache_block.md"))?;
    assert_eq!(shared_context_cache_block, shared_context);
    let shared_context_hash = fs::read_to_string(out.join("review/shared_context_hash.txt"))?;
    let shared_context_hash = shared_context_hash.trim();
    assert_eq!(
        Some(shared_context_hash),
        review["shared_context_id"].as_str()
    );
    let cache_manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/cache_manifest.json"))?)?;
    assert_eq!(cache_manifest["schema"], "ub-review.cache_manifest.v1");
    assert_eq!(cache_manifest["shared_context_hash"], shared_context_hash);
    assert_eq!(
        cache_manifest["cache_block_path"],
        "review/shared_context_cache_block.md"
    );
    assert_eq!(
        cache_manifest["explicit_cache_endpoint"],
        "anthropic-messages"
    );
    let cache_events = fs::read_to_string(out.join("review/cache_events.ndjson"))?;
    assert!(cache_events.contains("\"kind\":\"shared_context_prepared\""));
    let metrics: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/metrics.json"))?)?;
    let cost: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/ub-review-cost.json"))?)?;
    assert_eq!(cost["schema"], "ub-review.cost_receipt.v1");
    assert!(cost.get("suggested_fill_seconds").is_none());
    assert!(
        ["github-hosted", "self-hosted", "local", "unknown"]
            .contains(&cost["runner_kind"].as_str().unwrap_or_default())
    );
    assert_eq!(cost["target_minutes"], 30);
    assert_eq!(cost["cap_minutes"], 60);
    assert!(cost["fallback_used"].as_bool().is_some());
    assert!(cost["required_floor_wall_seconds"].is_null());
    assert!(cost["estimated_cost_usd"].is_null());
    assert_eq!(
        cost["llm_seconds"].as_f64().unwrap_or_default(),
        metrics["run"]["model_call_duration_ms_sum"]
            .as_u64()
            .unwrap_or_default() as f64
            / 1000.0
    );
    assert_eq!(
        cost["tokens"]["cached_input"],
        metrics["models"]["prompt_cache_read_input_tokens"]
    );
    for pointer in [
        "/tokens/fresh_input",
        "/tokens/cached_input",
        "/tokens/output",
        "/cost_basis/runner_minutes",
    ] {
        assert!(
            cost.pointer(pointer)
                .and_then(serde_json::Value::as_f64)
                .is_some(),
            "missing non-negative cost field {pointer}"
        );
    }
    let missing_cost_fields = cost["missing"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("cost missing[] absent"))?
        .iter()
        .filter_map(|entry| entry["field"].as_str())
        .collect::<std::collections::BTreeSet<_>>();
    assert!(missing_cost_fields.contains("required_floor_wall_seconds"));
    assert!(missing_cost_fields.contains("cost_basis.linux_minute_rate_usd"));
    assert!(missing_cost_fields.contains("estimated_cost_usd"));
    assert!(missing_cost_fields.contains("cache.cargo"));
    let floor_trend: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/floor-trend.json"))?)?;
    assert_eq!(floor_trend["schema"], "ub-review.floor_trend.v1");
    assert_eq!(floor_trend["run_id"], cost["run_id"]);
    assert_eq!(floor_trend["window_scope"], "single_run_v1");
    assert_eq!(floor_trend["window_runs"], 1);
    let as_of = floor_trend["as_of"].as_str().unwrap_or_default();
    assert_eq!(as_of.len(), "2026-06-12".len());
    assert_eq!(as_of.chars().nth(4), Some('-'));
    assert_eq!(as_of.chars().nth(7), Some('-'));
    let floor_releases = floor_trend["releases"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("floor-trend releases[] absent"))?;
    assert_eq!(floor_releases.len(), 1);
    assert_eq!(floor_releases[0]["sample_runs"], 1);
    assert_eq!(
        floor_releases[0]["fallback_used_rate"],
        if cost["fallback_used"] == true {
            1.0
        } else {
            0.0
        }
    );
    assert!(floor_trend["trend"]["floor_creep_detected"].is_null());
    assert!(floor_trend["trend"]["cache_hit_rate_delta"].is_null());
    assert!(floor_trend["trend"]["avg_cost_delta_usd"].is_null());
    let missing_floor_fields = floor_trend["missing"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("floor-trend missing[] absent"))?
        .iter()
        .filter_map(|entry| entry["field"].as_str())
        .collect::<std::collections::BTreeSet<_>>();
    assert!(missing_floor_fields.contains("trend.floor_creep_detected"));
    assert!(missing_floor_fields.contains("trend.cache_hit_rate_delta"));
    assert!(missing_floor_fields.contains("trend.avg_cost_delta_usd"));
    let fill_ledger: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/fill-ledger.json"))?)?;
    assert_eq!(fill_ledger["schema"], "ub-review.fill_ledger.v1");
    assert_eq!(fill_ledger["catalog_scope"], "executed_work_queue_v1");
    assert_eq!(fill_ledger["run_id"], cost["run_id"]);
    let fill_entries = fill_ledger["entries"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("fill-ledger entries[] absent"))?;
    assert!(
        fill_entries.iter().any(|entry| {
            entry["kind"] == "sensor"
                && entry["selected"].as_bool().is_some()
                && entry["selection_reason"]
                    .as_str()
                    .is_some_and(|reason| !reason.is_empty())
                && entry["cost"].as_str().is_some_and(|cost| !cost.is_empty())
                && entry["time_spent_sec"].as_f64().is_some()
        }),
        "fill ledger should record optional sensor selection receipts"
    );
    assert!(
        fill_entries
            .iter()
            .any(|entry| entry["kind"] == "proof-skip" && entry["selected"] == false),
        "fill ledger should preserve deterministic skipped proof options"
    );
    for (check_id, expected_signal) in [
        (
            "mutation",
            "runtime mutation check for targeted test oracle strength",
        ),
        (
            "sanitizer",
            "sanitizer runtime witness for memory-safety regressions",
        ),
    ] {
        assert!(
            fill_entries.iter().any(|entry| {
                entry["check_id"] == check_id
                    && entry["kind"] == "proof-skip"
                    && entry["selected"] == false
                    && entry["cost"] == check_id
                    && entry["expected_signal"] == expected_signal
                    && entry["selection_reason"]
                        .as_str()
                        .is_some_and(|reason| reason.contains("does not lease"))
            }),
            "fill ledger should explain skipped {check_id} heavy witness"
        );
    }
    let proof_planner_output: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/proof_planner_output.json"))?)?;
    let planner_skips = proof_planner_output["skip"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("proof planner skip[] absent"))?;
    for check_id in ["mutation", "sanitizer"] {
        assert!(
            planner_skips.iter().any(|skip| {
                skip["kind"] == check_id
                    && skip["reason"]
                        .as_str()
                        .is_some_and(|reason| reason.contains("risk-pack/manual-heavy profile"))
            }),
            "proof planner should receipt skipped {check_id} heavy witness"
        );
    }
    let quality: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/quality-receipt.json"))?)?;
    assert_eq!(quality["schema"], "ub-review.quality_receipt.v1");
    assert_eq!(quality["run_id"], cost["run_id"]);
    assert_eq!(quality["run_id"], fill_ledger["run_id"]);
    assert_eq!(
        quality["review_payload_status"],
        metrics["review_payload_status"]
    );
    assert_eq!(
        quality["comments_prepared"],
        metrics["github_review_comments"]
    );
    assert!(quality["comments_posted"].is_null());
    assert!(quality["comments_accepted"].is_null());
    assert!(quality["comments_resolved"].is_null());
    assert!(quality["reviewer_overrides"].is_null());
    assert!(quality["adopted_generated_tests"].is_null());
    assert_eq!(
        quality["comments_off_diff_rejected"],
        metrics["off_diff_candidates_rejected"]
    );
    let selected_fill_count = fill_entries
        .iter()
        .filter(|entry| entry["selected"] == true)
        .count() as u64;
    let selected_signal_count = fill_entries
        .iter()
        .filter(|entry| {
            entry["selected"] == true
                && entry["actual_signal"]
                    .as_str()
                    .is_some_and(|signal| !signal.trim().is_empty())
        })
        .count() as u64;
    assert_eq!(quality["fills_total"], selected_fill_count);
    assert_eq!(quality["fills_with_signal"], selected_signal_count);
    assert_eq!(
        quality["fallback_used_lanes"],
        metrics["models"]["model_fallbacks_used"]
    );
    let missing_quality_fields = quality["missing"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("quality missing[] absent"))?
        .iter()
        .filter_map(|entry| entry["field"].as_str())
        .collect::<std::collections::BTreeSet<_>>();
    for field in [
        "comments_posted",
        "comments_accepted",
        "comments_resolved",
        "reviewer_overrides",
        "adopted_generated_tests",
    ] {
        assert!(
            missing_quality_fields.contains(field),
            "quality receipt should mark {field} unavailable in run-completion v1"
        );
    }
    let quality_trend: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/quality-trend.json"))?)?;
    assert_eq!(quality_trend["schema"], "ub-review.quality_trend.v1");
    assert_eq!(quality_trend["run_id"], quality["run_id"]);
    assert_eq!(quality_trend["window_scope"], "single_run_v1");
    assert_eq!(quality_trend["window_runs"], 1);
    assert_eq!(
        quality_trend["comments_prepared"],
        quality["comments_prepared"]
    );
    assert!(quality_trend["comments_posted"].is_null());
    assert!(quality_trend["comment_acceptance_rate"].is_null());
    assert!(quality_trend["comment_resolution_rate"].is_null());
    assert!(quality_trend["reviewer_override_rate"].is_null());
    assert!(quality_trend["adopted_generated_tests"].is_null());
    if selected_fill_count == 0 {
        assert!(quality_trend["fills_signal_rate"].is_null());
    } else {
        assert_eq!(
            quality_trend["fills_signal_rate"]
                .as_f64()
                .unwrap_or_default(),
            selected_signal_count as f64 / selected_fill_count as f64
        );
    }
    assert_eq!(
        quality_trend["llm_unavailable_rate"],
        if quality["llm_unavailable_events"]
            .as_u64()
            .unwrap_or_default()
            > 0
        {
            1.0
        } else {
            0.0
        }
    );
    assert!(quality_trend["trend"]["comment_acceptance_rate_delta"].is_null());
    assert!(quality_trend["trend"]["fills_signal_rate_delta"].is_null());
    assert!(quality_trend["trend"]["llm_unavailable_rate_delta"].is_null());
    assert!(quality_trend["trend"]["reviewer_override_rate_delta"].is_null());
    let missing_quality_trend_fields = quality_trend["missing"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("quality-trend missing[] absent"))?
        .iter()
        .filter_map(|entry| entry["field"].as_str())
        .collect::<std::collections::BTreeSet<_>>();
    for field in [
        "comments_posted",
        "comment_acceptance_rate",
        "comment_resolution_rate",
        "reviewer_override_rate",
        "adopted_generated_tests",
        "trend.comment_acceptance_rate_delta",
        "trend.fills_signal_rate_delta",
        "trend.llm_unavailable_rate_delta",
        "trend.reviewer_override_rate_delta",
    ] {
        assert!(
            missing_quality_trend_fields.contains(field),
            "quality trend should mark {field} unavailable in single_run_v1"
        );
    }
    let scheduler: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/scheduler.json"))?)?;
    assert_eq!(scheduler["schema"], "ub-review.scheduler.v1");
    assert_eq!(
        scheduler["scheduler_profile"],
        metrics["run"]["scheduler_profile"]
    );
    assert_eq!(
        scheduler["overlaps"]["investigation_proof_overlap_ms"],
        metrics["run"]["investigation_proof_overlap_ms"]
    );
    assert_eq!(
        scheduler["scheduler_roles"],
        metrics["run"]["scheduler_roles"]
    );
    assert!(
        scheduler["phases"]
            .as_array()
            .is_some_and(|phases| phases.iter().any(|phase| {
                phase["loop_id"] == "proof" && phase["stage"] == "initial-diff-broker"
            })),
        "scheduler artifact should include initial diff proof phase"
    );
    let diff_context: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("input/diff-context.json"))?)?;
    let plan_json: serde_json::Value = serde_json::from_slice(&fs::read(out.join("plan.json"))?)?;
    assert_eq!(metrics["schema_version"], 1);
    assert_eq!(metrics["shared_context_id"], review["shared_context_id"]);
    assert_eq!(metrics["terminal_state"], terminal_state["status"]);
    let final_orchestrator_plan: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/final_orchestrator_plan.json"))?)?;
    assert_eq!(
        metrics["final_follow_up_tasks"],
        serde_json::json!(
            final_orchestrator_plan["follow_up_tasks"]
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("final follow_up_tasks missing"))?
                .len()
        )
    );
    assert_eq!(
        terminal_state["final_follow_up_tasks"],
        metrics["final_follow_up_tasks"]
    );
    assert_eq!(
        metrics["run"]["concurrency_model"],
        "profiled-stream-scheduler-v0"
    );
    assert_eq!(
        metrics["run"]["scheduler_profile"],
        "default-three-stream-v0"
    );
    assert_eq!(metrics["run"]["local_proof_wall_excludes_model_wait"], true);
    for pointer in [
        "/final_follow_up_tasks",
        "/run/elapsed_wall_ms",
        "/run/coordination_wall_ms",
        "/run/investigation_wall_ms",
        "/run/proof_wall_ms",
        "/run/evidence_wall_ms",
        "/run/model_wall_ms",
        "/run/local_proof_wall_ms",
        "/run/compiler_wall_ms",
        "/run/model_call_duration_ms_sum",
        "/run/proof_command_duration_ms_sum",
        "/run/investigation_proof_overlap_ms",
        "/run/model_proof_overlap_ms",
        "/run/proof_overlap_ms",
        "/run/scheduler_roles/evidence/started_at_offset_ms",
        "/run/scheduler_roles/evidence/finished_at_offset_ms",
        "/run/scheduler_roles/evidence/wall_ms",
        "/run/scheduler_roles/model/started_at_offset_ms",
        "/run/scheduler_roles/model/finished_at_offset_ms",
        "/run/scheduler_roles/model/wall_ms",
        "/run/scheduler_roles/proof/started_at_offset_ms",
        "/run/scheduler_roles/proof/finished_at_offset_ms",
        "/run/scheduler_roles/proof/wall_ms",
        "/run/streams/coordination/started_at_offset_ms",
        "/run/streams/coordination/finished_at_offset_ms",
        "/run/streams/coordination/wall_ms",
        "/run/streams/investigation/started_at_offset_ms",
        "/run/streams/investigation/finished_at_offset_ms",
        "/run/streams/investigation/wall_ms",
        "/run/streams/proof/started_at_offset_ms",
        "/run/streams/proof/finished_at_offset_ms",
        "/run/streams/proof/wall_ms",
        "/run/loops/evidence/started_at_offset_ms",
        "/run/loops/evidence/finished_at_offset_ms",
        "/run/loops/evidence/wall_ms",
        "/run/loops/model/started_at_offset_ms",
        "/run/loops/model/finished_at_offset_ms",
        "/run/loops/model/wall_ms",
        "/run/loops/proof/started_at_offset_ms",
        "/run/loops/proof/finished_at_offset_ms",
        "/run/loops/proof/wall_ms",
        "/run/loops/compiler/started_at_offset_ms",
        "/run/loops/compiler/finished_at_offset_ms",
        "/run/loops/compiler/wall_ms",
        "/models/prompt_cache_creation_input_tokens",
        "/models/prompt_cache_read_input_tokens",
        "/models/prompt_cache_lane_hits",
        "/models/prompt_cache_lane_misses",
        "/models/prompt_cache_lane_unknown",
    ] {
        assert!(
            metrics
                .pointer(pointer)
                .and_then(serde_json::Value::as_u64)
                .is_some(),
            "missing non-negative metric {pointer}"
        );
    }
    assert_eq!(metrics["review_profile"], "bun-ub-v0");
    assert_eq!(metrics["profile_name"], "gh-runner");
    assert_eq!(metrics["runtime_profile"], "gh-runner");
    assert_eq!(metrics["run_pass"], review["run_pass"]);
    assert_eq!(metrics["depth"], "standard");
    assert_eq!(
        metrics["changed_files"],
        diff_context["changed_files"]
            .as_array()
            .map(std::vec::Vec::len)
            .unwrap_or_default()
    );
    assert_eq!(metrics["diff_flags"], diff_context["flags"]);
    assert_eq!(
        metrics["lane_packets"],
        resolved_plan["selectors"]["effective_model_lanes"]
            .as_array()
            .map(std::vec::Vec::len)
            .unwrap_or_default()
    );
    assert_eq!(
        metrics["sensors"]["total"],
        plan_json["sensors"]
            .as_array()
            .map(std::vec::Vec::len)
            .unwrap_or_default()
    );
    assert_eq!(
        metrics["sensors"]["planned"].as_u64().unwrap_or_default()
            + metrics["sensors"]["skipped_by_plan"]
                .as_u64()
                .unwrap_or_default(),
        metrics["sensors"]["total"].as_u64().unwrap_or_default()
    );
    assert_eq!(
        sum_json_object_values(&metrics["sensors"]["status_counts"]),
        metrics["sensors"]["total"].as_u64().unwrap_or_default()
    );
    assert_eq!(
        metrics["models"]["model_lanes"],
        review["model_lanes"]
            .as_array()
            .map(std::vec::Vec::len)
            .unwrap_or_default()
    );
    assert_eq!(metrics["models"]["model_lane_calls_attempted"], 0);
    assert_eq!(metrics["models"]["provider_preflight_calls_attempted"], 0);
    assert_eq!(metrics["models"]["model_fallbacks_used"], 0);
    assert_eq!(
        metrics["inline_comments"],
        review["inline_comments"]
            .as_array()
            .map(std::vec::Vec::len)
            .unwrap_or_default()
    );
    assert_eq!(
        metrics["summary_only_findings"],
        review["summary_only_findings"]
            .as_array()
            .map(std::vec::Vec::len)
            .unwrap_or_default()
    );
    assert_eq!(
        metrics["missing_or_failed_sensor_evidence"],
        review["missing_or_failed_sensor_evidence"]
            .as_array()
            .map(std::vec::Vec::len)
            .unwrap_or_default()
    );
    assert_eq!(
        metrics["missing_or_failed_model_evidence"],
        review["missing_or_failed_model_evidence"]
            .as_array()
            .map(std::vec::Vec::len)
            .unwrap_or_default()
    );
    assert_eq!(metrics["github_review_comments"], 0);
    let follow_up_results: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/follow_up_results.json"))?)?;
    assert_eq!(
        metrics["follow_up_results"]["total"]
            .as_u64()
            .unwrap_or_default(),
        follow_up_results
            .as_array()
            .map(std::vec::Vec::len)
            .unwrap_or_default() as u64
    );
    assert_eq!(
        sum_json_object_values(&metrics["follow_up_results"]["status_counts"]),
        metrics["follow_up_results"]["total"]
            .as_u64()
            .unwrap_or_default()
    );
    assert_eq!(metrics["follow_up_results"]["calls_attempted"], 0);
    // The fixture is a Cargo package with a `rab` integration-test target, so
    // the deterministic impact floor can now select one focused cargo test for
    // this Rust-only diff -- it selects none when `cargo metadata` is
    // unavailable for the fixture, which is recorded as an impact-plan
    // evidence gap. Either way `--dry-run` must never execute a proof: the
    // packet records the lease and receipt as skipped.
    let leased = metrics["resource_leases"].as_u64().unwrap_or_default();
    assert!(
        leased <= 1,
        "a dry run must not lease more than the focused floor, got {leased}"
    );
    let dry_run_receipts: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_receipts.json"))?)?;
    assert!(
        dry_run_receipts
            .iter()
            .all(|receipt| receipt["result"] == "skipped_profile"),
        "a dry run must not execute focused proofs: {dry_run_receipts:?}"
    );
    assert_eq!(
        metrics["review_body_bytes"],
        review["body"].as_str().map(str::len).unwrap_or_default()
    );
    assert_eq!(metrics["review_body_truncated"], false);
    assert!(
        review["missing_or_failed_sensor_evidence"]
            .as_array()
            .is_some_and(|issues| !issues.is_empty())
    );
    assert!(
        review["missing_or_failed_model_evidence"]
            .as_array()
            .is_some_and(|issues| {
                !issues.is_empty()
                    && issues
                        .iter()
                        .all(|issue| issue["provider"].as_str() == Some("minimax"))
            })
    );
    let review_body = fs::read_to_string(out.join("review/review.md"))?;
    assert!(review_body.contains("## Missing or failed evidence"));
    assert!(!has_standalone_approval_line(&review_body));

    let effective_lanes = resolved_plan["selectors"]["effective_model_lanes"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("effective_model_lanes missing"))?;
    for lane in effective_lanes.iter().filter_map(serde_json::Value::as_str) {
        let path = out.join("lanes").join(format!("{lane}.md"));
        assert!(path.exists(), "missing lane {lane}");
        let text = fs::read_to_string(path)?;
        assert!(!has_standalone_approval_line(&text));
        assert!(text.contains(&format!("[{lane}]")));
    }
    assert!(!out.join("lanes/ub.md").exists());

    let summary = fs::read_to_string(out.join("running-summary.md"))?;
    assert!(!has_standalone_approval_line(&summary));
    assert!(summary.contains("## Missing evidence"));
    assert!(summary.contains("## Provider preflights"));
    assert!(summary.contains("## Model lane status"));
    assert!(summary.contains("## Missing or failed model evidence"));
    assert!(summary.contains("## Review efficiency"));
    assert!(summary.contains("Run streams:"));
    assert!(summary.contains("Loop detail:"));
    assert!(summary.contains("Follow-up results:"));
    assert!(summary.contains("`ub-memory-lifetime`"));
    assert!(summary.contains("MiniMax-M3"));
    assert!(summary.contains("## Lane packets"));
    let event_kinds = event_kinds(&out.join("events.ndjson"))?;
    let events = event_records(&out.join("events.ndjson"))?;
    let run_started = events
        .iter()
        .find(|event| event["kind"] == "run_started")
        .ok_or_else(|| anyhow::anyhow!("missing run_started event"))?;
    assert_eq!(run_started["payload"]["run_pass"], "opened");
    for kind in [
        "run_started",
        "evidence_loop_started",
        "evidence_stream_started",
        "evidence_stream_completed",
        "coordination_stream_started",
        "coordination_stream_completed",
        "model_loop_started",
        "model_loop_finished",
        "model_stream_started",
        "model_stream_completed",
        "investigation_stream_started",
        "investigation_stream_completed",
        "proof_loop_started",
        "proof_loop_finished",
        "proof_stream_started",
        "proof_stream_completed",
        "compiler_loop_started",
        "compiler_loop_finished",
        "terminal_state",
        "run_finished",
    ] {
        assert!(
            event_kinds.iter().any(|event| event == kind),
            "missing event {kind}"
        );
    }
    Ok(())
}

#[test]
fn declared_pr_base_measures_only_stack_layer() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join("src"))?;
    fs::create_dir_all(repo.join("docs"))?;
    let manifest = r#"[package]
name = "stack-diff-mini"
version = "0.1.0"
edition = "2024"

[lib]
path = "src/lib.rs"
"#;
    write_file(&repo.join("Cargo.toml"), manifest)?;
    write_file(&repo.join("src/lib.rs"), "pub fn value() -> u32 { 1 }\n")?;

    run(&repo, "git", &["init"])?;
    let git_email = ["config", "user.email", "ub-review@example.invalid"];
    run(&repo, "git", &git_email)?;
    run(&repo, "git", &["config", "user.name", "UB Review Test"])?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "baseline"])?;
    run(&repo, "git", &["switch", "-c", "stack-base"])?;
    write_file(&repo.join("docs/ancestor.md"), "ancestor-only\n")?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "ancestor layer"])?;
    run(&repo, "git", &["switch", "-c", "stack-head"])?;
    write_file(&repo.join("src/lib.rs"), "pub fn value() -> u32 { 2 }\n")?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "head layer"])?;

    let out = temp.path().join("packet");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    run(
        temp.path(),
        bin,
        &[
            "run",
            "--dry-run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "stack-base",
            "--head",
            "stack-head",
            "--out",
            path_str(&out)?,
            "--run-pass",
            "opened",
            "--no-github-summary",
        ],
    )?;

    let diff_context: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("input/diff-context.json"))?)?;
    let changed_files = diff_context["changed_files"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("changed_files missing"))?;
    let changed_files: Vec<&str> = changed_files
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(
        changed_files.contains(&"src/lib.rs"),
        "head-layer source change missing: {changed_files:?}"
    );
    assert!(
        !changed_files.contains(&"docs/ancestor.md"),
        "declared PR base should exclude ancestor-only stack files: {changed_files:?}"
    );
    Ok(())
}

#[test]
fn cargo_allow_foreign_policy_ledger_skips_with_linked_artifact_reason() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join("src"))?;
    write_file(
        &repo.join("Cargo.toml"),
        r#"[package]
name = "foreign-policy-mini"
version = "0.1.0"
edition = "2024"

[lib]
path = "src/lib.rs"
"#,
    )?;
    write_file(&repo.join("src/lib.rs"), "pub fn value() -> u32 { 1 }\n")?;
    run(&repo, "git", &["init"])?;
    run(
        &repo,
        "git",
        &["config", "user.email", "ub-review@example.invalid"],
    )?;
    run(&repo, "git", &["config", "user.name", "UB Review Test"])?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "baseline"])?;

    fs::create_dir_all(repo.join("policy"))?;
    write_file(
        &repo.join("policy/allow.toml"),
        "schema_version = \"1\"\ntool = \"xtask-policy\"\n",
    )?;
    write_file(&repo.join("src/lib.rs"), "pub fn value() -> u32 { 2 }\n")?;
    run(&repo, "git", &["add", "."])?;
    run(
        &repo,
        "git",
        &["commit", "-m", "touch source with foreign policy ledger"],
    )?;

    let config = temp.path().join("ub-review.toml");
    write_file(
        &config,
        r#"review_profile = "bun-ub-v0"
profile = "gh-runner"

[repo]
kind = "rust"
ledger = ""
base = "HEAD~1"
head = "HEAD"

[tools.cargo-allow]
enabled = true
class = "static"
default = "source-exception-changed"
required = true
weight = 2
timeout_sec = 120
artifact_budget_mb = 64
requires_lease = false

[tools.cargo-allow.gate]
scope = "on-diff"
max_new_unsuppressed = 0
"#,
    )?;

    let out = temp.path().join("packet");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    run(
        temp.path(),
        bin,
        &[
            "run",
            "--dry-run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--run-pass",
            "opened",
            "--no-github-summary",
        ],
    )?;

    assert_cargo_allow_foreign_skip_artifacts(&out)
}

#[test]
fn dry_run_accepts_intelligent_ci_mode() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join("src"))?;
    write_file(
        &repo.join("Cargo.toml"),
        r#"[package]
name = "ub-review-mode-mini"
version = "0.1.0"
edition = "2024"

[lib]
path = "src/lib.rs"
"#,
    )?;
    write_file(&repo.join("src/lib.rs"), "pub fn value() -> u32 { 1 }\n")?;

    run(&repo, "git", &["init"])?;
    run(
        &repo,
        "git",
        &["config", "user.email", "ub-review@example.invalid"],
    )?;
    run(&repo, "git", &["config", "user.name", "UB Review Test"])?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "baseline"])?;

    write_file(&repo.join("src/lib.rs"), "pub fn value() -> u32 { 2 }\n")?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "change value"])?;

    let out = temp.path().join("packet");
    let config = temp.path().join("ub-review.toml");
    write_file(
        &config,
        r#"review_profile = "bun-ub-v0"
profile = "gh-runner"

[repo]
kind = "rust"
ledger = ""
base = "HEAD~1"
head = "HEAD"

[[proof.required]]
id = "cargo-check"
languages = ["rust"]
diff_classes = ["source-general"]
command = "cargo check --workspace --locked"
reason = "Required Rust workspace check for intelligent CI."
cost = "focused-build"
timeout_sec = 300
required = true
"#,
    )?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    run(
        temp.path(),
        bin,
        &[
            "run",
            "--dry-run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--mode",
            "intelligent-ci",
            "--model-mode",
            "off",
            "--run-pass",
            "ready_for_review",
            "--no-github-summary",
        ],
    )?;

    let review: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/review.json"))?)?;
    let metrics: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/metrics.json"))?)?;
    assert_eq!(review["mode"], "intelligent-ci");
    assert_eq!(metrics["mode"], "intelligent-ci");
    assert_eq!(review["run_pass"], "ready_for_review");
    assert_eq!(metrics["run_pass"], "ready_for_review");
    let proof_requests_json: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/proof_requests.json"))?)?;
    let proof_requests = proof_requests_json
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("proof_requests artifact is not an array"))?;
    assert_eq!(proof_requests.len(), 1);
    let request = &proof_requests[0];
    assert_eq!(request["lane"], "intelligent-ci-policy");
    assert_eq!(request["command"], "cargo check --workspace --locked");
    assert_eq!(request["status"], "deferred");
    assert_eq!(request["cost"], "focused-build");
    assert_eq!(request["required"], true);
    let requested_by = request["requested_by"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("request requested_by is not an array"))?;
    assert!(
        requested_by
            .iter()
            .any(|value| value.as_str() == Some("proof-policy:cargo-check")),
        "policy requester missing from proof request"
    );
    let request_id = request["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("request id missing"))?;

    let proof_receipts: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/proof_receipts.json"))?)?;
    let receipt = proof_receipts
        .as_array()
        .and_then(|receipts| {
            receipts.iter().find(|receipt| {
                receipt["request_ids"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(request_id)))
            })
        })
        .ok_or_else(|| anyhow::anyhow!("missing proof receipt for policy request"))?;
    assert_eq!(receipt["kind"], "focused-build");
    assert_eq!(receipt["result"], "skipped_profile");

    let resource_leases: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/resource_leases.json"))?)?;
    let lease = resource_leases
        .as_array()
        .and_then(|leases| {
            leases.iter().find(|lease| {
                lease["kind"] == "focused-build"
                    && lease["status"] == "skipped_profile"
                    && lease["command"]
                        .as_str()
                        .is_some_and(|command| command.contains("cargo check --workspace --locked"))
            })
        })
        .ok_or_else(|| anyhow::anyhow!("missing skipped focused-build lease"))?;
    assert!(
        lease["consumer"]
            .as_str()
            .is_some_and(|consumer| consumer.starts_with("proof-build-"))
    );

    let resolved_plan: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("resolved-plan.json"))?)?;
    assert_eq!(
        resolved_plan["proof_policy"]["matched_required"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(
        resolved_plan["proof_policy"]["matched_required"][0]["id"],
        "cargo-check"
    );
    Ok(())
}

#[test]
fn cache_warm_writes_base_and_rule_manifests() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    fs::create_dir_all(&repo)?;
    write_file(
        &repo.join("README.md"),
        "# cache warm fixture\n\nThis repo only needs a committed tree.\n",
    )?;
    run(&repo, "git", &["init"])?;
    run(
        &repo,
        "git",
        &["config", "user.email", "ub-review@example.invalid"],
    )?;
    run(&repo, "git", &["config", "user.name", "UB Review Test"])?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "baseline"])?;

    let cache = temp.path().join("cache");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    run(
        temp.path(),
        bin,
        &[
            "cache",
            "warm",
            "--config",
            path_str(&config)?,
            // Pin the profile: auto box detection resolves differently on
            // runners with the full sensor image installed (gh-runner-full),
            // and this test asserts the manifest profile value.
            "--profile",
            "gh-runner",
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD",
            "--out",
            path_str(&cache)?,
        ],
    )?;

    let manifest_path = cache.join("latest-manifest.json");
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(&manifest_path)?)?;
    let base_tree_sha = manifest["base_tree_sha"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("cache warm manifest missing base_tree_sha"))?;
    assert_eq!(base_tree_sha.len(), 40);
    assert!(base_tree_sha.chars().all(|ch| ch.is_ascii_hexdigit()));
    assert_eq!(manifest["profile"], "gh-runner");
    assert_eq!(manifest["base"], "HEAD");
    assert!(
        manifest["profile_hash"]
            .as_str()
            .is_some_and(|hash| hash.len() == 64)
    );
    assert_eq!(
        manifest["tools"]
            .as_array()
            .map(std::vec::Vec::len)
            .unwrap_or_default(),
        6
    );

    let base_dir = cache.join("bases").join(base_tree_sha);
    assert!(base_dir.join("manifest.json").exists());
    for tool in [
        "tokmd",
        "cargo-allow",
        "ripr",
        "unsafe-review",
        "ast-grep",
        "actionlint",
    ] {
        assert!(
            cache
                .join("rules")
                .join(tool)
                .join("manifest.json")
                .exists(),
            "missing rule cache manifest for {tool}"
        );
        assert!(
            base_dir.join(tool).join("manifest.json").exists(),
            "missing base cache manifest for {tool}"
        );
    }

    run(
        temp.path(),
        bin,
        &[
            "doctor",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD",
            "--cache-dir",
            path_str(&cache)?,
        ],
    )?;
    Ok(())
}

#[test]
fn doctor_require_core_tools_fails_missing_standard_image_tool() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let config = temp.path().join(".ub-review.toml");
    write_file(
        &config,
        r#"profile = "gh-runner"

[tools.tokmd]
id = "tokmd"
command = "ub-review-test-missing-tokmd"
"#,
    )?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    let output = run_expect_failure(
        temp.path(),
        bin,
        &[
            "doctor",
            "--config",
            path_str(&config)?,
            "--require-core-tools",
        ],
    )?;
    assert!(output.contains("required core review tools missing from standard image"));
    assert!(output.contains("tokmd"));
    assert!(output.contains("Fixes:"));
    assert!(
        output.contains("tokmd missing: cargo install tokmd --locked --version 1.15.0 --force")
    );
    assert!(output.contains("see Fixes above"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn doctor_rejects_failed_version_probe_even_when_it_prints_the_pin() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let config = temp.path().join(".ub-review.toml");
    let mut config_text = "profile = \"gh-runner\"\n".to_owned();
    for (tool, version) in [
        ("tokmd", "1.15.0"),
        ("cargo-allow", "0.1.8"),
        ("ripr", "0.10.0"),
        ("unsafe-review", "0.3.4"),
        ("ast-grep", "0.51.1"),
        ("actionlint", "1.7.12"),
    ] {
        let executable = temp.path().join(tool);
        write_executable_fixture(
            &executable,
            &format!("#!/bin/sh\nprintf '{tool} {version}\\n'\n"),
        )?;
        config_text.push_str(&format!(
            "\n[tools.{tool}]\ncommand = {:?}\n",
            path_str(&executable)?
        ));
    }
    write_file(&config, &config_text)?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    let args = [
        "doctor",
        "--config",
        path_str(&config)?,
        "--require-core-tools",
    ];
    run_capture_with_env(temp.path(), bin, &args, &[])?;

    for (label, redirect) in [("stdout", ""), ("stderr", " >&2")] {
        let executable = temp.path().join(format!("failed-probe-{label}"));
        write_executable_fixture(
            &executable,
            &format!("#!/bin/sh\nprintf 'tokmd 1.15.0\\n'{redirect}\nexit 2\n"),
        )?;
        let failed_config = temp.path().join(format!("failed-{label}.toml"));
        let failed_text = config_text.replace(
            &format!("command = {:?}", path_str(&temp.path().join("tokmd"))?),
            &format!("command = {:?}", path_str(&executable)?),
        );
        write_file(&failed_config, &failed_text)?;
        let output = run_expect_failure_with_env(
            temp.path(),
            bin,
            &[
                "doctor",
                "--config",
                path_str(&failed_config)?,
                "--require-core-tools",
            ],
            &[],
        )?;
        assert!(output.contains("tokmd expected 1.15.0, got no --version output"));
        assert!(output.contains("tokmd version unknown:"));
        let advisory = run_capture_with_env(
            temp.path(),
            bin,
            &["doctor", "--config", path_str(&failed_config)?],
            &[],
        )?;
        assert!(advisory.contains("tokmd version unknown:"));
    }
    Ok(())
}

#[test]
fn doctor_reports_provider_key_env_status_without_values() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let config = temp.path().join(".ub-review.toml");
    write_file(&config, r#"profile = "gh-runner""#)?;

    let bin = env!("CARGO_BIN_EXE_ub-review");
    let output = run_capture_with_env(
        temp.path(),
        bin,
        &["doctor", "--config", path_str(&config)?],
        &[
            ("UB_REVIEW_MINIMAX_API_KEY", "minimax-secret-value"),
            ("UB_REVIEW_OPENCODE_API_KEY", "   "),
        ],
    )?;

    assert!(output.contains("Providers:"));
    assert!(output.contains("Binary path:"));
    assert!(output.contains("Install status:"));
    assert!(output.contains("path="));
    assert!(output.contains("minimax"));
    assert!(output.contains("present"));
    assert!(output.contains("env=UB_REVIEW_MINIMAX_API_KEY"));
    assert!(output.contains("opencode-go"));
    assert!(output.contains("missing"));
    assert!(output.contains("env=UB_REVIEW_OPENCODE_API_KEY"));
    assert!(!output.contains("minimax-secret-value"));
    Ok(())
}

#[test]
fn doctor_reports_advisory_missing_tool_fix_without_requiring_core_tools() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let config = temp.path().join(".ub-review.toml");
    write_file(
        &config,
        r#"profile = "gh-runner"

[tools.tokmd]
id = "tokmd"
command = "ub-review-test-missing-tokmd"
"#,
    )?;

    let bin = env!("CARGO_BIN_EXE_ub-review");
    let output = run_capture_with_env(
        temp.path(),
        bin,
        &["doctor", "--config", path_str(&config)?],
        &[],
    )?;

    let tokmd_row = output
        .lines()
        .find(|line| line.trim_start().starts_with("tokmd "))
        .context("doctor output missing tokmd tool row")?;
    assert!(tokmd_row.contains("missing"), "{tokmd_row}");
    assert!(tokmd_row.contains("expected=1.15.0"), "{tokmd_row}");
    assert!(output.contains("Fixes:"), "{output}");
    assert!(
        output.contains("tokmd missing: cargo install tokmd --locked --version 1.15.0 --force"),
        "{output}"
    );
    assert!(!output.contains("required core review tools missing from standard image"));
    Ok(())
}

#[test]
fn doctor_reports_advisory_stale_tool_fix_without_requiring_core_tools() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let fake_bin = temp.path().join("fake-bin");
    write_fake_core_review_tools_with_versions(
        &fake_bin,
        &[
            ("tokmd", "1.15.0"),
            ("cargo-allow", "0.1.8"),
            ("ripr", "0.7.9"),
            ("unsafe-review", "0.3.4"),
            ("ast-grep", "0.0.0"),
            ("actionlint", "1.7.12"),
        ],
    )?;
    let path = prepend_to_path(&fake_bin)?;
    let config = temp.path().join(".ub-review.toml");
    write_file(&config, r#"profile = "gh-runner""#)?;

    let bin = env!("CARGO_BIN_EXE_ub-review");
    let output = run_capture_with_env(
        temp.path(),
        bin,
        &["doctor", "--config", path_str(&config)?],
        &[("PATH", path.as_str())],
    )?;

    let ripr_row = output
        .lines()
        .find(|line| line.trim_start().starts_with("ripr "))
        .context("doctor output missing ripr tool row")?;
    assert!(ripr_row.contains("version=ripr 0.7.9"), "{ripr_row}");
    assert!(ripr_row.contains("expected=0.10.0"), "{ripr_row}");
    assert!(output.contains("Fixes:"), "{output}");
    assert!(
        output.contains("ripr version drift: cargo install ripr --locked --version 0.10.0 --force"),
        "{output}"
    );
    assert!(!output.contains("required core review tool versions drifted"));
    Ok(())
}

#[test]
fn doctor_standard_image_env_requires_core_tools() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let config = temp.path().join(".ub-review.toml");
    write_file(
        &config,
        r#"profile = "gh-runner"

[tools.tokmd]
id = "tokmd"
command = "ub-review-test-missing-tokmd"
"#,
    )?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    let output = run_expect_failure_with_env(
        temp.path(),
        bin,
        &["doctor", "--config", path_str(&config)?],
        &[("UB_REVIEW_STANDARD_IMAGE", "true")],
    )?;
    assert!(output.contains("required core review tools missing from standard image"));
    assert!(output.contains("tokmd"));
    assert!(output.contains("Fixes:"));
    assert!(
        output.contains("tokmd missing: cargo install tokmd --locked --version 1.15.0 --force")
    );
    assert!(output.contains("see Fixes above"));
    Ok(())
}

#[test]
fn doctor_require_core_tools_fails_stale_tokmd_version() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let fake_bin = temp.path().join("fake-bin");
    write_fake_core_review_tools(&fake_bin, "1.10.0")?;
    let path = prepend_to_path(&fake_bin)?;
    let config = temp.path().join(".ub-review.toml");
    write_file(&config, r#"profile = "gh-runner""#)?;

    let bin = env!("CARGO_BIN_EXE_ub-review");
    let output = run_expect_failure_with_env(
        temp.path(),
        bin,
        &[
            "doctor",
            "--config",
            path_str(&config)?,
            "--require-core-tools",
        ],
        &[("PATH", path.as_str())],
    )?;
    assert!(output.contains("required core review tool versions drifted"));
    assert!(output.contains("tokmd expected 1.15.0"));
    assert!(output.contains("tokmd 1.10.0"));
    assert!(output.contains("Fixes:"));
    assert!(
        output
            .contains("tokmd version drift: cargo install tokmd --locked --version 1.15.0 --force")
    );
    assert!(output.contains("see Fixes above"));
    Ok(())
}

#[test]
fn doctor_require_core_tools_fails_stale_cargo_allow_version() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let fake_bin = temp.path().join("fake-bin");
    let fake_tools_written = write_fake_core_review_tools_with_versions(
        &fake_bin,
        &[
            ("tokmd", "1.15.0"),
            ("cargo-allow", "0.1.7"),
            ("ripr", "0.10.0"),
            ("unsafe-review", "0.3.4"),
            ("ast-grep", "0.0.0"),
            ("actionlint", "1.7.12"),
        ],
    );
    assert!(
        fake_tools_written.is_ok(),
        "write stale cargo-allow fake core review tools: {fake_tools_written:?}"
    );
    assert_fake_core_review_tool_version(&fake_bin, "cargo-allow", "0.1.7")?;
    let path = prepend_to_path(&fake_bin)?;
    let config = temp.path().join(".ub-review.toml");
    write_file(&config, r#"profile = "gh-runner""#)?;

    let bin = env!("CARGO_BIN_EXE_ub-review");
    let output = run_expect_failure_with_env(
        temp.path(),
        bin,
        &[
            "doctor",
            "--config",
            path_str(&config)?,
            "--require-core-tools",
        ],
        &[("PATH", path.as_str())],
    )?;
    assert!(output.contains("required core review tool versions drifted"));
    assert!(output.contains("cargo-allow expected 0.1.8"));
    assert!(output.contains("cargo-allow 0.1.7"));
    assert!(output.contains("Fixes:"));
    assert!(output.contains(
        "cargo-allow version drift: cargo install cargo-allow --locked --version 0.1.8 --force"
    ));
    assert!(output.contains("see Fixes above"));
    Ok(())
}

#[test]
fn doctor_require_core_tools_fails_stale_actionlint_version() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let fake_bin = temp.path().join("fake-bin");
    let fake_tools_written = write_fake_core_review_tools_with_versions(
        &fake_bin,
        &[
            ("tokmd", "1.15.0"),
            ("cargo-allow", "0.1.8"),
            ("ripr", "0.10.0"),
            ("unsafe-review", "0.3.4"),
            ("ast-grep", "0.0.0"),
            ("actionlint", "1.7.0"),
        ],
    );
    assert!(
        fake_tools_written.is_ok(),
        "write stale actionlint fake core review tools: {fake_tools_written:?}"
    );
    assert_fake_core_review_tool_version(&fake_bin, "actionlint", "1.7.0")?;
    let path = prepend_to_path(&fake_bin)?;
    let config = temp.path().join(".ub-review.toml");
    write_file(&config, r#"profile = "gh-runner""#)?;

    let bin = env!("CARGO_BIN_EXE_ub-review");
    let output = run_expect_failure_with_env(
        temp.path(),
        bin,
        &[
            "doctor",
            "--config",
            path_str(&config)?,
            "--require-core-tools",
        ],
        &[("PATH", path.as_str())],
    )?;
    assert!(output.contains("required core review tool versions drifted"));
    assert!(output.contains("actionlint expected 1.7.12"));
    assert!(output.contains("actionlint 1.7.0"));
    assert!(output.contains("Fixes:"));
    assert!(output.contains(
        "actionlint version drift: go install github.com/rhysd/actionlint/cmd/actionlint@v1.7.12; add $(go env GOPATH)/bin to PATH"
    ));
    assert!(output.contains("see Fixes above"));
    Ok(())
}

#[test]
fn fake_core_review_tools_with_versions_emit_requested_versions() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let fake_bin = temp.path().join("fake-bin");
    let fake_tools_written = write_fake_core_review_tools_with_versions(
        &fake_bin,
        &[
            ("tokmd", "9.9.1"),
            ("cargo-allow", "9.9.2"),
            ("ripr", "9.9.3"),
            ("unsafe-review", "9.9.4"),
            ("ast-grep", "9.9.5"),
            ("actionlint", "9.9.6"),
        ],
    );
    assert!(
        fake_tools_written.is_ok(),
        "write version-mapped fake core review tools: {fake_tools_written:?}"
    );

    assert_fake_core_review_tool_version(&fake_bin, "tokmd", "9.9.1")?;
    assert_fake_core_review_tool_version(&fake_bin, "actionlint", "9.9.6")?;
    Ok(())
}

#[test]
fn run_executes_focused_proof_and_writes_receipts() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    fs::create_dir_all(&repo)?;
    write_file(&repo.join("README.md"), "# focused proof fixture\n")?;

    run(&repo, "git", &["init"])?;
    run(
        &repo,
        "git",
        &["config", "user.email", "ub-review@example.invalid"],
    )?;
    run(&repo, "git", &["config", "user.name", "UB Review Test"])?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "baseline"])?;

    write_file(
        &repo.join("test/js/bun/ffi/ffi.test.js"),
        r#"import { expect, test } from "bun:test";

test("no-finalizer toBuffer keeps caller memory alive", () => {
  expect(true).toBe(true);
});
"#,
    )?;
    run(&repo, "git", &["add", "."])?;
    run(
        &repo,
        "git",
        &["commit", "-m", "add focused ffi regression"],
    )?;

    let fake_bin = temp.path().join("fake-bin");
    write_fake_bun(&fake_bin)?;
    let path = prepend_to_path(&fake_bin)?;
    // Resolve the packet from the launch directory, separate from --root.
    let out = temp.path().join("target/ub-review");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    run_with_env(
        temp.path(),
        bin,
        &[
            "run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            "target/ub-review",
            "--model-mode",
            "off",
            "--no-github-summary",
        ],
        &[("PATH", path.as_str())],
    )?;

    let planner_input: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/proof_planner_input.json"))?)?;
    assert_eq!(planner_input["schema"], "ub-review.proof_planner_input.v1");
    assert_eq!(planner_input["diff_class"], "tests-only");
    assert_eq!(planner_input["runtime_budget"]["max_focused_tests"], 1);
    let shared_context = fs::read_to_string(out.join("review/shared_context.md"))?;
    assert!(shared_context.contains("## Initial Work Queue"));
    assert!(shared_context.contains("### Pending Initial Packet Tasks"));
    assert!(shared_context.contains("`late-follow-up`, `trust-affecting`"));
    assert!(shared_context.contains("review/proof_receipts.json"));

    let planner_output: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/proof_planner_output.json"))?)?;
    assert_eq!(
        planner_output["schema"],
        "ub-review.proof_planner_output.v1"
    );
    assert_eq!(planner_output["lane"], "proof-planner");
    let proof_tasks = json_array_field(&planner_output, "proof_tasks")?;
    assert_eq!(proof_tasks.len(), 1);
    assert_eq!(proof_tasks[0]["schema"], "ub-review.proof_task.v1");
    assert_eq!(proof_tasks[0]["kind"], "focused-test");
    assert_eq!(proof_tasks[0]["status"], "planned");
    assert_eq!(proof_tasks[0]["mode"], "red-green");
    assert_eq!(proof_tasks[0]["lease"]["cpu"], 2);
    assert_eq!(proof_tasks[0]["lease"]["network"], false);
    assert!(
        proof_tasks[0]["purpose"]
            .as_str()
            .is_some_and(|purpose| { purpose.contains("fails on base+tests and passes on HEAD") })
    );
    let proof_tasks_ndjson = fs::read_to_string(out.join("proof_tasks.ndjson"))?;
    assert_eq!(
        proof_tasks_ndjson
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count(),
        1
    );

    let receipts: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_receipts.json"))?)?;
    assert_eq!(receipts.len(), 1);
    let receipt = &receipts[0];
    assert_eq!(receipt["schema"], "ub-review.proof_receipt.v1");
    assert_eq!(receipt["kind"], "focused-red-green");
    assert_eq!(receipt["test_patch_mode"], "base-plus-tests");
    assert_eq!(receipt["result"], "discriminating");
    assert_eq!(receipt["requested_by"], serde_json::json!(["proof-broker"]));
    assert_eq!(receipt["request_ids"], serde_json::json!([]));
    assert!(
        receipt["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("HEAD passed; base+tests failed"))
    );
    let commands = json_array_field(receipt, "commands")?;
    assert_eq!(commands.len(), 2);
    assert_eq!(commands[0]["side"], "head");
    assert_eq!(commands[0]["status"], "passed");
    assert_eq!(commands[1]["side"], "base-plus-tests");
    assert_eq!(commands[1]["status"], "failed");
    assert_eq!(commands[0]["env"], serde_json::json!({}));
    assert_eq!(
        commands[1]["env"],
        serde_json::json!({"USE_SYSTEM_BUN": "1"})
    );
    assert!(
        commands[0]["command"]
            .as_str()
            .is_some_and(|command| command.starts_with("bun bd test "))
    );
    assert!(
        commands[1]["command"]
            .as_str()
            .is_some_and(|command| command.starts_with("USE_SYSTEM_BUN=1 bun test "))
    );
    assert!(
        commands[0]["command"]
            .as_str()
            .is_some_and(|command| command.contains("test/js/bun/ffi/ffi.test.js"))
    );
    assert!(commands[0]["command"].as_str().is_some_and(|command| {
        command.contains("no-finalizer toBuffer keeps caller memory alive")
    }));
    assert!(
        commands[0]["command"]
            .as_str()
            .is_some_and(|command| command.contains(" -t "))
    );
    for command in commands {
        assert!(out.join(json_str_field(command, "stdout")?).exists());
        assert!(out.join(json_str_field(command, "stderr")?).exists());
    }
    let proof_command_duration_sum = commands
        .iter()
        .filter_map(|command| command["duration_ms"].as_u64())
        .sum::<u64>();

    let leases: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/resource_leases.json"))?)?;
    assert_eq!(leases.len(), 1);
    assert_eq!(leases[0]["schema"], "ub-review.resource_lease.v1");
    assert_eq!(leases[0]["kind"], "focused-test");
    assert_eq!(leases[0]["status"], "granted");
    assert_eq!(leases[0]["consumer"], receipt["id"]);
    assert_eq!(leases[0]["network"], false);

    let receipt_routes: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/receipt_routes.json"))?)?;
    assert_eq!(receipt_routes["schema"], "ub-review.receipt_routes.v1");
    let routes = json_array_field(&receipt_routes, "routes")?;
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0]["schema"], "ub-review.receipt_route.v1");
    assert_eq!(routes[0]["receipt_id"], receipt["id"]);
    assert_eq!(routes[0]["phase"], "initial-diff-receipt");
    assert_eq!(routes[0]["status"], "tool-confirmed");
    assert_eq!(
        routes[0]["consumers"],
        serde_json::json!(["tests-oracle", "opposition", "compiler"])
    );
    assert_eq!(routes[0]["lease_ids"], serde_json::json!([leases[0]["id"]]));
    let receipt_anchor = format!(
        "review/proof_receipts.json#{}",
        json_str_field(receipt, "id")?
    );
    let lease_anchor = format!(
        "review/resource_leases.json#{}",
        json_str_field(&leases[0], "id")?
    );
    assert_eq!(
        routes[0]["source_artifacts"],
        serde_json::json!([
            "review/proof_receipts.json",
            receipt_anchor,
            "review/resource_leases.json",
            lease_anchor
        ])
    );
    let route_ndjson = fs::read_to_string(out.join("receipt_routes.ndjson"))?;
    assert_eq!(
        route_ndjson
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count(),
        routes.len()
    );

    let review: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/review.json"))?)?;
    assert_eq!(review["proof_receipts"], serde_json::json!(receipts));
    assert_eq!(review["resource_leases"], serde_json::json!(leases));
    let metrics: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/metrics.json"))?)?;
    assert_eq!(metrics["proof_receipts"], 1);
    assert_eq!(metrics["resource_leases"], 1);
    assert_eq!(
        metrics["run"]["proof_command_duration_ms_sum"],
        proof_command_duration_sum
    );
    assert!(
        metrics["run"]["local_proof_wall_ms"]
            .as_u64()
            .is_some_and(|wall| wall >= proof_command_duration_sum)
    );
    assert_eq!(metrics["run"]["investigation_proof_overlap_ms"], 0);
    assert_eq!(metrics["run"]["model_proof_overlap_ms"], 0);
    assert_eq!(metrics["run"]["local_proof_wall_excludes_model_wait"], true);

    let proof_plan = fs::read_to_string(out.join("review/proof_plan.md"))?;
    assert!(proof_plan.contains("Proof broker v0 executed focused proof under the runtime budget"));
    assert!(proof_plan.contains("result=`discriminating`"));
    let resource_plan = fs::read_to_string(out.join("review/resource_plan.md"))?;
    assert!(resource_plan.contains("status=`granted`"));

    let proof_planner_output: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/proof_planner_output.json"))?)?;
    let proof_tasks = proof_planner_output["proof_tasks"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("proof_tasks missing"))?;
    assert_eq!(proof_tasks.len(), 1);
    let proof_task = &proof_tasks[0];
    assert_eq!(proof_task["schema"], "ub-review.proof_task.v1");
    assert_eq!(proof_task["kind"], "focused-test");
    assert_eq!(proof_task["source"], "proof-planner");
    assert_eq!(proof_task["priority"], "high");
    assert_eq!(proof_task["packet_policy"], "late-follow-up");
    assert_eq!(proof_task["gate_policy"], "trust-affecting");
    assert!(
        proof_task["deadline_sec"]
            .as_u64()
            .is_some_and(|deadline| deadline > 0)
    );
    assert_eq!(
        proof_task["lease"]["timeout_sec"],
        proof_task["deadline_sec"]
    );
    assert_eq!(proof_task["timeout_sec"], proof_task["deadline_sec"]);

    let work_queue: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("work_queue.json"))?)?;
    let tool_status: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("tool-status.json"))?)?;
    let tool_status_tools = tool_status["tools"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("tool status tools missing"))?;
    assert_eq!(work_queue["schema"], "ub-review.work_queue.v1");
    assert_eq!(work_queue["initial_packet_deadline_sec"], 60);
    assert_eq!(work_queue["follow_up_deadline_sec"], 300);
    let queue_tasks = work_queue["tasks"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("work queue tasks missing"))?;
    assert_eq!(
        queue_tasks.len(),
        tool_status_tools.len() + proof_tasks.len()
    );
    let sensor_task = queue_tasks
        .iter()
        .find(|task| task["id"] == "sensor-ripr")
        .ok_or_else(|| anyhow::anyhow!("ripr sensor queue task missing"))?;
    let ripr_tool = tool_status_tools
        .iter()
        .find(|tool| tool["id"] == "ripr")
        .ok_or_else(|| anyhow::anyhow!("ripr tool status missing"))?;
    assert_eq!(sensor_task["schema"], "ub-review.work_queue_task.v1");
    assert_eq!(sensor_task["kind"], "sensor");
    assert_eq!(sensor_task["source"], "tool-registry");
    let expected_packet_policy = if ripr_tool["required"].as_bool() == Some(true) {
        "must-run"
    } else if ripr_tool["planned_run"].as_bool() == Some(true) {
        "include-if-ready"
    } else {
        "artifact-only"
    };
    assert_eq!(sensor_task["packet_policy"], expected_packet_policy);
    let expected_gate_policy = if ripr_tool["required"].as_bool() == Some(true) {
        "gate-required"
    } else if ripr_tool["gate"].is_object() {
        "trust-affecting"
    } else if ripr_tool["planned_run"].as_bool() == Some(true) {
        "review-context"
    } else {
        "artifact-only"
    };
    assert_eq!(sensor_task["gate_policy"], expected_gate_policy);
    assert_eq!(
        sensor_task["status"],
        if ripr_tool["planned_run"].as_bool() == Some(true) {
            "planned"
        } else {
            "skipped"
        }
    );
    assert_eq!(
        sensor_task["receipt_path"],
        "sensors/ripr/ub-review-sensor-status.json"
    );
    let sensor_receipt_ready = out
        .join(json_str_field(sensor_task, "receipt_path")?)
        .is_file();
    let expected_initial_packet_status = if sensor_task["status"] == "planned"
        && sensor_receipt_ready
        && matches!(
            sensor_task["packet_policy"].as_str(),
            Some("must-run" | "include-if-ready")
        ) {
        "ready_for_initial_packet"
    } else if sensor_task["status"] == "planned"
        && matches!(
            sensor_task["packet_policy"].as_str(),
            Some("must-run" | "include-if-ready" | "late-follow-up" | "adaptive")
        )
    {
        "pending_initial_packet"
    } else {
        "not_initial_packet"
    };
    assert_eq!(
        sensor_task["initial_packet_status"],
        expected_initial_packet_status
    );
    assert_eq!(sensor_task["task_path"], "resolved-tools.json");
    assert_eq!(
        sensor_task["consumers"],
        serde_json::json!(["tests-oracle", "proof-planner", "compiler"])
    );
    assert_eq!(
        sensor_task["lease"]["timeout_sec"],
        sensor_task["deadline_sec"]
    );
    let queue_task = queue_tasks
        .iter()
        .find(|task| task["kind"] == proof_task["kind"] && task["id"] == proof_task["id"])
        .ok_or_else(|| anyhow::anyhow!("proof queue task missing"))?;
    assert_eq!(queue_task["schema"], "ub-review.work_queue_task.v1");
    for field in [
        "id",
        "kind",
        "source",
        "priority",
        "packet_policy",
        "deadline_sec",
        "consumers",
        "gate_policy",
        "lease",
        "status",
    ] {
        assert_eq!(
            queue_task[field], proof_task[field],
            "queue field {field} should mirror proof task"
        );
    }
    assert_eq!(queue_task["receipt_path"], "review/proof_receipts.json");
    assert_eq!(queue_task["task_path"], "proof_tasks.ndjson");
    assert_eq!(
        queue_task["initial_packet_status"],
        "pending_initial_packet"
    );
    assert!(
        queue_task["dedupe_key"]
            .as_str()
            .is_some_and(|key| key.starts_with("proof-planner:focused-test:"))
    );
    let work_events = fs::read_to_string(out.join("work_events.ndjson"))?;
    let work_event_lines = work_events
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>();
    assert_eq!(work_event_lines.len(), queue_tasks.len());
    let work_events = work_event_lines
        .iter()
        .map(|line| serde_json::from_str::<serde_json::Value>(line))
        .collect::<Result<Vec<_>, _>>()?;
    let work_event = work_events
        .iter()
        .find(|event| event["task_id"] == queue_task["id"])
        .ok_or_else(|| anyhow::anyhow!("proof work event missing"))?;
    assert_eq!(work_event["schema"], "ub-review.work_event.v1");
    assert_eq!(work_event["kind"], "task_planned");
    assert_eq!(work_event["task_id"], queue_task["id"]);
    assert_eq!(work_event["task_kind"], queue_task["kind"]);
    assert_eq!(work_event["source"], queue_task["source"]);
    assert_eq!(work_event["packet_policy"], queue_task["packet_policy"]);
    assert_eq!(work_event["deadline_sec"], queue_task["deadline_sec"]);
    assert_eq!(work_event["consumers"], queue_task["consumers"]);
    assert_eq!(work_event["gate_policy"], queue_task["gate_policy"]);
    assert_eq!(work_event["status"], queue_task["status"]);
    assert_eq!(work_event["receipt_path"], queue_task["receipt_path"]);
    assert_eq!(
        work_event["initial_packet_status"],
        queue_task["initial_packet_status"]
    );

    let receipt_ndjson = fs::read_to_string(out.join("proof_receipts.ndjson"))?;
    assert_eq!(
        receipt_ndjson
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count(),
        1
    );
    let lease_ndjson = fs::read_to_string(out.join("resource_leases.ndjson"))?;
    assert_eq!(
        lease_ndjson
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count(),
        1
    );
    let head_stdout = fs::read_to_string(out.join(json_str_field(&commands[0], "stdout")?))?;
    assert!(head_stdout.contains("fake bun"));
    let base_stderr = fs::read_to_string(out.join(json_str_field(&commands[1], "stderr")?))?;
    assert!(base_stderr.contains("base failure"));
    let patch = fs::read_to_string(out.join("proof/base-plus-tests.patch"))?;
    assert!(patch.contains("no-finalizer toBuffer keeps caller memory alive"));
    assert!(!repo.join("target/ub-review/proof-worktrees").exists());
    assert!(!out.join("proof-worktrees/base-plus-tests").exists());
    let event_kinds = event_kinds(&out.join("events.ndjson"))?;
    assert!(event_kinds.iter().any(|kind| kind == "proof_loop_started"));
    assert!(event_kinds.iter().any(|kind| kind == "proof_loop_finished"));
    Ok(())
}

#[test]
fn model_provider_fixture_ignores_ambient_event_body() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let event = temp.path().join("ambient-event.json");
    fs::write(
        &event,
        serde_json::to_vec(&serde_json::json!({
            "pull_request": {
                "number": 1376,
                "title": "unrelated hosted PR",
                "body": (["unrelated-event-canary", "Bearer"].join(" "))
            }
        }))?,
    )?;
    // Reuse the actual provider fixture and all its auth-confidentiality
    // assertions under a polluted parent environment, without changing process
    // globals or recursively invoking this wrapper.
    let output = Command::new(std::env::current_exe()?)
        .args([
            "model_auto_run_hits_fake_minimax_provider_and_writes_artifacts",
            "--exact",
            "--nocapture",
        ])
        .env("GITHUB_EVENT_PATH", &event)
        .fixture_output()?;
    assert!(
        output.status.success(),
        "ambient-event provider fixture failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
fn model_auto_run_hits_fake_minimax_provider_and_writes_artifacts() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join("src"))?;
    write_file(
        &repo.join("Cargo.toml"),
        r#"[package]
name = "bun-rab-mini"
version = "0.1.0"
edition = "2024"

[lib]
path = "src/lib.rs"
"#,
    )?;
    write_file(
        &repo.join("src/lib.rs"),
        r#"pub fn active_len(len: usize) -> usize {
    len
}
"#,
    )?;

    run(&repo, "git", &["init"])?;
    run(
        &repo,
        "git",
        &["config", "user.email", "ub-review@example.invalid"],
    )?;
    run(&repo, "git", &["config", "user.name", "UB Review Test"])?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "baseline"])?;

    write_file(
        &repo.join("src/lib.rs"),
        r#"pub fn active_len(len: usize) -> usize {
    let ptr = &len as *const usize;
    unsafe { *ptr }
}
"#,
    )?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "touch rust behavior"])?;

    let dummy_key = "dummy-minimax-key-for-local-test";
    let audit_content = serde_json::json!({
        "summary": "fake provider ok",
        "inline_comments": [],
        "summary_only_findings": [],
        "internal_audit": {
            "surfaces_checked": ["src/lib.rs:active_len"],
            "strongest_rejected_hypothesis": "the changed pointer route bypasses validation",
            "remaining_local_uncertainty": null
        }
    })
    .to_string();
    let (provider_url, provider) =
        spawn_fake_openai_provider_with_contents(vec![fake_openai_lane_content(), audit_content])?;
    let out = temp.path().join("packet");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    run_with_env(
        temp.path(),
        bin,
        &[
            "run",
            "--dry-run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--no-github-summary",
            "--model-mode",
            "auto",
            "--provider-policy",
            "minimax-only",
            "--minimax-provider-kind",
            "openai",
            "--lane-width",
            "6",
            "--model-concurrency",
            "1",
            "--max-model-calls",
            "1",
            "--max-inline-comments",
            "1",
            "--model-timeout-sec",
            "10",
        ],
        &[
            ("UB_REVIEW_MINIMAX_API_KEY", dummy_key),
            ("UB_REVIEW_MINIMAX_API_URL", provider_url.as_str()),
        ],
    )?;
    let provider_requests = join_fake_provider(provider)?;
    assert_eq!(provider_requests.len(), 2);
    assert!(
        provider_requests
            .iter()
            .all(|request| request
                .contains("Authorization: Bearer dummy-minimax-key-for-local-test"))
    );

    let preflight_artifact_dir = out
        .join("review/provider-preflight")
        .join("minimax-MiniMax-M3-openai-chat");
    let lane_artifact_dir = out.join("review/model/ub");
    for path in [
        preflight_artifact_dir.join("request.json"),
        preflight_artifact_dir.join("response.json"),
        preflight_artifact_dir.join("content.json"),
        preflight_artifact_dir.join("stderr.txt"),
        lane_artifact_dir.join("request.json"),
        lane_artifact_dir.join("response.json"),
        lane_artifact_dir.join("content.json"),
        lane_artifact_dir.join("internal_audit.json"),
        lane_artifact_dir.join("stderr.txt"),
    ] {
        assert!(path.exists(), "missing {}", path.display());
        let text = fs::read_to_string(&path)?;
        assert!(
            !text.contains(dummy_key),
            "secret leaked to {}",
            path.display()
        );
        assert!(
            !text.contains("Authorization"),
            "auth header leaked to {}",
            path.display()
        );
        assert!(
            !text.contains("Bearer"),
            "bearer header leaked to {}",
            path.display()
        );
    }

    let preflights: serde_json::Value = serde_json::from_slice(&fs::read(
        out.join("review/provider-preflight-status.json"),
    )?)?;
    let preflight = preflights
        .as_array()
        .and_then(|receipts| receipts.first())
        .ok_or_else(|| anyhow::anyhow!("missing preflight receipt"))?;
    assert_eq!(preflight["provider"], "minimax");
    assert_eq!(preflight["model"], "MiniMax-M3");
    assert_eq!(preflight["endpoint_kind"], "openai-chat");
    assert_eq!(preflight["status"], "ok");
    assert_eq!(preflight["http_status"], 200);
    assert_eq!(preflight["response_shape"], "openai");

    let review: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/review.json"))?)?;
    let model_lanes = review["model_lanes"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("model_lanes missing"))?;
    let ub_lane = model_lanes
        .iter()
        .find(|lane| lane["lane"].as_str() == Some("ub"))
        .ok_or_else(|| anyhow::anyhow!("ub model lane missing"))?;
    assert_eq!(ub_lane["provider"], "minimax");
    assert_eq!(ub_lane["model"], "MiniMax-M3");
    assert_eq!(ub_lane["endpoint_kind"], "openai-chat");
    assert_eq!(ub_lane["status"], "ok");
    assert_eq!(ub_lane["http_status"], 200);
    assert_eq!(ub_lane["response_shape"], "openai");
    let internal_audit: serde_json::Value =
        serde_json::from_slice(&fs::read(lane_artifact_dir.join("internal_audit.json"))?)?;
    assert_eq!(internal_audit["schema"], "ub-review.internal_audit.v1");
    assert_eq!(internal_audit["lane"], "ub");
    assert_eq!(
        internal_audit["surfaces_checked"][0],
        "src/lib.rs:active_len"
    );
    let review_body = fs::read_to_string(out.join("review/review.md"))?;
    assert!(!review_body.contains("changed pointer route bypasses validation"));
    assert!(
        review["summary_only_findings"]
            .as_array()
            .is_some_and(|findings| findings.iter().any(|finding| {
                finding["lane"].as_str() == Some("ub")
                    && finding["evidence"].as_str() == Some("lane model summary")
            }))
    );
    let candidates: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/candidates.json"))?)?;
    let candidates = candidates
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("candidates missing"))?;
    let candidate = candidates
        .iter()
        .find(|candidate| candidate["lane"].as_str() == Some("ub"))
        .ok_or_else(|| anyhow::anyhow!("ub candidate missing"))?;
    assert_eq!(candidate["schema"], "ub-review.candidate.v1");
    assert_eq!(candidate["source"], "summary-only-finding");
    assert_eq!(candidate["status"], "summary-only");
    assert_eq!(candidate["disposition"], "summary-only");
    assert_eq!(candidate["claim"], "fake provider ok");
    assert_eq!(candidate["evidence"], "lane model summary");
    let candidate_file: serde_json::Value = serde_json::from_slice(&fs::read(
        out.join("candidates")
            .join(format!("{}.json", json_str_field(candidate, "id")?)),
    )?)?;
    assert_eq!(candidate_file, *candidate);
    let candidates_ndjson = fs::read_to_string(out.join("candidates.ndjson"))?;
    assert_eq!(
        candidates_ndjson
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count(),
        candidates.len()
    );

    let metrics: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/metrics.json"))?)?;
    assert_eq!(metrics["models"]["provider_preflight_calls_attempted"], 1);
    assert_eq!(metrics["models"]["model_lane_calls_attempted"], 1);
    assert_eq!(
        metrics["models"]["provider_preflight_status_counts"]["ok"],
        1
    );
    assert_eq!(metrics["models"]["model_lane_status_counts"]["ok"], 1);
    let preflight_duration = preflight["duration_ms"].as_u64().unwrap_or_default();
    let lane_duration = ub_lane["duration_ms"].as_u64().unwrap_or_default();
    assert!(
        metrics["run"]["model_call_duration_ms_sum"]
            .as_u64()
            .is_some_and(|duration| duration >= preflight_duration + lane_duration)
    );
    assert!(
        metrics["run"]["model_wall_ms"]
            .as_u64()
            .is_some_and(|duration| duration > 0)
    );
    let event_kinds = event_kinds(&out.join("events.ndjson"))?;
    assert!(
        event_kinds
            .iter()
            .any(|kind| kind == "coordination_stream_started")
    );
    assert!(
        event_kinds
            .iter()
            .any(|kind| kind == "evidence_stream_started")
    );
    assert!(
        event_kinds
            .iter()
            .any(|kind| kind == "investigation_stream_started")
    );
    assert!(
        event_kinds
            .iter()
            .any(|kind| kind == "model_stream_started")
    );
    assert!(
        event_kinds
            .iter()
            .any(|kind| kind == "investigation_stream_completed")
    );
    assert!(
        event_kinds
            .iter()
            .any(|kind| kind == "model_stream_completed")
    );
    assert!(event_kinds.iter().any(|kind| kind == "model_loop_started"));
    assert!(event_kinds.iter().any(|kind| kind == "model_loop_finished"));

    let summary = fs::read_to_string(out.join("running-summary.md"))?;
    assert!(summary.contains(
        "| `minimax` | `MiniMax-M3` | `openai-chat` | `ok` | `200` | `openai` | completed |"
    ));
    assert!(summary.contains("| `ub` | `minimax` | `MiniMax-M3` | `openai-chat` | `ok` |"));
    assert!(!summary.contains(dummy_key));
    Ok(())
}

#[test]
fn model_auto_run_retries_transient_primary_failure_on_provider_fallback() -> Result<()> {
    model_auto_run_provider_session_headers("openai-chat", 1)
}

#[test]
fn model_auto_run_anthropic_fallback_sends_provider_session_headers() -> Result<()> {
    model_auto_run_provider_session_headers("anthropic-messages", 1)
}

#[test]
fn model_auto_run_reused_output_gets_fresh_provider_sessions() -> Result<()> {
    model_auto_run_provider_session_headers("openai-chat", 2)
}

fn model_auto_run_provider_session_headers(endpoint_kind: &str, invocations: usize) -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    fs::create_dir_all(&repo)?;
    init_minimal_repo(&repo)?;

    let primary_key = "dummy-primary-key-for-fallback-test";
    let fallback_key = "dummy-fallback-key-for-fallback-test";
    let (primary_url, primary_provider) =
        spawn_fake_openai_provider_with_statuses(vec![503; invocations])?;
    let (fallback_url, fallback_provider) = spawn_fake_openai_provider(2 * invocations)?;
    let out = temp.path().join("packet");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    for _ in 0..invocations {
        run_with_env(
            temp.path(),
            bin,
            &[
                "run",
                "--dry-run",
                "--config",
                path_str(&config)?,
                "--root",
                path_str(&repo)?,
                "--base",
                "HEAD~1",
                "--head",
                "HEAD",
                "--out",
                path_str(&out)?,
                "--no-github-summary",
                "--model-mode",
                "auto",
                "--provider-policy",
                "primary-with-fallback",
                "--minimax-provider-kind",
                "openai",
                "--opencode-endpoint-kind",
                endpoint_kind,
                "--lanes",
                "correctness",
                "--model-concurrency",
                "1",
                "--max-model-calls",
                "1",
                "--model-timeout-sec",
                "10",
            ],
            &[
                ("UB_REVIEW_MINIMAX_API_KEY", primary_key),
                ("UB_REVIEW_MINIMAX_API_URL", primary_url.as_str()),
                ("UB_REVIEW_OPENCODE_API_KEY", fallback_key),
                ("UB_REVIEW_OPENCODE_API_URL", fallback_url.as_str()),
            ],
        )?;
    }
    let primary_requests = join_fake_provider(primary_provider)?;
    let fallback_requests = join_fake_provider(fallback_provider)?;
    assert_eq!(primary_requests.len(), invocations);
    assert_eq!(fallback_requests.len(), 2 * invocations);
    let header = |request: &str, name: &str| {
        request
            .split("\r\n\r\n")
            .next()
            .unwrap_or_default()
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name)
                    .then(|| value.trim().to_owned())
            })
    };
    assert_eq!(header(&primary_requests[0], "x-opencode-session"), None);
    let mut sessions = Vec::new();
    for request in &fallback_requests {
        let session = header(request, "x-opencode-session")
            .ok_or_else(|| anyhow::anyhow!("OpenCode preflight/lane missing session header"))?;
        assert_eq!(session.len(), 64);
        assert!(session.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(
            header(request, "user-agent"),
            Some(format!("ub-review/{}", env!("CARGO_PKG_VERSION")))
        );
        assert_eq!(
            header(request, "accept").as_deref(),
            Some("application/json")
        );
        assert_eq!(
            header(request, "content-type").as_deref(),
            Some("application/json")
        );
        assert_eq!(
            header(request, "authorization"),
            Some(format!("Bearer {fallback_key}"))
        );
        sessions.push(session);
    }
    assert_ne!(
        sessions[0], sessions[1],
        "preflight and lane are distinct conversations"
    );
    assert_eq!(
        sessions
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        2 * invocations,
        "new processes reusing the same output must start fresh sessions"
    );

    let preflights: serde_json::Value = serde_json::from_slice(&fs::read(
        out.join("review/provider-preflight-status.json"),
    )?)?;
    let primary_preflight = preflights
        .as_array()
        .and_then(|receipts| {
            receipts
                .iter()
                .find(|receipt| receipt["provider"] == "minimax")
        })
        .ok_or_else(|| anyhow::anyhow!("primary preflight receipt missing"))?;
    assert_eq!(primary_preflight["status"], "failed");
    assert_eq!(primary_preflight["http_status"], 503);
    let fallback_preflight = preflights
        .as_array()
        .and_then(|receipts| {
            receipts
                .iter()
                .find(|receipt| receipt["provider"] == "opencode-go")
        })
        .ok_or_else(|| anyhow::anyhow!("fallback preflight receipt missing"))?;
    assert_eq!(fallback_preflight["status"], "ok");

    let review: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/review.json"))?)?;
    let correctness_lane = review["model_lanes"]
        .as_array()
        .and_then(|lanes| lanes.iter().find(|lane| lane["lane"] == "correctness"))
        .ok_or_else(|| anyhow::anyhow!("correctness model lane missing"))?;
    assert_eq!(correctness_lane["status"], "ok");
    assert_eq!(correctness_lane["provider"], "opencode-go");
    assert_eq!(
        correctness_lane["fallback_from"],
        "minimax:MiniMax-M3:openai-chat"
    );
    assert_eq!(correctness_lane["http_status"], 200);

    let metrics: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/metrics.json"))?)?;
    assert_eq!(metrics["models"]["model_fallbacks_used"], 1);
    for relative in collect_relative_file_paths(&out)? {
        if let Ok(text) = fs::read_to_string(out.join(&relative)) {
            assert!(
                !text.contains(primary_key),
                "primary secret leaked in {relative}"
            );
            assert!(
                !text.contains(fallback_key),
                "fallback secret leaked in {relative}"
            );
        }
    }
    Ok(())
}

#[test]
fn model_retry_starvation_retains_attempt_reporting() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let case = model_attempt_reporting_case(
        vec![200, 429],
        vec![200],
        "1",
        "correctness",
        "primary-with-fallback",
    )?;
    assert_eq!(case["primary_requests"], 2);
    assert_eq!(case["fallback_requests"], 1);
    assert_eq!(case["metrics"]["models"]["model_lane_calls_attempted"], 1);
    let lane = &case["review"]["model_lanes"][0];
    assert_eq!(lane["lane"], "correctness");
    assert_eq!(lane["status"], "skipped");
    assert_eq!(lane["http_status"], 429);
    assert_eq!(lane["attempt_count"], 1);
    let reason = lane["reason"].as_str().context("lane reason")?;
    assert!(
        reason.contains("budget reached before fallback retry"),
        "{reason}"
    );
    assert!(reason.contains("primary rate_limited"), "{reason}");
    assert!(!reason.contains("before lane execution"), "{reason}");
    assert_eq!(
        case["review"]["missing_or_failed_model_evidence"][0]["reason"],
        reason
    );
    assert_eq!(case["gate"]["model_coverage"]["lanes_usable"], 0);
    assert_eq!(case["gate"]["model_coverage"]["budget_exhausted_lanes"], 1);
    assert_eq!(case["gate"]["analysis_result"], "not_proven");
    assert_eq!(case["gate"]["gate_result"], "not_proven");
    Ok(())
}

#[test]
fn model_partial_retry_starvation_counts_both_attempted_lanes() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let case = model_attempt_reporting_case(
        vec![200, 200, 429],
        vec![200],
        "2",
        "correctness,architecture",
        "primary-with-fallback",
    )?;
    assert_eq!(case["primary_requests"], 3);
    assert_eq!(case["fallback_requests"], 1);
    assert_eq!(case["metrics"]["models"]["model_lane_calls_attempted"], 2);
    let lanes = case["review"]["model_lanes"]
        .as_array()
        .context("lane receipts")?;
    let first = lanes
        .iter()
        .find(|lane| lane["lane"] == "correctness")
        .context("correctness receipt")?;
    let second = lanes
        .iter()
        .find(|lane| lane["lane"] == "architecture")
        .context("architecture receipt")?;
    assert_eq!(first["status"], "ok");
    assert_eq!(first["attempt_count"], 1);
    assert_eq!(second["status"], "skipped");
    assert_eq!(second["http_status"], 429);
    assert_eq!(second["attempt_count"], 1);
    let reason = second["reason"].as_str().context("starved reason")?;
    assert!(
        reason.contains("budget reached before fallback retry"),
        "{reason}"
    );
    assert!(reason.contains("primary rate_limited"), "{reason}");
    assert!(!reason.contains("before lane execution"), "{reason}");
    assert_eq!(case["gate"]["model_coverage"]["lanes_usable"], 1);
    assert_eq!(case["gate"]["model_coverage"]["budget_exhausted_lanes"], 1);
    assert_ne!(case["gate"]["analysis_result"], "clean");
    Ok(())
}

#[test]
fn model_attempt_reporting_controls() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    for (
        name,
        primary,
        fallback,
        budget,
        policy,
        expected_status,
        expected_requests,
        expected_attempted,
        expected_calls,
    ) in [
        (
            "healthy",
            vec![200, 200],
            vec![200],
            "1",
            "primary-with-fallback",
            "ok",
            (2, 1),
            1,
            1,
        ),
        (
            "never attempted",
            vec![200],
            vec![200],
            "0",
            "primary-with-fallback",
            "skipped",
            (1, 1),
            0,
            0,
        ),
        (
            "no fallback",
            vec![200, 429],
            vec![],
            "1",
            "minimax-only",
            "rate_limited",
            (2, 0),
            1,
            1,
        ),
        (
            "fallback succeeds",
            vec![200, 429],
            vec![200, 200],
            "2",
            "primary-with-fallback",
            "ok",
            (2, 2),
            1,
            2,
        ),
        (
            "fallback fails",
            vec![200, 429],
            vec![200, 503],
            "2",
            "primary-with-fallback",
            "failed",
            (2, 2),
            1,
            2,
        ),
    ] {
        let case = model_attempt_reporting_case(primary, fallback, budget, "correctness", policy)?;
        assert_eq!(case["primary_requests"], expected_requests.0, "{name}");
        assert_eq!(case["fallback_requests"], expected_requests.1, "{name}");
        assert_eq!(
            case["metrics"]["models"]["model_lane_calls_attempted"], expected_attempted,
            "{name}"
        );
        let lane = &case["review"]["model_lanes"][0];
        assert_eq!(lane["status"], expected_status, "{name}");
        assert_eq!(lane["attempt_count"], expected_calls, "{name}");
        let refuter = case["review"]["model_lanes"]
            .as_array()
            .context("model lanes")?
            .iter()
            .find(|lane| lane["lane"] == "refuter")
            .context("refuter")?;
        assert_eq!(refuter["attempt_count"], 0, "{name}");
        if name == "never attempted" {
            assert_eq!(
                lane["reason"],
                "model call budget reached before lane execution"
            );
            assert!(lane["http_status"].is_null());
        }
        if name.starts_with("fallback ") {
            assert_eq!(
                lane["fallback_from"], "minimax:MiniMax-M3:openai-chat",
                "{name}"
            );
        }
        assert_eq!(case["gate"]["conclusion"], "pass", "{name}");
        assert_eq!(case["gate"]["analysis_result"], "not_proven", "{name}");
        assert_eq!(case["gate"]["gate_result"], "not_proven", "{name}");
    }
    Ok(())
}

fn model_attempt_reporting_case(
    primary_statuses: Vec<u16>,
    fallback_statuses: Vec<u16>,
    budget: &str,
    lanes: &str,
    policy: &str,
) -> Result<serde_json::Value> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_minimal_repo(&repo)?;
    let content = serde_json::json!({
        "summary": "", "inline_comments": [], "summary_only_findings": [],
        "internal_audit": {"surfaces_checked": ["src/lib.rs:answer"]}
    })
    .to_string();
    let (primary_url, primary) = spawn_fake_openai_provider_with_responses(
        primary_statuses
            .into_iter()
            .map(|status| (status, content.clone()))
            .collect(),
    )?;
    let (fallback_url, fallback) = spawn_fake_openai_provider_with_responses(
        fallback_statuses
            .into_iter()
            .map(|status| (status, content.clone()))
            .collect(),
    )?;
    let out = temp.path().join("packet");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    run_with_env(
        temp.path(),
        env!("CARGO_BIN_EXE_ub-review"),
        &[
            "run",
            "--dry-run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--no-github-summary",
            "--posting",
            "artifact-only",
            "--model-mode",
            "auto",
            "--provider-policy",
            policy,
            "--minimax-provider-kind",
            "openai",
            "--opencode-endpoint-kind",
            "openai-chat",
            "--lanes",
            lanes,
            "--model-concurrency",
            "1",
            "--max-model-calls",
            budget,
            "--model-timeout-sec",
            "3",
        ],
        &[
            ("UB_REVIEW_MINIMAX_API_KEY", "dummy-local-primary"),
            ("UB_REVIEW_MINIMAX_API_URL", primary_url.as_str()),
            ("UB_REVIEW_OPENCODE_API_KEY", "dummy-local-fallback"),
            ("UB_REVIEW_OPENCODE_API_URL", fallback_url.as_str()),
        ],
    )?;
    let primary_requests = join_fake_provider(primary)?.len();
    let fallback_requests = join_fake_provider(fallback)?.len();
    let read = |name: &str| -> Result<serde_json::Value> {
        Ok(serde_json::from_slice(&fs::read(
            out.join("review").join(name),
        )?)?)
    };
    Ok(serde_json::json!({
        "primary_requests": primary_requests, "fallback_requests": fallback_requests,
        "review": read("review.json")?, "metrics": read("metrics.json")?, "gate": read("gate_outcome.json")?
    }))
}

#[test]
fn model_outage_degrades_review_without_reddening_enforced_gate() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_minimal_repo(&repo)?;

    let primary_key = "dummy-primary-key-for-authority-test";
    let (provider_url, provider) = spawn_fake_openai_provider_with_statuses(vec![503])?;
    let out = temp.path().join("packet");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    run_with_env(
        temp.path(),
        bin,
        &[
            "run",
            "--dry-run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--mode",
            "intelligent-ci",
            "--fail-on-gate",
            "true",
            "--no-github-summary",
            "--model-mode",
            "auto",
            "--provider-policy",
            "minimax-only",
            "--minimax-provider-kind",
            "openai",
            "--lanes",
            "correctness",
            "--tools",
            "cargo-allow",
            "--model-concurrency",
            "1",
            "--max-model-calls",
            "1",
            "--model-timeout-sec",
            "10",
        ],
        &[
            ("UB_REVIEW_MINIMAX_API_KEY", primary_key),
            ("UB_REVIEW_MINIMAX_API_URL", provider_url.as_str()),
        ],
    )?;
    let provider_requests = join_fake_provider(provider)?;
    assert_eq!(provider_requests.len(), 1);

    let preflights: serde_json::Value = serde_json::from_slice(&fs::read(
        out.join("review/provider-preflight-status.json"),
    )?)?;
    let preflight = preflights
        .as_array()
        .and_then(|receipts| receipts.first())
        .ok_or_else(|| anyhow::anyhow!("missing provider outage receipt"))?;
    assert_eq!(preflight["status"], "failed");
    assert_eq!(preflight["http_status"], 503);

    let review: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/review.json"))?)?;
    assert!(review["model_lanes"].as_array().is_some_and(|lanes| {
        lanes
            .iter()
            .any(|lane| lane["status"] == "preflight_failed")
    }));

    let terminal: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/terminal_state.json"))?)?;
    assert!(matches!(
        terminal["status"].as_str(),
        Some("artifact-only") | Some("failed-to-review")
    ));

    let gate: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/gate_outcome.json"))?)?;
    assert_eq!(gate["conclusion"], "pass");
    assert_eq!(gate["evidence_gaps_blocking"], 0);
    assert!(gate["evidence_gaps_advisory"].as_u64().unwrap_or_default() > 0);
    assert!(gate["reasons"].as_array().is_some_and(Vec::is_empty));
    // #839: enforcement stays non-blocking (`conclusion` is still `pass`), but
    // the reported results must not claim the outage produced a clean review.
    assert_ne!(gate["analysis_result"], "clean");
    assert_ne!(gate["gate_result"], "pass");
    assert!(
        gate["not_proven_reasons"]
            .as_array()
            .is_some_and(|reasons| !reasons.is_empty()),
        "gate_outcome must name why nothing was proven: {gate}"
    );
    assert_eq!(gate["model_coverage"]["lanes_usable"], 0);
    let shadow = read_json(&out.join("review/finalized_outcome.json"))?;
    assert_eq!(
        shadow["review_availability"],
        serde_json::json!({"unavailable":"provider_unavailable"})
    );
    assert_eq!(shadow["review_result"], "not_proven");
    assert_eq!(shadow["delivery_result"], "not_needed");
    assert_eq!(shadow["ci_evidence_result"], "not_proven");
    Ok(())
}

#[test]
fn usable_model_finding_cannot_override_required_sensor_gap() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_minimal_repo(&repo)?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    let config = temp.path().join("config.toml");
    let finding = "Add a regression test for the changed answer";
    let response = serde_json::json!({
        "summary": finding,
        "inline_comments": [],
        "summary_only_findings": [{
            "severity": "medium",
            "confidence": "high",
            "reason": finding,
            "evidence": "src/lib.rs changes answer from 41 to 42 without updating a test."
        }]
    });

    for required in [false, true] {
        // The same deliberately unavailable sensor is advisory in the control.
        fs::write(
            &config,
            format!(
                r#"[repo]
kind = "rust"
ledger = ""

[review]
enable_default_lanes = false

[[lanes]]
id = "correctness"
role = "Correctness fixture"
focus = "Inspect the changed answer"

[tools.tokmd]
enabled = false
required = {required}
"#
            ),
        )?;
        let (provider_url, provider) = spawn_fake_openai_provider_with_contents(vec![
            fake_openai_lane_content(),
            response.to_string(),
        ])?;
        let out = temp.path().join(format!("required-{required}"));
        // Produce a packet in both cases and enforce it through the Action's CLI consumer.
        run_with_env(
            temp.path(),
            bin,
            &[
                "run",
                "--dry-run",
                "--config",
                path_str(&config)?,
                "--root",
                path_str(&repo)?,
                "--base",
                "HEAD~1",
                "--head",
                "HEAD",
                "--out",
                path_str(&out)?,
                "--mode",
                "intelligent-ci",
                "--fail-on-gate",
                "false",
                "--no-github-summary",
                "--posting",
                "artifact-only",
                "--model-mode",
                "auto",
                "--provider-policy",
                "minimax-only",
                "--minimax-provider-kind",
                "openai",
                "--lanes",
                "correctness",
                "--tools",
                "tokmd",
                "--model-concurrency",
                "1",
                "--max-model-calls",
                "1",
                "--model-timeout-sec",
                "10",
            ],
            &[
                ("UB_REVIEW_MINIMAX_API_KEY", "dummy-local-gate-fixture"),
                ("UB_REVIEW_MINIMAX_API_URL", provider_url.as_str()),
            ],
        )?;
        assert_eq!(join_fake_provider(provider)?.len(), 2);
        let review_dir = out.join("review");
        let shadow = read_json(&review_dir.join("finalized_outcome.json"))?;
        assert_eq!(shadow["review_result"], "findings");
        assert_eq!(shadow["ci_evidence_result"], "not_proven");
        if required {
            assert_eq!(shadow["obligations"][0]["id"], "sensor:tokmd");
            assert_eq!(
                shadow["obligations"][0]["result"]["unavailable"],
                "deferred"
            );
        }
        let review: serde_json::Value =
            serde_json::from_slice(&fs::read(review_dir.join("review.json"))?)?;
        assert_eq!(review["model_lanes"][0]["lane"], "correctness");
        assert_eq!(review["model_lanes"][0]["status"], "ok");
        assert!(fs::read_to_string(review_dir.join("review.md"))?.contains(finding));

        let gate_path = review_dir.join("gate_outcome.json");
        let gate: serde_json::Value = serde_json::from_slice(&fs::read(&gate_path)?)?;
        assert_eq!(gate["analysis_result"], "findings");
        assert_eq!(gate["model_coverage"]["lanes_usable"], 1);
        let output = isolated_command(bin, temp.path())
            .args([
                "gate-check",
                "--gate-outcome",
                path_str(&gate_path)?,
                "--mode",
                "intelligent-ci",
                "--fail-on-gate",
                "true",
            ])
            .fixture_output()?;
        let diagnostic = String::from_utf8(output.stdout)?;
        if required {
            assert_eq!(output.status.code(), Some(1), "{diagnostic}");
            assert_eq!(gate["conclusion"], "inconclusive");
            assert_eq!(gate["gate_result"], "not_proven");
            assert_eq!(gate["evidence_gaps_blocking"], 1);
            assert_eq!(gate["reasons"][0]["kind"], "required-sensor");
            assert_eq!(gate["reasons"][0]["id"], "tokmd");
            assert!(
                diagnostic.contains("required evidence unavailable: tokmd"),
                "{diagnostic}"
            );
        } else {
            assert_eq!(output.status.code(), Some(0), "{diagnostic}");
            assert_eq!(gate["conclusion"], "pass");
            assert_eq!(gate["evidence_gaps_blocking"], 0);
        }
    }
    Ok(())
}

/// A successful preflight does not grant credit to a later disconnected lane.
/// Recovery reuses the same revision/output path so stale failure state cannot
/// silently poison the next attempt. This is rerun recovery, not checkpointing.
#[test]
fn model_transport_failure_after_preflight_remains_incomplete_and_rerunnable() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_minimal_repo(&repo)?;
    let out = temp.path().join("packet");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    let args = [
        "run",
        "--dry-run",
        "--config",
        path_str(&config)?,
        "--root",
        path_str(&repo)?,
        "--base",
        "HEAD~1",
        "--head",
        "HEAD",
        "--out",
        path_str(&out)?,
        "--mode",
        "intelligent-ci",
        "--fail-on-gate",
        "true",
        "--no-github-summary",
        "--model-mode",
        "auto",
        "--provider-policy",
        "minimax-only",
        "--minimax-provider-kind",
        "openai",
        "--lanes",
        "correctness",
        "--tools",
        "cargo-allow",
        "--model-concurrency",
        "1",
        "--max-model-calls",
        "1",
        "--model-timeout-sec",
        "10",
    ];
    let mut failed_revision = None;
    for recovering in [false, true] {
        let (provider_url, provider) = if recovering {
            spawn_fake_openai_provider(2)?
        } else {
            // First request succeeds (preflight), second disconnects (lane).
            spawn_fake_openai_provider_with_statuses(vec![200, 0])?
        };
        run_with_env(
            temp.path(),
            bin,
            &args,
            &[
                ("UB_REVIEW_MINIMAX_API_KEY", "dummy-transport-recovery-key"),
                ("UB_REVIEW_MINIMAX_API_URL", provider_url.as_str()),
            ],
        )?;
        assert_eq!(join_fake_provider(provider)?.len(), 2);
        let read = |path: &str| -> Result<serde_json::Value> {
            Ok(serde_json::from_slice(&fs::read(out.join(path))?)?)
        };
        let preflight = read("review/provider-preflight-status.json")?;
        assert_eq!(preflight[0]["status"], "ok");
        let revision = read("input/revision-admission.json")?;
        let review = read("review/review.json")?;
        let lane = review["model_lanes"]
            .as_array()
            .and_then(|lanes| lanes.iter().find(|lane| lane["lane"] == "correctness"))
            .ok_or_else(|| anyhow::anyhow!("correctness lane receipt missing"))?;
        let gate = read("review/gate_outcome.json")?;
        let terminal = read("review/terminal_state.json")?;
        let gaps = review["missing_or_failed_model_evidence"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("model evidence gaps missing"))?;
        // Legacy advisory enforcement may pass while semantic review is missing.
        assert_eq!(gate["conclusion"], "pass");
        if recovering {
            assert_eq!(failed_revision.as_ref(), Some(&revision));
            assert_eq!(lane["status"], "ok");
            assert_eq!(gate["model_coverage"]["lanes_usable"], 1);
            assert_eq!(terminal["usable_model_lanes"], 1);
            assert!(gaps.is_empty(), "stale model failure retained: {gaps:?}");
        } else {
            failed_revision = Some(revision);
            assert_eq!(lane["status"], "failed");
            // curl reports 000 when the peer closes without an HTTP response.
            assert_eq!(lane["http_status"], 0);
            assert_eq!(gate["model_coverage"]["lanes_usable"], 0);
            assert_eq!(terminal["usable_model_lanes"], 0);
            assert_eq!(gate["analysis_result"], "not_proven");
            assert_eq!(gate["gate_result"], "not_proven");
            assert_eq!(terminal["status"], "artifact-only");
            assert!(
                gaps.iter()
                    .any(|gap| gap["lane"] == "correctness" && gap["status"] == "failed")
            );
            assert!(
                gate["not_proven_reasons"]
                    .as_array()
                    .is_some_and(|reasons| !reasons.is_empty())
            );
            let lane_dir = out.join("review/model/correctness");
            assert!(lane_dir.join("request.json").is_file());
            assert!(!lane_dir.join("content.json").exists());
            assert!(!fs::read_to_string(lane_dir.join("stderr.txt"))?.is_empty());
        }
    }
    Ok(())
}

#[test]
fn intelligent_ci_runs_advisory_proof_planner_lane_before_request_broker() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join("src"))?;
    write_file(
        &repo.join("Cargo.toml"),
        r#"[package]
name = "planner-lane-fixture"
version = "0.1.0"
edition = "2024"

[lib]
path = "src/lib.rs"
"#,
    )?;
    write_file(
        &repo.join("src/lib.rs"),
        r#"pub fn value() -> usize {
    1
}
"#,
    )?;

    run(&repo, "git", &["init"])?;
    run(
        &repo,
        "git",
        &["config", "user.email", "ub-review@example.invalid"],
    )?;
    run(&repo, "git", &["config", "user.name", "UB Review Test"])?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "baseline"])?;

    write_file(
        &repo.join("src/lib.rs"),
        r#"pub fn value() -> usize {
    2
}
"#,
    )?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "change value"])?;

    let planner_content = serde_json::json!({
        "summary": null,
        "observations": [
            {
                "claim": "Planner identified one cheap focused proof request.",
                "question": "proof-planner",
                "kind": "test-gap",
                "status": "open",
                "severity": "medium",
                "confidence": "high",
                "evidence": ["fake planner response"]
            }
        ],
        "candidate_findings": [],
        "summary_only_findings": [],
        "failed_objections": [],
        "proof_requests": [
            {
                "command": "cargo test --locked planner_requested_proof",
                "reason": "Focused planner request should route through the central broker.",
                "cost": "focused-test",
                "timeout_sec": 60,
                "required": false
            }
        ]
    })
    .to_string();
    let dummy_key = "dummy-minimax-key-for-proof-planner-lane";
    let (provider_url, provider) = spawn_fake_openai_provider_with_contents(vec![
        fake_openai_lane_content(),
        fake_openai_lane_content(),
        planner_content,
    ])?;
    let out = temp.path().join("packet");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    run_with_env(
        temp.path(),
        bin,
        &[
            "run",
            "--dry-run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--mode",
            "intelligent-ci",
            "--no-github-summary",
            "--model-mode",
            "auto",
            "--provider-policy",
            "minimax-only",
            "--minimax-provider-kind",
            "openai",
            "--lanes",
            "tests-red-green",
            "--model-concurrency",
            "1",
            "--max-model-calls",
            "2",
            "--model-timeout-sec",
            "10",
        ],
        &[
            ("UB_REVIEW_MINIMAX_API_KEY", dummy_key),
            ("UB_REVIEW_MINIMAX_API_URL", provider_url.as_str()),
        ],
    )?;
    let provider_requests = join_fake_provider(provider)?;
    assert_eq!(provider_requests.len(), 3);

    let planner_artifact_dir = out.join("review/model/proof-planner");
    for name in [
        "request.json",
        "response.json",
        "content.json",
        "stderr.txt",
    ] {
        let path = planner_artifact_dir.join(name);
        assert!(path.exists(), "missing {}", path.display());
        let text = fs::read_to_string(&path)?;
        assert!(
            !text.contains(dummy_key),
            "secret leaked to {}",
            path.display()
        );
    }

    let review: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/review.json"))?)?;
    let model_lanes = review["model_lanes"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("model_lanes missing"))?;
    let planner_lane = model_lanes
        .iter()
        .find(|lane| lane["lane"].as_str() == Some("proof-planner"))
        .ok_or_else(|| anyhow::anyhow!("proof-planner model lane missing"))?;
    assert_eq!(planner_lane["status"], "ok");
    assert_eq!(planner_lane["provider"], "minimax");
    assert_eq!(planner_lane["endpoint_kind"], "openai-chat");
    assert!(
        review["observations"]
            .as_array()
            .is_some_and(|observations| observations.iter().any(|observation| {
                observation["lane"].as_str() == Some("proof-planner")
                    && observation["kind"].as_str() == Some("test-gap")
            }))
    );

    let proof_requests: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_requests.json"))?)?;
    let planner_request = proof_requests
        .iter()
        .find(|request| request["lane"].as_str() == Some("proof-planner"))
        .ok_or_else(|| anyhow::anyhow!("planner proof request missing"))?;
    assert_eq!(
        planner_request["command"],
        "cargo test --locked planner_requested_proof"
    );
    assert_eq!(planner_request["cost"], "focused-test");
    let request_id = json_str_field(planner_request, "id")?;

    let planner_input: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/proof_planner_input.json"))?)?;
    assert!(
        planner_input["proof_requests"]
            .as_array()
            .is_some_and(|requests| requests.iter().any(|request| {
                request["id"].as_str() == Some(request_id)
                    && request["lane"].as_str() == Some("proof-planner")
            }))
    );
    let planner_output: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/proof_planner_output.json"))?)?;
    assert!(
        planner_output["proof_tasks"]
            .as_array()
            .is_some_and(|tasks| tasks.iter().any(|task| {
                task["request_ids"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(request_id)))
            }))
    );

    let receipts: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_receipts.json"))?)?;
    assert!(receipts.iter().any(|receipt| {
        receipt["request_ids"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(request_id)))
            && receipt["result"].as_str() == Some("skipped_profile")
    }));
    Ok(())
}

#[test]
fn late_model_duplicates_extend_settled_test_and_build_without_new_dispatch() -> Result<()> {
    for (policy, model) in [(true, false), (false, true), (false, false)] {
        let gate = check_late_duplicate_obligations(DuplicateSource::Primary, policy, model)?;
        assert_eq!(
            gate["required_proof"]["matched"],
            if policy { 2 } else { 0 }
        );
        assert_eq!(
            gate["planner_required_proofs"]["total"],
            if policy || model { 2 } else { 0 }
        );
    }
    Ok(())
}

#[test]
fn primary_replan_keeps_settled_prices_when_a_new_build_runs() -> Result<()> {
    for model in [false, true] {
        let gate =
            check_late_duplicate_obligations(DuplicateSource::PrimaryWithBuild, false, model)?;
        assert_eq!(gate["required_proof"]["matched"], 0);
        assert_eq!(
            gate["planner_required_proofs"]["total"],
            if model { 2 } else { 0 }
        );
    }
    Ok(())
}

#[test]
fn orchestrator_follow_up_duplicates_reuse_settled_test_and_build() -> Result<()> {
    for (policy, model) in [(true, false), (false, false), (false, true)] {
        let gate = check_late_duplicate_obligations(DuplicateSource::FollowUp, policy, model)?;
        assert_eq!(
            gate["required_proof"]["matched"],
            if policy { 2 } else { 0 }
        );
        assert_eq!(
            gate["planner_required_proofs"]["total"],
            if policy || model { 2 } else { 0 }
        );
    }
    Ok(())
}

enum DuplicateSource {
    Primary,
    PrimaryWithBuild,
    FollowUp,
}

fn check_late_duplicate_obligations(
    source: DuplicateSource,
    policy_required: bool,
    model_required: bool,
) -> Result<serde_json::Value> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let repo = root.join("repo");
    init_minimal_repo(&repo)?;
    let config = root.join("config.toml");
    let mut policy = String::from("profile = \"gh-runner-full\"\n");
    let mut requests = Vec::new();
    for (id, command, cost) in [
        (
            "test",
            "cargo test --locked required_proof_smoke",
            "focused-test",
        ),
        ("build", "cargo check --workspace --locked", "focused-build"),
    ] {
        policy.push_str(&format!(
            r#"
[[proof.required]]
id = "{id}"
command = "{command}"
reason = "Policy proof"
cost = "{cost}"
timeout_sec = 30
required = {policy_required}
"#
        ));
        requests.push(serde_json::json!({
            "command":command, "reason":"Model duplicate", "cost":cost,
            "timeout_sec":600, "required":model_required
        }));
    }
    let new_build = matches!(source, DuplicateSource::PrimaryWithBuild);
    let extra_command = "cargo check --workspace --all-targets --locked";
    if new_build {
        // This unrelated command forces a primary replan after the two
        // policy tasks have already run at 30 seconds per command.
        requests.push(serde_json::json!({
            "command":extra_command, "reason":"New build", "cost":"focused-build",
            "timeout_sec":45, "required":false
        }));
    }
    write_file(&config, &policy)?;
    let follow_up = matches!(source, DuplicateSource::FollowUp);
    let mut responses = vec![fake_openai_lane_content()];
    if follow_up {
        // Only the orchestrator asks for proof. The primary observation
        // opens its question, then the planner and reporter return no work.
        responses.push(
            serde_json::json!({
                "summary":null, "observations":[{
                    "claim":"New answer needs targeted coverage",
                    "question":"What evidence proves the new answer?",
                    "path":"src/lib.rs", "line":2,
                    "evidence":["src/lib.rs changed answer from 41 to 42."]
                }],
                "candidate_findings":[], "summary_only_findings":[],
                "failed_objections":[], "proof_requests":[]
            })
            .to_string(),
        );
        responses.push(fake_openai_lane_content());
        responses.push(fake_openai_lane_content());
    }
    responses.push(
        serde_json::json!({
            "summary":null, "observations":[], "candidate_findings":[],
            "summary_only_findings":[], "failed_objections":[],
            "proof_requests":requests
        })
        .to_string(),
    );
    let (url, provider) = spawn_fake_openai_provider_with_contents(responses)?;
    let tools = root.join("tools");
    write_fake_cargo(&tools)?;
    let path = prepend_to_path(&tools)?;
    let trace = root.join("trace");
    write_fake_tool_config(&tools, "cargo", &[("log", path_str(&trace)?)])?;
    let out = root.join("packet");
    run_with_env(
        root,
        env!("CARGO_BIN_EXE_ub-review"),
        &[
            "run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--mode",
            "intelligent-ci",
            "--no-github-summary",
            "--model-mode",
            "auto",
            "--provider-policy",
            "minimax-only",
            "--minimax-provider-kind",
            "openai",
            "--lanes",
            "tests-red-green",
            "--model-concurrency",
            "1",
            "--max-model-calls",
            if follow_up { "4" } else { "1" },
            "--model-timeout-sec",
            "10",
            "--tools",
            "cargo-allow",
        ],
        &[
            ("PATH", path.as_str()),
            ("UB_REVIEW_MINIMAX_API_KEY", "fixture-model-duplicate"),
            ("UB_REVIEW_MINIMAX_API_URL", url.as_str()),
        ],
    )?;
    let calls = join_fake_provider(provider)?;
    assert_eq!(calls.len(), if follow_up { 5 } else { 2 });
    let trace = fs::read_to_string(trace)?;
    assert_eq!(trace.matches("required_proof_smoke").count(), 2);
    assert_eq!(trace.matches("check --workspace --locked").count(), 1);
    assert_eq!(trace.matches(extra_command).count(), usize::from(new_build));
    let review = out.join("review");
    let evidence = read_json(&review.join("follow_up_evidence.json"))?;
    let late = json_array_field(&evidence, "proof_requests")?;
    let model_lane = if follow_up {
        assert!(
            calls
                .last()
                .context("follow-up prompt")?
                .contains("Follow-up question task")
        );
        assert_eq!(late.len(), 2);
        let lane = json_str_field(&late[0], "lane")?;
        assert!(lane.starts_with("orchestrator-follow-up-"));
        let canonical = read_json(&review.join("proof_requests.json"))?;
        let canonical = canonical.as_array().context("canonical requests")?;
        assert_eq!(canonical.len(), 4);
        // The second plan must replace the primary packet in place. A
        // nested or checkout-relative write would leave stale consumers.
        assert!(!out.join("review/review/proof_planner_input.json").exists());
        assert!(!repo.join("review/proof_planner_input.json").exists());
        let input = read_json(&out.join("review/proof_planner_input.json"))?;
        let planned = json_array_field(&input, "proof_requests")?;
        assert_eq!(planned.len(), canonical.len());
        for request in canonical {
            assert!(planned.iter().any(|row| row["id"] == request["id"]));
        }
        for request in late {
            assert_eq!(request["lane"], lane);
            let resolved = canonical
                .iter()
                .find(|r| r["id"] == request["id"])
                .context("follow-up request absent from canonical requests")?;
            assert_eq!(resolved["status"], "deduplicated");
        }
        lane
    } else {
        assert!(late.is_empty());
        "tests-red-green"
    };
    let gate = read_json(&review.join("gate_outcome.json"))?;
    let expected_policy = if policy_required { 2 } else { 0 };
    let expected_planner = if policy_required || model_required {
        2
    } else {
        0
    };
    let accounting = &gate["planner_required_proofs"];
    assert_eq!(accounting["gate_required_requests"], expected_policy);
    // Both sides pass in this fixture. Neither a non-discriminating
    // comparison nor a HEAD-only build proves a planner obligation.
    assert_eq!(accounting["unproven"], expected_planner);
    let portfolio = read_json(&review.join("proof_portfolio.json"))?;
    let planner = read_json(&review.join("proof_planner_output.json"))?;
    let receipts = read_json(&review.join("proof_receipts.json"))?;
    let receipts = receipts.as_array().context("receipts")?;
    let leases = read_json(&review.join("resource_leases.json"))?;
    let leases = leases.as_array().context("leases")?;
    let count = 2 + usize::from(new_build);
    assert_eq!(receipts.len(), count);
    assert_eq!(leases.len(), count);
    let history = read_json(&review.join("proof_portfolio_plan.json"))?;
    let terminal = read_json(&review.join("proof_portfolio_terminal.json"))?;
    assert_eq!(terminal["revision"], gate["revision"]);
    assert_eq!(terminal["missing_receipt_ids"], serde_json::json!([]));
    let links = json_array_field(&terminal, "receipts")?;
    assert_eq!(links.len(), receipts.len());
    for (index, receipt) in receipts.iter().enumerate() {
        assert_eq!(links[index]["source_index"], index);
        assert_eq!(links[index]["id"], receipt["id"]);
        assert_eq!(links[index]["request_ids"], receipt["request_ids"]);
        let round = links[index]["round"].as_u64().context("proof round")? as usize;
        let origin = &history["rounds"][round];
        assert!(json_array_field(origin, "produced_receipt_ids")?.contains(&receipt["id"]));
    }
    let tasks = json_array_field(&planner, "proof_tasks")?;
    let published = fs::read_to_string(out.join("proof_tasks.ndjson"))?;
    let rows = published
        .lines()
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<serde_json::Result<Vec<_>>>()?;
    assert_eq!(&rows, tasks);
    assert_eq!(tasks.len(), count);
    for task in tasks {
        let extra = json_str_field(task, "head_command")?.contains(extra_command);
        let consumers = if extra { 1 } else { 2 };
        let ids = json_array_field(task, "request_ids")?;
        assert_eq!(ids.len(), consumers);
        let candidate = json_array_field(&terminal, "candidates")?
            .iter()
            .find(|entry| entry["id"] == task["id"])
            .context("terminal candidate")?;
        let bound = json_array_field(candidate, "request_ids")?;
        assert_eq!(bound.len(), ids.len(), "settled proof lost a late consumer");
        assert!(ids.iter().all(|id| bound.contains(id)));
        if follow_up {
            let request = late
                .iter()
                .find(|r| r["cost"] == task["kind"])
                .context("follow-up request for planned task")?;
            assert!(ids.contains(&request["id"]));
        }
        let receipt = receipts
            .iter()
            .find(|r| r["id"] == task["id"])
            .context("receipt")?;
        let receipt_ids = json_array_field(receipt, "request_ids")?;
        assert_eq!(receipt_ids.len(), consumers);
        assert!(ids.iter().all(|id| receipt_ids.contains(id)));
        assert!(
            json_array_field(receipt, "requested_by")?
                .iter()
                .any(|l| l == model_lane)
        );
        let commands = json_array_field(receipt, "commands")?;
        let command_count = if task["kind"] == "focused-test" { 2 } else { 1 };
        let timeout = if extra { 45 } else { 30 };
        assert_eq!(commands.len(), command_count);
        assert!(
            commands
                .iter()
                .all(|command| command["timeout_sec"] == timeout)
        );
        let lease = leases
            .iter()
            .find(|lease| lease["consumer"] == task["id"])
            .context("execution lease")?;
        assert_eq!(lease["timeout_sec"], timeout * command_count);
        for (key, field) in [("candidate_tasks", "id"), ("decisions", "task_id")] {
            let row = json_array_field(&portfolio, key)?
                .iter()
                .find(|row| row[field] == task["id"])
                .context("portfolio row")?;
            assert_eq!(row["request_ids"], task["request_ids"]);
            assert_eq!(
                row["required"],
                !extra && (policy_required || model_required)
            );
            assert_eq!(
                row["estimated_cost_sec"], lease["timeout_sec"],
                "{key} {}",
                task["id"]
            );
        }
    }
    // A later consumer can extend a settled task without creating a
    // broker round. Both the live and saved summaries must retain it.
    for saved in [false, true] {
        if saved {
            run(
                root,
                env!("CARGO_BIN_EXE_ub-review"),
                &["summary", "--run-dir", path_str(&out)?],
            )?;
        }
        let summary = fs::read_to_string(out.join("running-summary.md"))?;
        assert!(
            summary.contains(&format!(
                "Required planner proofs: `0/{expected_planner}` proven"
            )),
            "policy={policy_required} model={model_required} follow_up={follow_up} build={new_build} saved={saved}\n{summary}"
        );
        assert!(
            !summary.contains("The proof totals could not be verified"),
            "{summary}"
        );
        assert_eq!(
            summary.matches("Required planner proof unproven:").count(),
            expected_planner as usize
        );
    }
    Ok(gate)
}

#[test]
fn duplicate_model_proof_requests_execute_once_with_all_request_ids() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_minimal_repo(&repo)?;

    let duplicate_command = "cargo test --locked duplicate_requested_proof";
    let duplicate_lane_content = serde_json::json!({
        "summary": null,
        "observations": [],
        "candidate_findings": [],
        "summary_only_findings": [],
        "failed_objections": [],
        "proof_requests": [
            {
                "command": duplicate_command,
                "reason": "A repeated focused proof request should run once with both request ids.",
                "cost": "focused-test",
                "timeout_sec": 60,
                "required": false
            }
        ]
    })
    .to_string();
    let dummy_key = "dummy-minimax-key-for-duplicate-proof-requests";
    let (provider_url, provider) = spawn_fake_openai_provider_with_contents(vec![
        fake_openai_lane_content(),
        duplicate_lane_content.clone(),
        duplicate_lane_content,
        fake_openai_lane_content(),
    ])
    .context("spawn fake OpenAI provider for duplicate proof requests")?;
    let fake_bin = temp.path().join("fake-bin");
    write_fake_cargo(&fake_bin)?;
    let path = prepend_to_path(&fake_bin)?;
    let fake_cargo_log = temp.path().join("fake-cargo.log");
    let fake_cargo_log_str = path_str(&fake_cargo_log)?.to_owned();
    write_fake_tool_config(&fake_bin, "cargo", &[("log", &fake_cargo_log_str)])?;
    let out = temp.path().join("packet");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    run_with_env(
        temp.path(),
        bin,
        &[
            "run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--mode",
            "intelligent-ci",
            "--no-github-summary",
            "--model-mode",
            "auto",
            "--provider-policy",
            "minimax-only",
            "--minimax-provider-kind",
            "openai",
            "--lanes",
            "tests-red-green,opposition",
            "--model-concurrency",
            "1",
            "--max-model-calls",
            "3",
            "--model-timeout-sec",
            "10",
            "--tools",
            "cargo-allow",
        ],
        &[
            ("PATH", path.as_str()),
            ("UB_REVIEW_MINIMAX_API_KEY", dummy_key),
            ("UB_REVIEW_MINIMAX_API_URL", provider_url.as_str()),
        ],
    )?;
    let provider_requests = join_fake_provider(provider)?;
    assert_eq!(provider_requests.len(), 4);

    let proof_requests: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_requests.json"))?)?;
    let duplicate_requests = proof_requests
        .iter()
        .filter(|request| request["command"].as_str() == Some(duplicate_command))
        .collect::<Vec<_>>();
    assert_eq!(duplicate_requests.len(), 2);
    let request_ids = duplicate_requests
        .iter()
        .map(|request| json_str_field(request, "id").map(ToOwned::to_owned))
        .collect::<Result<Vec<_>>>()?;
    assert_ne!(request_ids[0], request_ids[1]);
    assert!(duplicate_requests.iter().all(|request| {
        matches!(
            request["status"].as_str(),
            Some("satisfied")
                | Some("executed")
                | Some("deferred")
                | Some("failed")
                | Some("deduplicated")
        )
    }));
    assert!(
        duplicate_requests
            .iter()
            .any(|request| request["status"].as_str() == Some("deduplicated")),
        "duplicate requests must expose a terminal deduplicated disposition"
    );

    let groups: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_request_groups.json"))?)?;
    let group = groups
        .iter()
        .find(|group| group["command"].as_str() == Some(duplicate_command))
        .ok_or_else(|| anyhow::anyhow!("duplicate proof request group missing"))?;
    assert_eq!(group["status"], "executed");
    assert_eq!(group["duplicate_count"], 2);
    assert_eq!(group["request_ids"], serde_json::json!(request_ids));
    assert!(group["requested_by"].as_array().is_some_and(|lanes| {
        lanes
            .iter()
            .any(|lane| lane.as_str() == Some("tests-red-green"))
            && lanes.iter().any(|lane| lane.as_str() == Some("opposition"))
    }));

    let planner_output: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/proof_planner_output.json"))?)?;
    let duplicate_tasks = json_array_field(&planner_output, "proof_tasks")?
        .iter()
        .filter(|task| {
            task["command"].as_str().is_some_and(|command| {
                command.contains("cargo test --locked duplicate_requested_proof")
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        duplicate_tasks.len(),
        1,
        "duplicate requests must plan one broker task"
    );
    assert_eq!(
        duplicate_tasks[0]["request_ids"],
        serde_json::json!(request_ids)
    );

    let receipts: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_receipts.json"))?)?;
    let duplicate_receipts = receipts
        .iter()
        .filter(|receipt| receipt["request_ids"] == serde_json::json!(request_ids))
        .collect::<Vec<_>>();
    assert_eq!(
        duplicate_receipts.len(),
        1,
        "duplicate requests must produce one execution receipt"
    );
    let receipt = duplicate_receipts[0];
    assert_eq!(receipt["kind"], "focused-red-green");
    assert!(receipt["requested_by"].as_array().is_some_and(|lanes| {
        lanes
            .iter()
            .any(|lane| lane.as_str() == Some("tests-red-green"))
            && lanes.iter().any(|lane| lane.as_str() == Some("opposition"))
    }));
    let commands = json_array_field(receipt, "commands")?;
    assert_eq!(commands.len(), 2);
    assert_eq!(commands[0]["side"], "head");
    assert_eq!(commands[1]["side"], "base-plus-tests");

    let leases: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/resource_leases.json"))?)?;
    let duplicate_leases = leases
        .iter()
        .filter(|lease| lease["consumer"] == receipt["id"])
        .collect::<Vec<_>>();
    assert_eq!(duplicate_leases.len(), 1);
    assert_eq!(duplicate_leases[0]["status"], "granted");
    let receipt_source = format!(
        "review/proof_receipts.json#{}",
        json_str_field(receipt, "id")?
    );
    let lease_source = format!(
        "review/resource_leases.json#{}",
        json_str_field(duplicate_leases[0], "id")?
    );
    let fill_ledger: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/fill-ledger.json"))?)?;
    let duplicate_fill_entries = json_array_field(&fill_ledger, "entries")?
        .iter()
        .filter(|entry| {
            entry["kind"].as_str() == Some("proof-request")
                && request_ids
                    .iter()
                    .any(|request_id| entry["check_id"].as_str() == Some(request_id.as_str()))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        duplicate_fill_entries.len(),
        2,
        "each duplicate proof request must keep its own fill-ledger decision"
    );
    for entry in duplicate_fill_entries {
        assert_eq!(
            entry["artifact_path"].as_str(),
            Some(receipt_source.as_str())
        );
        assert_eq!(entry["cost"].as_str(), Some("focused-test"));
        let sources = json_array_field(entry, "source_artifacts")?;
        assert!(
            sources
                .iter()
                .any(|source| source.as_str() == Some(lease_source.as_str())),
            "selected proof-request fill must cite the broker lease source `{lease_source}`: {entry:#?}"
        );
    }

    let log = fs::read_to_string(fake_cargo_log)?;
    assert_eq!(
        log.lines()
            .filter(|line| line.contains("duplicate_requested_proof"))
            .count(),
        2,
        "duplicate model proof requests should run one red/green task:\n{log}"
    );
    Ok(())
}

#[test]
fn late_diff_proofs_settle_without_new_requests() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let tools = temp.path().join("tools");
    write_fake_bun(&tools)?;
    write_fake_cargo(&tools)?;
    let path = prepend_to_path(&tools)?;

    // Each comparison reserves over half of the 1800s budget. Settling
    // work makes room for another test without a new model request.
    for (case, test_count, receipt_count) in [
        ("builds", 1, 3),
        ("diff", 2, 2),
        ("spare", 3, 2),
        ("configured", 4, 4),
    ] {
        let root = temp.path().join(case);
        let repo = root.join("repo");
        init_minimal_repo(&repo)?;
        let mut policy = String::from("profile = \"gh-runner-full\"\n");
        let mut tests = String::new();
        for i in 0..test_count {
            tests.push_str(&format!("test('test{i}', () => {{}});\n"));
            if case == "configured" {
                // All four policy comparisons must retain their approved price.
                policy.push_str(&format!(
                    r#"
[[proof.required]]
id = "test-{i}"
command = "bun test test/late.test.ts -t test{i}"
reason = "Optional comparison"
cost = "focused-test"
timeout_sec = 500
required = false
"#
                ));
            }
        }
        if case == "builds" {
            for name in ["check", "doc"] {
                policy.push_str(&format!(
                    r#"
[[proof.required]]
id = "{name}"
command = "cargo {name} --workspace --locked"
reason = "Required build"
cost = "focused-build"
timeout_sec = 600
required = true
"#
                ));
            }
        }
        write_file(&repo.join("test/late.test.ts"), &tests)?;
        run(&repo, "git", &["add", "."])?;
        run(&repo, "git", &["commit", "-m", "add tests"])?;
        let config = root.join("config.toml");
        write_file(&config, &policy)?;
        let out = root.join("packet");
        run_with_env(
            &root,
            env!("CARGO_BIN_EXE_ub-review"),
            &[
                "run",
                "--config",
                path_str(&config)?,
                "--root",
                path_str(&repo)?,
                "--base",
                "HEAD~1",
                "--head",
                "HEAD",
                "--out",
                path_str(&out)?,
                "--mode",
                "intelligent-ci",
                "--model-mode",
                "off",
                "--no-github-summary",
                "--tools",
                "cargo-allow",
            ],
            &[("PATH", path.as_str())],
        )?;
        let dir = out.join("review");
        let portfolio = read_json(&dir.join("proof_portfolio.json"))?;
        let receipts = read_json(&dir.join("proof_receipts.json"))?;
        let rows = receipts.as_array().context("proof receipts")?;
        assert_eq!(rows.len(), receipt_count, "{case}");
        let gate = read_json(&dir.join("gate_outcome.json"))?;
        let leases = read_json(&dir.join("resource_leases.json"))?;
        let grants = leases.as_array().context("proof leases")?;
        assert_eq!(grants.len(), rows.len());
        let decisions = json_array_field(&portfolio, "decisions")?;
        assert_eq!(decisions.len(), rows.len() + usize::from(case == "spare"));
        assert!(json_array_field(&portfolio, "selected_task_ids")?.is_empty());
        assert!(decisions.iter().all(|row| row["status"] != "selected"));
        for receipt in rows {
            let decision = decisions
                .iter()
                .find(|row| row["task_id"] == receipt["id"])
                .context("executed proof missing from portfolio")?;
            assert_eq!(decision["status"], "answered_by_existing_receipt");
            assert_eq!(decision["receipt_ids"], serde_json::json!([receipt["id"]]));
            assert!(receipt["revision"]["digest"].is_string());
            assert_eq!(receipt["revision"], gate["revision"]);
            let grant = grants
                .iter()
                .find(|lease| lease["consumer"] == receipt["id"])
                .context("missing proof grant")?;
            assert_eq!(grant["status"], "granted");
            assert_eq!(grant["revision"], gate["revision"]);
            if case == "configured" {
                assert_eq!(receipt["commands"][0]["timeout_sec"], 500);
                assert_eq!(json_array_field(receipt, "request_ids")?.len(), 1);
                assert_eq!(decision["request_ids"], receipt["request_ids"]);
                assert_eq!(decision["estimated_cost_sec"], 1000);
                assert_eq!(grant["timeout_sec"], 1000);
            }
        }
        if case == "configured" {
            let requests = read_json(&dir.join("proof_requests.json"))?;
            let owners = requests.as_array().context("policy requests")?;
            assert_eq!(owners.len(), 4);
            assert!(
                owners
                    .iter()
                    .all(|request| request["status"] == "satisfied")
            );
        } else if case != "builds" {
            // Required builds now run before impact. Only the multi-test
            // cases rely on a follow-up to run the second comparison.
            let ledger = read_json(&dir.join("task_ledger_snapshot.json"))?;
            let id = format!("proof-command-{}-head", json_str_field(&rows[1], "id")?);
            let task = json_array_field(&ledger, "tasks")?
                .iter()
                .find(|row| row["id"] == id)
                .context("missing late command")?;
            assert!(
                json_array_field(task, "consumers")?
                    .iter()
                    .any(|consumer| consumer["id"] == "proof-phase:follow-up")
            );
        }
        if case == "spare" {
            let untouched = decisions
                .iter()
                .find(|row| rows.iter().all(|receipt| row["task_id"] != receipt["id"]))
                .context("missing untouched comparison")?;
            assert_eq!(untouched["status"], "declined_for_higher_value_proof");
            assert!(json_array_field(untouched, "receipt_ids")?.is_empty());
        }
        assert_eq!(portfolio["budget_seconds"], portfolio["remaining_seconds"]);
        let review = read_json(&dir.join("review.json"))?;
        let compiler = read_json(&dir.join("final_compiler_input.json"))?;
        assert_eq!(compiler["proof_receipts"], receipts);
        assert_eq!(review["proof_receipts"], receipts);
        assert_eq!(review["resource_leases"], leases);
    }
    Ok(())
}

#[test]
fn model_suggested_manual_cost_proof_request_is_rejected_before_execution() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_minimal_repo(&repo)?;

    let manual_command = "cargo test --locked manual_cost_should_not_execute";
    let planner_content = serde_json::json!({
        "summary": null,
        "observations": [],
        "candidate_findings": [],
        "summary_only_findings": [],
        "failed_objections": [],
        "proof_requests": [
            {
                "command": manual_command,
                "reason": "Manual-cost proof request must be parked instead of executed.",
                "cost": "manual",
                "timeout_sec": 60,
                "required": false
            }
        ]
    })
    .to_string();
    let dummy_key = "dummy-minimax-key-for-manual-cost-proof";
    let (provider_url, provider) = spawn_fake_openai_provider_with_contents(vec![
        fake_openai_lane_content(),
        fake_openai_lane_content(),
        planner_content,
    ])
    .context("spawn fake OpenAI provider for manual-cost proof request")?;
    let fake_bin = temp.path().join("fake-bin");
    write_fake_cargo(&fake_bin)?;
    let path = prepend_to_path(&fake_bin)?;
    let fake_cargo_log = temp.path().join("fake-cargo.log");
    let fake_cargo_log_str = path_str(&fake_cargo_log)?.to_owned();
    write_fake_tool_config(&fake_bin, "cargo", &[("log", &fake_cargo_log_str)])?;
    run_with_env(
        temp.path(),
        "cargo",
        &["--version"],
        &[("PATH", path.as_str())],
    )
    .context("fake cargo sanity check before manual-cost proof run")?;
    let out = temp.path().join("packet");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    run_with_env(
        temp.path(),
        bin,
        &[
            "run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--mode",
            "intelligent-ci",
            "--no-github-summary",
            "--model-mode",
            "auto",
            "--provider-policy",
            "minimax-only",
            "--minimax-provider-kind",
            "openai",
            "--lanes",
            "tests-red-green",
            "--model-concurrency",
            "1",
            "--max-model-calls",
            "2",
            "--model-timeout-sec",
            "10",
            "--tools",
            "cargo-allow",
        ],
        &[
            ("PATH", path.as_str()),
            ("UB_REVIEW_MINIMAX_API_KEY", dummy_key),
            ("UB_REVIEW_MINIMAX_API_URL", provider_url.as_str()),
        ],
    )?;
    let provider_requests = join_fake_provider(provider)?;
    assert_eq!(provider_requests.len(), 3);

    let proof_requests: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_requests.json"))?)?;
    let request = proof_requests
        .iter()
        .find(|request| request["command"].as_str() == Some(manual_command))
        .ok_or_else(|| anyhow::anyhow!("manual-cost proof request missing"))?;
    assert_eq!(request["status"], "unsupported");
    assert_eq!(request["cost"], "manual");
    let request_id = json_str_field(request, "id")?;

    let groups: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_request_groups.json"))?)?;
    let group = groups
        .iter()
        .find(|group| {
            group["request_ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(request_id)))
        })
        .ok_or_else(|| anyhow::anyhow!("manual-cost proof request group missing"))?;
    assert_eq!(group["status"], "unsupported");

    let planner_output: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/proof_planner_output.json"))?)?;
    let proof_tasks = json_array_field(&planner_output, "proof_tasks")?;
    assert!(
        proof_tasks.iter().all(|task| {
            !task["request_ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(request_id)))
        }),
        "unsupported manual-cost request must not become a proof task"
    );

    let receipts: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_receipts.json"))?)?;
    assert!(
        receipts.iter().all(|receipt| {
            !receipt["request_ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(request_id)))
        }),
        "unsupported manual-cost request must not receive an execution receipt"
    );
    let leases: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/resource_leases.json"))?)?;
    assert!(
        leases.iter().all(|lease| {
            !lease["command"]
                .as_str()
                .is_some_and(|command| command.contains(manual_command))
        }),
        "unsupported manual-cost request must not receive a command lease"
    );
    let log = fs::read_to_string(fake_cargo_log)?;
    assert!(log.contains("fake cargo --version"));
    assert!(!log.contains("manual_cost_should_not_execute"));
    Ok(())
}

#[test]
fn model_suggested_shell_token_proof_request_is_rejected_before_execution() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_minimal_repo(&repo)?;

    let shell_command =
        "cargo test --locked shell_token_should_not_execute && cargo test --locked should_not_run";
    let planner_content = serde_json::json!({
        "summary": null,
        "observations": [],
        "candidate_findings": [],
        "summary_only_findings": [],
        "failed_objections": [],
        "proof_requests": [
            {
                "command": shell_command,
                "reason": "Shell-shaped proof request must be rejected before execution.",
                "cost": "focused-test",
                "timeout_sec": 60,
                "required": false
            }
        ]
    })
    .to_string();
    let dummy_key = "dummy-minimax-key-for-shell-token-proof";
    let (provider_url, provider) = spawn_fake_openai_provider_with_contents(vec![
        fake_openai_lane_content(),
        fake_openai_lane_content(),
        planner_content,
    ])?;
    let fake_bin = temp.path().join("fake-bin");
    write_fake_cargo(&fake_bin)?;
    let path = prepend_to_path(&fake_bin)?;
    let fake_cargo_log = temp.path().join("fake-cargo.log");
    let fake_cargo_log_str = path_str(&fake_cargo_log)?.to_owned();
    write_fake_tool_config(&fake_bin, "cargo", &[("log", &fake_cargo_log_str)])?;
    run_with_env(
        temp.path(),
        "cargo",
        &["--version"],
        &[("PATH", path.as_str())],
    )?;
    let out = temp.path().join("packet");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    run_with_env(
        temp.path(),
        bin,
        &[
            "run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--mode",
            "intelligent-ci",
            "--no-github-summary",
            "--model-mode",
            "auto",
            "--provider-policy",
            "minimax-only",
            "--minimax-provider-kind",
            "openai",
            "--lanes",
            "tests-red-green",
            "--model-concurrency",
            "1",
            "--max-model-calls",
            "2",
            "--model-timeout-sec",
            "10",
            "--tools",
            "cargo-allow",
        ],
        &[
            ("PATH", path.as_str()),
            ("UB_REVIEW_MINIMAX_API_KEY", dummy_key),
            ("UB_REVIEW_MINIMAX_API_URL", provider_url.as_str()),
        ],
    )?;
    let provider_requests = join_fake_provider(provider)?;
    assert_eq!(provider_requests.len(), 3);

    let proof_requests: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_requests.json"))?)?;
    let request = proof_requests
        .iter()
        .find(|request| request["command"].as_str() == Some(shell_command))
        .ok_or_else(|| anyhow::anyhow!("shell-token proof request missing"))?;
    assert_eq!(request["status"], "unsupported");
    assert_eq!(request["cost"], "focused-test");
    let request_id = json_str_field(request, "id")?;

    let groups: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_request_groups.json"))?)?;
    let group = groups
        .iter()
        .find(|group| {
            group["request_ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(request_id)))
        })
        .ok_or_else(|| anyhow::anyhow!("shell-token proof request group missing"))?;
    assert_eq!(group["status"], "unsupported");

    let planner_output: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/proof_planner_output.json"))?)?;
    let proof_tasks = json_array_field(&planner_output, "proof_tasks")?;
    assert!(
        proof_tasks.iter().all(|task| {
            !task["request_ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(request_id)))
        }),
        "unsupported shell-token request must not become a proof task"
    );

    let receipts: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_receipts.json"))?)?;
    assert!(
        receipts.iter().all(|receipt| {
            !receipt["request_ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(request_id)))
        }),
        "unsupported shell-token request must not receive an execution receipt"
    );
    let leases: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/resource_leases.json"))?)?;
    assert!(
        leases.iter().all(|lease| {
            !lease["command"]
                .as_str()
                .is_some_and(|command| command.contains(shell_command))
        }),
        "unsupported shell-token request must not receive a command lease"
    );
    let log = fs::read_to_string(fake_cargo_log)?;
    assert!(log.contains("fake cargo --version"));
    assert!(!log.contains("shell_token_should_not_execute"));
    assert!(!log.contains("should_not_run"));
    Ok(())
}

#[test]
fn model_auto_run_overlaps_initial_diff_proof_with_model_lanes() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    fs::create_dir_all(&repo)?;
    write_file(&repo.join("README.md"), "# scheduler overlap fixture\n")?;

    run(&repo, "git", &["init"])?;
    run(
        &repo,
        "git",
        &["config", "user.email", "ub-review@example.invalid"],
    )?;
    run(&repo, "git", &["config", "user.name", "UB Review Test"])?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "baseline"])?;

    write_file(
        &repo.join("test/js/bun/ffi/ffi.test.js"),
        r#"import { expect, test } from "bun:test";

test("no-finalizer toBuffer keeps caller memory alive", () => {
  expect(true).toBe(true);
});
"#,
    )?;
    run(&repo, "git", &["add", "."])?;
    run(
        &repo,
        "git",
        &["commit", "-m", "add focused ffi regression"],
    )?;

    let fake_bin = temp.path().join("fake-bin");
    write_fake_bun(&fake_bin)?;
    let path = prepend_to_path(&fake_bin)?;
    write_fake_tool_config(
        &fake_bin,
        "bun",
        &[("sleep_ms", "600"), ("sleep_seconds", "1")],
    )?;
    let dummy_key = "dummy-minimax-key-for-overlap-test";
    let (provider_url, provider) = spawn_fake_openai_provider(2)?;
    let out = temp.path().join("packet");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    run_with_env(
        temp.path(),
        bin,
        &[
            "run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--no-github-summary",
            "--model-mode",
            "auto",
            "--provider-policy",
            "minimax-only",
            "--minimax-provider-kind",
            "openai",
            "--lanes",
            "tests-red-green",
            "--model-concurrency",
            "1",
            "--max-model-calls",
            "1",
            "--model-timeout-sec",
            "10",
            "--tools",
            "cargo-allow",
        ],
        &[
            ("PATH", path.as_str()),
            ("UB_REVIEW_MINIMAX_API_KEY", dummy_key),
            ("UB_REVIEW_MINIMAX_API_URL", provider_url.as_str()),
        ],
    )?;
    let provider_requests = join_fake_provider(provider)?;
    assert_eq!(provider_requests.len(), 2);

    let metrics: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/metrics.json"))?)?;
    assert_eq!(metrics["proof_receipts"], 1);
    assert_eq!(metrics["models"]["model_lane_calls_attempted"], 1);
    assert!(
        metrics["run"]["investigation_proof_overlap_ms"]
            .as_u64()
            .is_some_and(|overlap| overlap > 0),
        "expected initial proof to overlap model lane execution"
    );
    assert!(
        metrics["run"]["local_proof_wall_ms"]
            .as_u64()
            .is_some_and(|wall| wall >= 600),
        "fake focused proof should contribute local proof wall time"
    );

    let scheduler: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/scheduler.json"))?)?;
    assert_eq!(
        scheduler["overlaps"]["investigation_proof_overlap_ms"],
        metrics["run"]["investigation_proof_overlap_ms"]
    );
    assert_eq!(
        scheduler["scheduler_roles"],
        metrics["run"]["scheduler_roles"]
    );
    let phases = scheduler["phases"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("scheduler phases missing"))?;
    let proof_phase = phases
        .iter()
        .find(|phase| phase["loop_id"] == "proof" && phase["stage"] == "initial-diff-broker")
        .ok_or_else(|| anyhow::anyhow!("initial diff proof phase missing"))?;
    let model_phase = phases
        .iter()
        .find(|phase| phase["loop_id"] == "model" && phase["stage"] == "primary")
        .ok_or_else(|| anyhow::anyhow!("primary model phase missing"))?;
    let proof_started = proof_phase["started_at_offset_ms"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("proof phase missing start"))?;
    let proof_finished = proof_phase["finished_at_offset_ms"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("proof phase missing finish"))?;
    let model_started = model_phase["started_at_offset_ms"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("model phase missing start"))?;
    let model_finished = model_phase["finished_at_offset_ms"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("model phase missing finish"))?;
    assert!(proof_started <= model_finished);
    assert!(proof_finished >= model_started);
    assert!(model_finished > model_started);

    let receipts: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_receipts.json"))?)?;
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0]["result"], "discriminating");
    Ok(())
}

#[test]
#[cfg(unix)]
fn configured_builds_keep_their_capacity_before_cargo_impact() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let repo = root.join("repo");
    write_file(
        &repo.join("Cargo.toml"),
        "[package]\nname = \"proof-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )?;
    write_file(&repo.join("Cargo.lock"), "version = 4\n")?;
    let mut targets = Vec::new();
    for name in ["one", "two", "three"] {
        let path = repo.join(format!("tests/{name}.rs"));
        write_file(&path, "#[test] fn smoke() {}\n")?;
        targets.push(serde_json::json!({"name": name, "kind": ["test"], "src_path": path}));
    }
    init_minimal_repo(&repo)?;
    let config = root.join("config.toml");
    let commands = [
        ("policy", "cargo xtask policy-check", 300),
        (
            "check",
            "cargo check --workspace --all-targets --locked",
            600,
        ),
        ("doc", "cargo doc --workspace --no-deps --locked", 600),
    ];
    let fake_bin = root.join("fake-bin");
    write_fake_cargo(&fake_bin)?;
    let metadata = serde_json::json!({"workspace_root": repo, "workspace_members": ["proof-fixture"], "packages": [{"name":"proof-fixture", "manifest_path":repo.join("Cargo.toml"), "targets":targets, "dependencies":[]}], "resolve":{"nodes":[]}});
    write_file(&fake_bin.join("metadata.json"), &metadata.to_string())?;
    let fake_cargo = fake_bin.join("cargo");
    let original = fs::read_to_string(&fake_cargo)?;
    write_executable_fixture(&fake_cargo, &original.replacen("#!/bin/sh\n", "#!/bin/sh\nif [ \"$1\" = metadata ]; then cat \"$(dirname \"$0\")/metadata.json\"; exit 0; fi\n", 1))?;
    let path = prepend_to_path(&fake_bin)?;
    // Reuse the output so prior HEAD receipts cannot satisfy new declines.
    let out = root.join("packet");
    // Settling three quick Required builds leaves one of the four slots
    // for impact. With one build, only two 600s impacts fit after charging it.
    for (required, executed) in [(0, 3), (3, 1), (1, 2)] {
        let mut policy = String::from(
            "review_profile = \"bun-ub-v0\"\nprofile = \"gh-runner-full\"\n[repo]\nkind = \"rust\"\nledger = \"\"\nbase = \"HEAD~1\"\nhead = \"HEAD\"\n",
        );
        for (id, command, timeout) in &commands[..required] {
            policy.push_str(&format!("\n[[proof.required]]\nid = \"{id}\"\nlanguages = [\"rust\"]\ndiff_classes = [\"all\"]\ncommand = \"{command}\"\nreason = \"Configured build\"\ncost = \"focused-build\"\ntimeout_sec = {timeout}\nrequired = true\n"));
        }
        write_file(&config, &policy)?;
        run_with_env(
            root,
            env!("CARGO_BIN_EXE_ub-review"),
            &[
                "run",
                "--config",
                path_str(&config)?,
                "--root",
                path_str(&repo)?,
                "--base",
                "HEAD~1",
                "--head",
                "HEAD",
                "--out",
                path_str(&out)?,
                "--mode",
                "intelligent-ci",
                "--no-github-summary",
                "--model-mode",
                "off",
                "--tools",
                "cargo-allow",
            ],
            &[("PATH", path.as_str())],
        )?;
        let review = out.join("review");
        let gate = read_json(&review.join("gate_outcome.json"))?;
        assert_eq!(gate["required_proof"]["matched"], required);
        assert_eq!(gate["required_proof"]["passed"], required);
        let receipts: Vec<serde_json::Value> =
            serde_json::from_slice(&fs::read(review.join("proof_receipts.json"))?)?;
        assert_eq!(receipts.len(), required + executed);
        let history = read_json(&review.join("proof_portfolio_plan.json"))?;
        let terminal = read_json(&review.join("proof_portfolio_terminal.json"))?;
        let links = json_array_field(&terminal, "receipts")?;
        assert_eq!(links.len(), receipts.len());
        for (receipt, link) in receipts.iter().zip(links) {
            assert_eq!(link["id"], receipt["id"]);
            let round = link["round"].as_u64().context("dispatch round")? as usize;
            let expected = if receipt["kind"] == "focused-head" {
                "initial-impact"
            } else {
                "seeded-required"
            };
            assert_eq!(history["rounds"][round]["phase"], expected);
        }
        for &(_, command, _) in &commands[..required] {
            assert!(
                receipts[..required]
                    .iter()
                    .any(|row| row["kind"] == "focused-build"
                        && row["commands"][0]["command"] == command
                        && row["result"] == "head_passed")
            );
        }
        let portfolio = read_json(&review.join("proof_portfolio.json"))?;
        let decisions = json_array_field(&portfolio, "decisions")?;
        assert_eq!(decisions.len(), 3 + required);
        assert_eq!(
            decisions
                .iter()
                .filter(|row| row["kind"] == "focused-head"
                    && row["status"] == "declined_for_higher_value_proof"
                    && row["required"] == false
                    && row["receipt_ids"] == serde_json::json!([]))
                .count(),
            3 - executed
        );
        assert!(json_array_field(&portfolio, "selected_task_ids")?.is_empty());
        assert_eq!(
            receipts
                .iter()
                .filter(|receipt| receipt["kind"] == "focused-head")
                .count(),
            executed
        );
        assert!(decisions.iter().all(|row| row["status"] != "selected"));
    }
    Ok(())
}

// Use real Cargo and a marker in the test process so receipt deduplication
// alone cannot hide a duplicate execution.
fn run_required_impact_fixture(
    dir: &Path,
    profile: &str,
    required_command: &str,
    cost: &str,
) -> Result<()> {
    let repo = dir.join("repo");
    write_file(
        &repo.join("Cargo.toml"),
        "[package]\nname = \"impact-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )?;
    write_file(
        &repo.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"impact-fixture\"\nversion = \"0.1.0\"\n",
    )?;
    write_file(
        &repo.join("tests/smoke.rs"),
        &format!(
            r#"#[test]
fn smoke() -> std::io::Result<()> {{
    use std::io::Write;
    let answer = impact_fixture::answer();
    let mut log = std::fs::OpenOptions::new().append(true).create(true).open({:?})?;
    writeln!(log, "{{answer}}")?;
    assert_eq!(answer, 42);
    Ok(())
}}"#,
            dir.join("test-processes")
        ),
    )?;
    init_minimal_repo(&repo)?;
    let config = dir.join("config.toml");
    write_file(
        &config,
        &format!(
            r#"
review_profile = "bun-ub-v0"
profile = "{profile}"
[repo]
kind = "rust"
ledger = ""
base = "HEAD~1"
head = "HEAD"
[[proof.required]]
id = "required"
languages = ["rust"]
diff_classes = ["all"]
command = "{required_command}"
reason = "Required fixture command"
cost = "{cost}"
timeout_sec = 60
required = true
"#
        ),
    )?;
    run_impact_fixture_with_config(dir, &config)
}

fn run_impact_fixture_with_config(dir: &Path, config: &Path) -> Result<()> {
    run_impact_fixture_with_tools(dir, config, "cargo-allow")
}

fn run_impact_fixture_with_tools(dir: &Path, config: &Path, tools: &str) -> Result<()> {
    let repo = dir.join("repo");
    run(
        dir,
        env!("CARGO_BIN_EXE_ub-review"),
        &[
            "run",
            "--config",
            path_str(config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&dir.join("packet"))?,
            "--mode",
            "intelligent-ci",
            "--no-github-summary",
            "--model-mode",
            "off",
            "--tools",
            tools,
        ],
    )?;
    Ok(())
}

#[test]
fn reused_symbolic_head_starts_a_new_proof_portfolio() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    run_required_impact_fixture(
        root,
        "gh-runner-full",
        "cargo check --workspace --locked",
        "focused-build",
    )?;
    let repo = root.join("repo");
    let config = root.join("config.toml");
    let review = root.join("packet/review");
    let original = fs::read_to_string(&config)?;
    let gate = read_json(&review.join("gate_outcome.json"))?;
    assert_eq!(gate["planner_required_proofs"]["total"], 1);
    let old = read_json(&review.join("proof_portfolio.json"))?;
    let old_task = json_array_field(&old, "decisions")?
        .iter()
        .find(|row| row["required"] == true)
        .context("missing original Required decision")?;
    let id = json_str_field(old_task, "task_id")?;
    assert_eq!(old_task["receipt_ids"][0], id);
    let terminal_path = review.join("proof_portfolio_terminal.json");
    let plan_path = review.join("proof_portfolio_plan.json");
    let first = read_json(&terminal_path)?;
    assert_eq!(first["revision"], gate["revision"]);
    let planned = read_json(&plan_path)?;
    assert_eq!(planned["revision"], first["revision"]);
    let rounds = json_array_field(&planned, "rounds")?;
    assert!(
        rounds
            .iter()
            .any(|round| round["phase"] == "initial-impact")
    );
    let receipts = json_array_field(&first, "receipts")?;
    let on_disk = read_json(&review.join("proof_receipts.json"))?;
    assert_eq!(
        receipts.len(),
        on_disk.as_array().context("proof receipts")?.len()
    );
    for row in receipts {
        let index = row["source_index"].as_u64().context("receipt index")? as usize;
        assert_eq!(row["id"], on_disk[index]["id"]);
        assert_eq!(row["result"], on_disk[index]["result"]);
        assert_eq!(row["kind"], on_disk[index]["kind"]);
    }
    let required = receipts
        .iter()
        .find(|r| r["id"] == id)
        .context("Required proof")?;
    assert_eq!(required["candidate_id"], id);
    let round = required["round"]
        .as_u64()
        .context("Required broker round")? as usize;
    assert_eq!(rounds[round]["phase"], "seeded-required");

    write_file(
        &repo.join("src/lib.rs"),
        "pub fn answer() -> usize { 42 }\n",
    )?;
    run(&repo, "git", &["commit", "-am", "next head"])?;
    let (base_config, _) = original
        .split_once("[[proof.required]]")
        .context("missing proof policy")?;
    write_file(&config, base_config)?;
    run_impact_fixture_with_config(root, &config)?;
    let next = read_json(&review.join("gate_outcome.json"))?;
    assert_ne!(next["revision"]["digest"], gate["revision"]["digest"]);
    assert_eq!(next["planner_required_proofs"]["total"], 0);
    assert!(!fs::read_to_string(review.join("proof_portfolio.json"))?.contains(id));
    assert!(!fs::read_to_string(review.join("proof_receipts.json"))?.contains(id));
    assert_eq!(read_json(&terminal_path)?["revision"], next["revision"]);
    for path in [terminal_path, plan_path] {
        assert!(!fs::read_to_string(path)?.contains(id));
    }

    // The same command under optional policy is configured work, even though
    // the previous run of that command was Required.
    write_file(
        &config,
        &original.replace("required = true", "required = false"),
    )?;
    run_impact_fixture_with_config(root, &config)?;
    let ledger = read_json(&review.join("task_ledger_snapshot.json"))?;
    let command = json_array_field(&ledger, "tasks")?
        .iter()
        .find(|row| row["id"] == format!("proof-command-{id}-head"))
        .context("optional configured command missing")?;
    assert_eq!(command["source"], "Configured");
    assert!(
        json_array_field(command, "consumers")?
            .iter()
            .any(|consumer| consumer["id"] == "proof-phase:seeded-request"
                && consumer["requirement"] == "Optional")
    );
    Ok(())
}

#[test]
fn model_off_disabled_required_build_leaves_slot_for_impact() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    run_required_impact_fixture(
        temp.path(),
        "gh-runner-standard",
        "cargo check --workspace --locked",
        "focused-build",
    )?;
    let review = temp.path().join("packet/review");
    let leases: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(review.join("resource_leases.json"))?)?;
    assert!(
        leases
            .iter()
            .any(|l| l["kind"] == "focused-build" && l["status"] == "absent")
    );
    let gate = read_json(&review.join("gate_outcome.json"))?;
    assert_eq!(gate["required_proof"]["passed"], 0);
    assert_eq!(gate["required_proof"]["skipped"], 1);
    assert_eq!(
        leases
            .iter()
            .filter(|l| l["kind"] == "focused-test" && l["status"] == "granted")
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("test-processes"))?,
        "42\n"
    );
    Ok(())
}

#[test]
fn model_off_required_red_green_covers_only_the_optional_impact_head() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    run_required_impact_fixture(
        temp.path(),
        "gh-runner-full",
        "cargo test --locked --package impact-fixture --test smoke",
        "focused-test",
    )?;
    let review = temp.path().join("packet/review");
    let metrics = read_json(&review.join("metrics.json"))?;
    let wall = metrics["wall_clock_ms"]
        .as_u64()
        .context("run wall clock")?;
    let span = metrics["run"]["elapsed_wall_ms"]
        .as_u64()
        .context("stream span")?;
    assert!(
        wall >= span,
        "reported {wall} ms excludes part of the {span} ms stream span"
    );
    assert_eq!(metrics["wall_clock_seconds"], wall / 1_000);
    assert_eq!(
        fs::read_to_string(temp.path().join("test-processes"))?,
        "42\n41\n"
    );
    let leases: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(review.join("resource_leases.json"))?)?;
    let receipts: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(review.join("proof_receipts.json"))?)?;
    assert_eq!(receipts.len(), 1);
    let receipt = &receipts[0];
    assert_eq!(receipt["kind"], "focused-red-green");
    assert_eq!(receipt["result"], "discriminating");
    assert_eq!(receipt["commands"][0]["side"], "head");
    assert_eq!(receipt["commands"][0]["exit_code"], 0);
    assert_eq!(receipt["commands"][1]["side"], "base-plus-tests");
    assert_eq!(receipt["commands"][1]["status"], "failed");
    assert_eq!(leases.len(), 1);
    assert_eq!(leases[0]["consumer"], receipt["id"]);
    assert_eq!(leases[0]["status"], "granted");
    let portfolio = read_json(&review.join("proof_portfolio.json"))?;
    let impact = json_array_field(&portfolio, "decisions")?
        .iter()
        .find(|row| row["kind"] == "focused-head" && row["required"] == false)
        .context("missing distinct optional head decision")?;
    assert_ne!(impact["task_id"], receipt["id"]);
    assert_eq!(impact["status"], "satisfied_by_existing_evidence");
    assert_eq!(impact["receipt_ids"], serde_json::json!([receipt["id"]]));
    assert_eq!(
        impact["reason"],
        format!(
            "the HEAD command already passed in Required red/green receipt {}",
            json_str_field(receipt, "id")?
        )
    );
    Ok(())
}

#[cfg(unix)]
fn run_four_slot_build_fixture(
    dir: &Path,
    required: bool,
    provider_url: Option<&str>,
) -> Result<std::path::PathBuf> {
    let repo = dir.join("repo");
    write_file(
        &repo.join("Cargo.toml"),
        "[package]\nname = \"proof-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )?;
    write_file(&repo.join("src/lib.rs"), "pub fn value() -> u32 { 1 }\n")?;
    write_file(&repo.join("tests/smoke.rs"), "#[test] fn smoke() {}\n")?;
    write_file(
        &repo.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"proof-fixture\"\nversion = \"0.1.0\"\n",
    )?;
    run(&repo, "git", &["init"])?;
    run(
        &repo,
        "git",
        &["config", "user.email", "fixture@example.invalid"],
    )?;
    run(&repo, "git", &["config", "user.name", "Fixture"])?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "base"])?;
    write_file(&repo.join("src/lib.rs"), "pub fn value() -> u32 { 2 }\n")?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "change"])?;
    let config = dir.join("config.toml");
    let mut config_text = String::from(
        "review_profile = \"bun-ub-v0\"\nprofile = \"gh-runner-full\"\n[repo]\nkind = \"rust\"\nledger = \"\"\nbase = \"HEAD~1\"\nhead = \"HEAD\"\n",
    );
    for (id, command, timeout) in [
        (
            "policy",
            "cargo xtask policy-check",
            if required { 300 } else { 600 },
        ),
        (
            "check",
            "cargo check --workspace --all-targets --locked",
            600,
        ),
        ("doc", "cargo doc --workspace --no-deps --locked", 600),
    ] {
        if provider_url.is_some() && id == "doc" {
            continue;
        }
        config_text.push_str(&format!("\n[[proof.required]]\nid = \"{id}\"\nlanguages = [\"rust\"]\ndiff_classes = [\"source-general\"]\ncommand = \"{command}\"\nreason = \"Configured fixture build\"\ncost = \"focused-build\"\ntimeout_sec = {timeout}\nrequired = {required}\n"));
    }
    write_file(&config, &config_text)?;
    let fake_bin = dir.join("fake-bin");
    write_fake_cargo(&fake_bin)?;
    let metadata = serde_json::json!({"workspace_root": repo, "workspace_members": ["proof-fixture"], "packages": [{"name":"proof-fixture", "manifest_path":repo.join("Cargo.toml"), "targets":[{"name":"smoke", "kind":["test"], "src_path":repo.join("tests/smoke.rs")}], "dependencies":[]}], "resolve":{"nodes":[]}});
    write_file(&fake_bin.join("metadata.json"), &metadata.to_string())?;
    let fake_cargo = fake_bin.join("cargo");
    let original = fs::read_to_string(&fake_cargo)?;
    let shim = r#"#!/bin/sh
root="$(dirname "$0")/.."
if [ "$1" = metadata ]; then cat "$(dirname "$0")/metadata.json"; exit 0; fi
if [ -f "$root/fail-stage" ] && grep -Fq "$(cat "$root/fail-stage")" "$root/packet/events.ndjson"; then
    portfolio="$root/packet/review/proof_portfolio.json"
    if [ -f "$portfolio" ]; then mv "$portfolio" "$portfolio.before-failure"; fi
    mkdir -p "$portfolio"
fi
"#;
    write_executable_fixture(&fake_cargo, &original.replacen("#!/bin/sh\n", shim, 1))?;
    let path = prepend_to_path(&fake_bin)?;
    let log = dir.join("cargo.log");
    write_fake_tool_config(&fake_bin, "cargo", &[("log", path_str(&log)?)])?;
    let out = dir.join("packet");
    let mut env = vec![("PATH", path.as_str())];
    if let Some(url) = provider_url {
        env.push(("UB_REVIEW_MINIMAX_API_KEY", "dummy-fixture"));
        env.push(("UB_REVIEW_MINIMAX_API_URL", url));
    }
    run_with_env(
        dir,
        env!("CARGO_BIN_EXE_ub-review"),
        &[
            "run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--mode",
            "intelligent-ci",
            "--no-github-summary",
            "--model-mode",
            if provider_url.is_some() {
                "auto"
            } else {
                "off"
            },
            "--provider-policy",
            "minimax-only",
            "--minimax-provider-kind",
            "openai",
            "--lanes",
            "tests-red-green",
            "--model-concurrency",
            "1",
            "--max-model-calls",
            "1",
            "--model-timeout-sec",
            "10",
            "--tools",
            "cargo-allow",
        ],
        &env,
    )?;
    Ok(out)
}

#[test]
#[cfg(unix)]
fn broker_portfolio_write_error_stops_the_next_phase() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    for stage in [
        "seeded-required-broker",
        "initial-diff-broker",
        "seeded-request-broker",
        "model-request-broker",
    ] {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        write_file(&dir.join("fail-stage"), stage)?;
        let result = if stage == "model-request-broker" {
            // Supply the last build through a local model response so a real
            // model phase must propagate its portfolio write error.
            let content = serde_json::json!({
                "summary": null, "observations": [], "candidate_findings": [],
                "summary_only_findings": [], "failed_objections": [],
                "proof_requests": [{
                    "command": "cargo doc --workspace --no-deps --locked",
                    "cost": "focused-build", "timeout_sec": 600, "required": false,
                    "reason": "Check the documented API"
                }]
            });
            let (url, provider) = spawn_fake_openai_provider_with_contents(vec![
                fake_openai_lane_content(),
                content.to_string(),
            ])?;
            let result = run_four_slot_build_fixture(dir, false, Some(&url));
            assert_eq!(join_fake_provider(provider)?.len(), 2);
            result
        } else {
            run_four_slot_build_fixture(dir, stage == "seeded-required-broker", None)
        };
        let out = dir.join("packet");
        assert!(out.join("review/proof_portfolio.json").is_dir(), "{stage}");
        let events = event_records(&out.join("events.ndjson"))?;
        let failed = events
            .iter()
            .position(|row| {
                row["kind"] == "proof_loop_finished"
                    && row["payload"]["stage"] == stage
                    && row["payload"]["status"] == "failed"
            })
            .with_context(|| format!("missing failed {stage}"))?;
        assert!(
            !events[failed + 1..].iter().any(|row| {
                row["kind"]
                    .as_str()
                    .is_some_and(|kind| kind.ends_with("_loop_started"))
            }),
            "another loop started after failed {stage}"
        );
        assert!(result.is_err(), "the CLI lost the {stage} failure");
    }
    Ok(())
}

#[test]
fn model_off_optional_comparisons_settle_before_the_four_slot_cap() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let repo = root.join("repo");
    write_file(
        &repo.join("Cargo.toml"),
        "[package]\nname=\"probe\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[lib]\npath=\"src/probe.rs\"\n",
    )?;
    write_file(
        &repo.join("Cargo.lock"),
        "version=4\n[[package]]\nname=\"probe\"\nversion=\"0.1.0\"\n",
    )?;
    let mut source = String::from("include!(\"lib.rs\");\n");
    let mut policy = String::from(
        "review_profile=\"bun-ub-v0\"\nprofile=\"gh-runner-full\"\n[repo]\nkind=\"rust\"\nledger=\"\"\nbase=\"HEAD~1\"\nhead=\"HEAD\"\n",
    );
    for name in ["one", "two", "three", "four", "five"] {
        source.push_str(&format!(
            "#[test] fn {name}() {{ assert_eq!(answer(), 42); }}\n"
        ));
        policy.push_str(&format!("\n[[proof.required]]\nid=\"{name}\"\nlanguages=[\"rust\"]\ndiff_classes=[\"all\"]\ncommand=\"cargo test --locked {name}\"\nreason=\"Optional comparison\"\ncost=\"focused-test\"\ntimeout_sec=600\nrequired=false\n"));
    }
    write_file(&repo.join("src/probe.rs"), &source)?;
    init_minimal_repo(&repo)?;
    let config = root.join("config.toml");
    write_file(&config, &policy)?;
    run_impact_fixture_with_config(root, &config)?;
    let review = root.join("packet/review");
    let receipts = read_json(&review.join("proof_receipts.json"))?;
    let leases = read_json(&review.join("resource_leases.json"))?;
    // Each comparison reserves 1200 of 1800 seconds. All four need separate rounds.
    let receipts = receipts.as_array().context("missing receipts")?;
    let leases = leases.as_array().context("missing leases")?;
    assert_eq!(receipts.len(), 4);
    assert_eq!(leases.len(), 4);
    for (receipt, lease) in receipts.iter().zip(leases) {
        assert_eq!(receipt["result"], "discriminating");
        assert_eq!(lease["consumer"], receipt["id"]);
        assert_eq!(lease["status"], "granted");
        assert_eq!(lease["timeout_sec"], 1200);
    }
    let portfolio = read_json(&review.join("proof_portfolio.json"))?;
    assert!(json_array_field(&portfolio, "selected_task_ids")?.is_empty());
    let decisions = json_array_field(&portfolio, "decisions")?;
    assert_eq!(decisions.len(), 5);
    assert_eq!(
        decisions
            .iter()
            .filter(|row| row["status"] == "deferred_by_safe_wind_down"
                && row["receipt_ids"] == serde_json::json!([]))
            .count(),
        1
    );
    let scheduler = read_json(&review.join("scheduler.json"))?;
    assert!(
        !json_array_field(&scheduler, "phases")?
            .iter()
            .any(|row| row["stage"] == "model-request-broker")
    );
    Ok(())
}

#[test]
#[cfg(unix)]
fn model_off_late_optional_build_keeps_its_configured_source() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let out = run_four_slot_build_fixture(temp.path(), false, None)?;
    let receipts: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_receipts.json"))?)?;
    // Impact consumes part of the 1800s budget. Two 600s builds fit, then
    // their actual runtimes release enough time for the third on the next pass.
    assert_eq!(receipts.len(), 4);
    assert_eq!(receipts[0]["kind"], "focused-head");
    let ledger = read_json(&out.join("review/task_ledger_snapshot.json"))?;
    let tasks = json_array_field(&ledger, "tasks")?;
    let phase = "proof-phase:seeded-request";
    for receipt in &receipts[1..] {
        assert_eq!(receipt["kind"], "focused-build");
        assert_eq!(receipt["result"], "head_passed");
        let id = format!("proof-command-{}-head", json_str_field(receipt, "id")?);
        let task = tasks
            .iter()
            .find(|row| row["id"] == id)
            .context("missing configured build in command ledger")?;
        let consumers = json_array_field(task, "consumers")?;
        assert!(
            consumers
                .iter()
                .any(|consumer| consumer["id"] == phase && consumer["requirement"] == "Optional")
        );
        assert_eq!(task["source"], "Configured", "{phase}");
        assert!(
            !consumers
                .iter()
                .any(|consumer| consumer["id"] == "proof-phase:model-request")
        );
    }
    Ok(())
}

#[test]
#[cfg(unix)]
fn model_off_required_builds_precede_optional_impact_with_four_slots() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let out = run_four_slot_build_fixture(temp.path(), true, None)?;
    let receipts: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_receipts.json"))?)?;
    assert!(receipts.len() >= 3);
    assert!(receipts[..3].iter().all(|receipt| receipt["kind"] == "focused-build" && receipt["result"] == "head_passed"));
    assert!(
        receipts
            .iter()
            .skip(3)
            .any(|receipt| receipt["kind"] == "focused-head")
    );
    let ledger = read_json(&out.join("review/task_ledger_snapshot.json"))?;
    for receipt in &receipts {
        let id = format!("proof-command-{}-head", json_str_field(receipt, "id")?);
        let task = json_array_field(&ledger, "tasks")?
            .iter()
            .find(|row| row["id"] == id)
            .context("missing command ledger task")?;
        let (source, phase) = if receipt["kind"] == "focused-build" {
            ("Required", "proof-phase:seeded-required")
        } else {
            ("Impact", "proof-phase:initial-impact")
        };
        assert_eq!(task["source"], source);
        let phases = json_array_field(task, "consumers")?
            .iter()
            .filter_map(|consumer| consumer["id"].as_str())
            .filter(|id| id.starts_with("proof-phase:"))
            .collect::<Vec<_>>();
        assert_eq!(phases, [phase]);
    }
    let requests: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_requests.json"))?)?;
    assert_eq!(
        requests
            .iter()
            .filter(|request| request["required"] == true)
            .count(),
        3
    );
    for request in requests
        .iter()
        .filter(|request| request["required"] == true)
    {
        let id = json_str_field(request, "id")?;
        assert!(receipts[..3].iter().any(|receipt| {
            receipt["request_ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|value| value.as_str() == Some(id)))
        }));
    }
    let gate: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/gate_outcome.json"))?)?;
    assert!(
        receipts[..3]
            .iter()
            .all(
                |receipt| receipt["revision"]["digest"] == gate["revision"]["digest"]
                    && receipt["revision"]["digest"].is_string()
            )
    );
    assert_eq!(gate["planner_required_proofs"]["total"], 3);
    // Current main deliberately excludes head-only receipts from planner
    // accounting; this scheduling port does not change that policy.
    assert_eq!(gate["planner_required_proofs"]["proven"], 0);
    let portfolio: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/proof_portfolio.json"))?)?;
    assert!(json_array_field(&portfolio, "selected_task_ids")?.is_empty());
    assert!(
        json_array_field(&portfolio, "decisions")?
            .iter()
            .all(|decision| decision["status"] != "selected")
    );
    let scheduler: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/scheduler.json"))?)?;
    let phases = json_array_field(&scheduler, "phases")?;
    let required = phases
        .iter()
        .find(|phase| phase["stage"] == "seeded-required-broker")
        .ok_or_else(|| anyhow::anyhow!("required phase missing"))?;
    let impact = phases
        .iter()
        .find(|phase| phase["stage"] == "initial-diff-broker")
        .ok_or_else(|| anyhow::anyhow!("impact phase missing"))?;
    assert!(required_finishes_before_impact(required, impact)?);
    Ok(())
}

fn required_finishes_before_impact(
    required: &serde_json::Value,
    impact: &serde_json::Value,
) -> Result<bool> {
    let finished = required["finished_at_offset_ms"]
        .as_u64()
        .context("Required phase missing numeric finish")?;
    let started = impact["started_at_offset_ms"]
        .as_u64()
        .context("impact phase missing numeric start")?;
    Ok(finished <= started)
}

#[test]
fn required_phase_order_requires_two_present_numeric_offsets() -> Result<()> {
    use serde_json::json;
    let finish = json!({"finished_at_offset_ms": 10});
    let start = json!({"started_at_offset_ms": 10});
    assert!(required_finishes_before_impact(&finish, &start)?);
    assert!(!required_finishes_before_impact(
        &finish,
        &json!({"started_at_offset_ms": 9})
    )?);
    for bad in [
        json!({}),
        json!({"finished_at_offset_ms": "10", "started_at_offset_ms": "10"}),
    ] {
        assert!(required_finishes_before_impact(&bad, &start).is_err());
        assert!(required_finishes_before_impact(&finish, &bad).is_err());
    }
    Ok(())
}

#[test]
fn configured_bun_comparison_retains_its_owner_and_price_on_exact_diff_match() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let repo = root.join("repo");
    init_minimal_repo(&repo)?;
    write_file(&repo.join("test/a.test.ts"), "// file-level comparison\n")?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "add comparison"])?;
    let tools = root.join("tools");
    write_fake_bun(&tools)?;
    let path = prepend_to_path(&tools)?;
    for required in [false, true] {
        let config = root.join("config.toml");
        write_file(
            &config,
            &format!(
                r#"profile = "gh-runner-full"
[[proof.required]]
id = "configured-bun"
command = "bun test test/a.test.ts"
reason = "Compare the changed file"
cost = "focused-test"
timeout_sec = 30
required = {required}
"#
            ),
        )?;
        let out = root.join(required.to_string());
        run_with_env(
            root,
            env!("CARGO_BIN_EXE_ub-review"),
            &[
                "run",
                "--config",
                path_str(&config)?,
                "--root",
                path_str(&repo)?,
                "--base",
                "HEAD~1",
                "--head",
                "HEAD",
                "--out",
                path_str(&out)?,
                "--mode",
                "intelligent-ci",
                "--no-github-summary",
                "--model-mode",
                "off",
                "--tools",
                "cargo-allow",
            ],
            &[("PATH", path.as_str())],
        )?;
        let review = out.join("review");
        let receipts = read_json(&review.join("proof_receipts.json"))?;
        assert_eq!(receipts.as_array().context("proof receipts")?.len(), 1);
        let receipt = &receipts[0];
        assert_eq!(json_array_field(receipt, "request_ids")?.len(), 1);
        assert_eq!(receipt["commands"][0]["timeout_sec"], 30);
        let portfolio = read_json(&review.join("proof_portfolio.json"))?;
        for key in ["candidate_tasks", "decisions"] {
            let rows = json_array_field(&portfolio, key)?;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["request_ids"], receipt["request_ids"]);
            assert_eq!(rows[0]["estimated_cost_sec"], 60);
            assert_eq!(rows[0]["required"], required);
        }
        assert_eq!(portfolio["candidate_tasks"][0]["id"], receipt["id"]);
        assert_eq!(portfolio["decisions"][0]["task_id"], receipt["id"]);
        let ledger = read_json(&review.join("task_ledger_snapshot.json"))?;
        let task = format!("proof-command-{}-", json_str_field(receipt, "id")?);
        let commands = json_array_field(&ledger, "tasks")?
            .iter()
            .filter(|row| row["id"].as_str().is_some_and(|id| id.starts_with(&task)))
            .collect::<Vec<_>>();
        assert_eq!(commands.len(), 2);
        for command in commands {
            assert_eq!(
                command["source"],
                if required { "Required" } else { "Configured" }
            );
        }
    }
    Ok(())
}

#[test]
fn model_auto_run_overlaps_seeded_required_proof_with_model_lanes() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join("src"))?;
    write_file(
        &repo.join("Cargo.toml"),
        r#"[package]
name = "seeded-proof-overlap"
version = "0.1.0"
edition = "2024"

[lib]
path = "src/lib.rs"
"#,
    )?;
    write_file(&repo.join("src/lib.rs"), "pub fn value() -> u32 { 1 }\n")?;

    run(&repo, "git", &["init"])?;
    run(
        &repo,
        "git",
        &["config", "user.email", "ub-review@example.invalid"],
    )?;
    run(&repo, "git", &["config", "user.name", "UB Review Test"])?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "baseline"])?;

    write_file(&repo.join("src/lib.rs"), "pub fn value() -> u32 { 2 }\n")?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "change value"])?;

    let config = temp.path().join("ub-review.toml");
    write_file(
        &config,
        r#"review_profile = "bun-ub-v0"
profile = "gh-runner"

[repo]
kind = "rust"
ledger = ""
base = "HEAD~1"
head = "HEAD"

[[proof.required]]
id = "required-smoke"
languages = ["rust"]
diff_classes = ["source-general"]
command = "cargo test --locked required_proof_smoke"
reason = "Required Rust focused smoke for intelligent CI."
cost = "focused-test"
timeout_sec = 300
required = true
"#,
    )?;

    let fake_bin = temp.path().join("fake-bin");
    write_fake_cargo(&fake_bin)?;
    let path = prepend_to_path(&fake_bin)?;
    write_fake_tool_config(
        &fake_bin,
        "cargo",
        &[("sleep_ms", "700"), ("sleep_seconds", "1")],
    )?;
    let dummy_key = "dummy-minimax-key-for-seeded-proof-overlap";
    let (provider_url, provider) = spawn_fake_openai_provider_with_delay(2, 500)?;
    let out = temp.path().join("packet");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    run_with_env(
        temp.path(),
        bin,
        &[
            "run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--mode",
            "intelligent-ci",
            "--no-github-summary",
            "--model-mode",
            "auto",
            "--provider-policy",
            "minimax-only",
            "--minimax-provider-kind",
            "openai",
            "--lanes",
            "tests-red-green",
            "--model-concurrency",
            "1",
            "--max-model-calls",
            "1",
            "--model-timeout-sec",
            "10",
            "--tools",
            "cargo-allow",
        ],
        &[
            ("PATH", path.as_str()),
            ("UB_REVIEW_MINIMAX_API_KEY", dummy_key),
            ("UB_REVIEW_MINIMAX_API_URL", provider_url.as_str()),
        ],
    )?;
    let provider_requests = join_fake_provider(provider)?;
    assert_eq!(provider_requests.len(), 2);

    let proof_requests: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_requests.json"))?)?;
    assert_eq!(proof_requests.len(), 1);
    let request_id = json_str_field(&proof_requests[0], "id")?;

    let receipts: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_receipts.json"))?)?;
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0]["kind"], "focused-red-green");
    assert!(receipts[0]["requested_by"].as_array().is_some_and(|lanes| {
        lanes
            .iter()
            .any(|lane| lane.as_str() == Some("intelligent-ci-policy"))
    }));
    assert!(
        receipts[0]["request_ids"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(request_id)))
    );

    let metrics: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/metrics.json"))?)?;
    assert_eq!(metrics["models"]["model_lane_calls_attempted"], 1);
    assert!(
        metrics["run"]["investigation_proof_overlap_ms"]
            .as_u64()
            .is_some_and(|overlap| overlap > 0),
        "expected seeded required proof to overlap model lane execution"
    );
    assert!(
        metrics["run"]["local_proof_wall_ms"]
            .as_u64()
            .is_some_and(|wall| wall >= 1_000),
        "fake cargo proof should contribute local proof wall time"
    );

    let scheduler: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/scheduler.json"))?)?;
    let phases = scheduler["phases"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("scheduler phases missing"))?;
    let seeded_phase = phases
        .iter()
        .find(|phase| phase["loop_id"] == "proof" && phase["stage"] == "seeded-required-broker")
        .ok_or_else(|| anyhow::anyhow!("seeded proof phase missing"))?;
    let model_phase = phases
        .iter()
        .find(|phase| phase["loop_id"] == "model" && phase["stage"] == "primary")
        .ok_or_else(|| anyhow::anyhow!("primary model phase missing"))?;
    let seeded_started = seeded_phase["started_at_offset_ms"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("seeded proof phase missing start"))?;
    let seeded_finished = seeded_phase["finished_at_offset_ms"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("seeded proof phase missing finish"))?;
    let model_started = model_phase["started_at_offset_ms"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("model phase missing start"))?;
    let model_finished = model_phase["finished_at_offset_ms"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("model phase missing finish"))?;
    assert!(seeded_started <= model_finished);
    assert!(seeded_finished >= model_started);
    Ok(())
}

#[test]
fn model_auto_run_preserves_contentful_non_json_lane_output_as_degraded() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join("src"))?;
    write_file(
        &repo.join("Cargo.toml"),
        r#"[package]
name = "bun-rab-mini"
version = "0.1.0"
edition = "2024"

[lib]
path = "src/lib.rs"
"#,
    )?;
    write_file(
        &repo.join("src/lib.rs"),
        r#"pub fn active_len(len: usize) -> usize {
    len
}
"#,
    )?;

    run(&repo, "git", &["init"])?;
    run(
        &repo,
        "git",
        &["config", "user.email", "ub-review@example.invalid"],
    )?;
    run(&repo, "git", &["config", "user.name", "UB Review Test"])?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "baseline"])?;

    write_file(
        &repo.join("src/lib.rs"),
        r#"pub fn active_len(len: usize) -> usize {
    let ptr = &len as *const usize;
    unsafe { *ptr }
}
"#,
    )?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "touch rust behavior"])?;

    let raw_lane_content = "EncodedSlice route excerpt survived as text";
    let (provider_url, provider) = spawn_fake_openai_provider_with_contents(vec![
        fake_openai_lane_content(),
        raw_lane_content.to_owned(),
    ])?;
    let out = temp.path().join("packet");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    let bin = env!("CARGO_BIN_EXE_ub-review");
    let minimax_key_env = ["UB", "_REVIEW_MINIMAX_API_KEY"].concat();
    run_with_env(
        temp.path(),
        bin,
        &[
            "run",
            "--dry-run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--no-github-summary",
            "--model-mode",
            "auto",
            "--provider-policy",
            "minimax-only",
            "--minimax-provider-kind",
            "openai",
            "--lane-width",
            "6",
            "--model-concurrency",
            "1",
            "--max-model-calls",
            "1",
            "--max-inline-comments",
            "1",
            "--model-timeout-sec",
            "10",
        ],
        &[
            (minimax_key_env.as_str(), "dummy-minimax-key"),
            ("UB_REVIEW_MINIMAX_API_URL", provider_url.as_str()),
        ],
    )?;
    let provider_requests = join_fake_provider(provider)?;
    assert_eq!(provider_requests.len(), 2);

    let review: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/review.json"))?)?;
    let model_lanes = review["model_lanes"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("model_lanes missing"))?;
    let ub_lane = model_lanes
        .iter()
        .find(|lane| lane["lane"].as_str() == Some("ub"))
        .ok_or_else(|| anyhow::anyhow!("ub model lane missing"))?;
    assert_eq!(ub_lane["status"], "degraded");
    assert_eq!(
        ub_lane["reason"],
        "contentful lane output was preserved as degraded evidence"
    );
    assert_eq!(ub_lane["http_status"], 200);
    assert_eq!(ub_lane["response_shape"], "openai");
    // The degraded-but-contentful lane is not an evidence gap; the five
    // lanes skipped by the one-call budget are, and must be recorded as
    // missing model evidence rather than silently dropped.
    let model_evidence = review["missing_or_failed_model_evidence"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("missing_or_failed_model_evidence missing"))?;
    assert!(
        model_evidence
            .iter()
            .all(|issue| issue["lane"].as_str() != Some("ub")),
        "the degraded ub lane must not be a model evidence gap: {model_evidence:?}"
    );
    assert_eq!(
        model_evidence.len(),
        5,
        "budget-skipped lanes are missing model evidence: {model_evidence:?}"
    );
    assert!(
        model_evidence.iter().all(|issue| issue["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("model call budget"))),
        "every gap is the budget skip, not a failure: {model_evidence:?}"
    );
    assert!(
        review["observations"]
            .as_array()
            .is_some_and(|observations| observations.iter().any(|observation| {
                observation["lane"].as_str() == Some("ub")
                    && observation["kind"].as_str() == Some("missing-evidence")
                    && observation["dedupe_key"].as_str() == Some("lane-output-malformed-content")
                    && observation["claim"]
                        .as_str()
                        .is_some_and(|claim| claim.contains(raw_lane_content))
                    && observation["evidence"].as_array().is_some_and(|evidence| {
                        evidence.iter().any(|item| {
                            item.as_str().is_some_and(|text| {
                                let normalized = text.replace('\\', "/");
                                normalized.contains("Raw content artifact:")
                                    && normalized.contains("review/model/ub/content.json")
                            })
                        })
                    })
            }))
    );

    let lane_content = fs::read_to_string(out.join("review/model/ub/content.json"))?;
    assert_eq!(lane_content, raw_lane_content);

    let metrics: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("review/metrics.json"))?)?;
    assert_eq!(metrics["models"]["model_lane_status_counts"]["degraded"], 1);
    assert_eq!(metrics["models"]["model_lane_calls_attempted"], 1);
    // Five lanes were budget-skipped by --max-model-calls 1; each is missing
    // model evidence in the metrics, matching review.json above.
    assert_eq!(metrics["missing_or_failed_model_evidence"], 5);
    assert!(!out.join("review/github-review.json").exists());
    assert!(out.join("review/github-review-skip.json").exists());
    let pr_body = fs::read_to_string(out.join("review/review.md"))?;
    assert!(!pr_body.contains(raw_lane_content));
    assert!(
        !pr_body.contains("No blocking finding") && !pr_body.contains("refuter path"),
        "A degraded lane receipt cannot establish a gate verdict or a refutation:\n{pr_body}"
    );
    assert!(pr_body.contains("no actionable inline or summary-only findings"));
    assert!(pr_body.contains("review/gate_outcome.json"));
    assert!(pr_body.contains("Refuted observations in the review compiler input: `0`"));
    Ok(())
}

#[test]
fn post_receipt_marks_semantically_invalid_review_json_invalid() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let review_json = temp.path().join("github-review.json");
    let out = temp.path().join("post");
    let token = "redacted";
    fs::write(
        &review_json,
        serde_json::to_vec_pretty(&serde_json::json!({
            "event": "APPROVE",
            "body": "Review body",
            "comments": []
        }))?,
    )?;

    run(
        temp.path(),
        env!("CARGO_BIN_EXE_ub-review"),
        &[
            "post",
            "--review-json",
            path_str(&review_json)?,
            "--out",
            path_str(&out)?,
            "--repo",
            "EffortlessMetrics/ub-review",
            "--pull-number",
            "1",
            "--github-token",
            token,
        ],
    )?;

    let post_error_path = out.join("post-error.json");
    assert!(post_error_path.exists());
    let post_error_text = fs::read_to_string(post_error_path)?;
    let post_error: serde_json::Value = serde_json::from_str(&post_error_text)?;
    assert_eq!(post_error["status"], "failed");
    assert_eq!(post_error["error_kind"], "invalid_review_payload");
    assert_eq!(post_error["failure_stage"], "payload_validation");
    assert_eq!(post_error["review_json_exists"], true);
    assert_eq!(post_error["review_json_valid"], false);
    assert_eq!(post_error["review_event"], "APPROVE");
    assert_eq!(post_error["review_comment_count"], 0);
    assert_eq!(post_error["repo_valid"], true);
    assert_eq!(post_error["pull_number"], 1);
    assert_eq!(post_error["token_present"], true);
    assert_eq!(post_error["would_post"], false);
    assert_eq!(post_error["payload_written"], false);
    assert!(
        post_error["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("github review event must be COMMENT"))
    );
    assert!(!post_error_text.contains(token));
    assert!(!post_error_text.contains("Authorization"));
    assert!(!post_error_text.contains("Bearer"));
    Ok(())
}

#[test]
fn post_receipt_rejects_boilerplate_review_body_before_payload_write() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let review_json = temp.path().join("github-review.json");
    let out = temp.path().join("post");
    let token = "redacted";
    fs::write(
        &review_json,
        serde_json::to_vec_pretty(&serde_json::json!({
            "event": "COMMENT",
            "body": "## Decision\n\n- Needs proof.\n\n## model lanes\n\n- Lane: `ub`\n  Provider: `minimax`\n  Model: `MiniMax-M3`\n  Status: `ok` - completed",
            "comments": []
        }))?,
    )?;

    run(
        temp.path(),
        env!("CARGO_BIN_EXE_ub-review"),
        &[
            "post",
            "--review-json",
            path_str(&review_json)?,
            "--out",
            path_str(&out)?,
            "--repo",
            "EffortlessMetrics/ub-review",
            "--pull-number",
            "1",
            "--github-token",
            token,
        ],
    )?;

    let post_error_path = out.join("post-error.json");
    assert!(post_error_path.exists());
    let post_error_text = fs::read_to_string(post_error_path)?;
    let post_error: serde_json::Value = serde_json::from_str(&post_error_text)?;
    assert_eq!(post_error["status"], "failed");
    assert_eq!(post_error["error_kind"], "invalid_review_payload");
    assert_eq!(post_error["failure_stage"], "payload_validation");
    assert_eq!(post_error["would_post"], false);
    assert_eq!(post_error["payload_written"], false);
    assert!(
        post_error["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("successful lane table"))
    );
    assert!(!post_error_text.contains(token));
    Ok(())
}

#[test]
fn post_receipt_rejects_off_diff_inline_comment_before_payload_write() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let review_json = temp.path().join("github-review.json");
    let diff_patch = temp.path().join("input/diff.patch");
    let out = temp.path().join("post");
    let token = "redacted";
    write_file(
        &diff_patch,
        "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@
 pub fn active_len(len: usize) -> usize {
+    let ptr = &len as *const usize;
     len
 }
",
    )?;
    fs::write(
        &review_json,
        serde_json::to_vec_pretty(&serde_json::json!({
            "event": "COMMENT",
            "body": "Review body",
            "comments": [
                {
                    "path": "src/lib.rs",
                    "line": 99,
                    "side": "RIGHT",
                    "body": "[tests] This test reaches the helper but not the boundary."
                }
            ]
        }))?,
    )?;

    run(
        temp.path(),
        env!("CARGO_BIN_EXE_ub-review"),
        &[
            "post",
            "--review-json",
            path_str(&review_json)?,
            "--diff-patch",
            path_str(&diff_patch)?,
            "--out",
            path_str(&out)?,
            "--repo",
            "EffortlessMetrics/ub-review",
            "--pull-number",
            "1",
            "--github-token",
            token,
        ],
    )?;

    let post_error_path = out.join("post-error.json");
    assert!(post_error_path.exists());
    assert!(!out.join("github-review-post-payload.json").exists());
    let post_error_text = fs::read_to_string(post_error_path)?;
    let post_error: serde_json::Value = serde_json::from_str(&post_error_text)?;
    assert_eq!(post_error["status"], "failed");
    assert_eq!(post_error["error_kind"], "invalid_review_payload");
    assert_eq!(post_error["failure_stage"], "payload_validation");
    assert_eq!(post_error["review_json_exists"], true);
    assert_eq!(post_error["review_json_valid"], false);
    assert_eq!(post_error["review_event"], "COMMENT");
    assert_eq!(post_error["review_comment_count"], 1);
    assert_eq!(post_error["repo_valid"], true);
    assert_eq!(post_error["pull_number"], 1);
    assert_eq!(post_error["token_present"], true);
    assert_eq!(post_error["would_post"], false);
    assert_eq!(post_error["payload_written"], false);
    assert_eq!(post_error["diff_patch_exists"], true);
    assert_eq!(post_error["diff_patch_valid"], true);
    assert_eq!(post_error["off_diff_comment_count"], 1);
    assert!(
        post_error["diff_line_count"]
            .as_u64()
            .is_some_and(|count| count > 0)
    );
    assert!(
        post_error["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("not a valid RIGHT-side diff line"))
    );
    assert!(
        post_error["diff_patch"]
            .as_str()
            .is_some_and(|path| path.ends_with("diff.patch"))
    );
    assert!(!post_error_text.contains(token));
    assert!(!post_error_text.contains("Authorization"));
    assert!(!post_error_text.contains("Bearer"));
    Ok(())
}

#[test]
fn post_receipt_writes_success_receipt_with_fake_github_api() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let review_json = temp.path().join("github-review.json");
    let out = temp.path().join("post");
    let token = "redacted";
    fs::write(
        &review_json,
        serde_json::to_vec_pretty(&serde_json::json!({
            "event": "COMMENT",
            "body": "## Test proof\n\n- Added bad-free tests pass on HEAD and fail on base+tests.",
            "comments": []
        }))?,
    )?;
    let (github_api_url, handle) = spawn_fake_github_api()?;

    run(
        temp.path(),
        env!("CARGO_BIN_EXE_ub-review"),
        &[
            "post",
            "--review-json",
            path_str(&review_json)?,
            "--out",
            path_str(&out)?,
            "--repo",
            "EffortlessMetrics/ub-review",
            "--pull-number",
            "123",
            "--github-token",
            token,
            "--github-api-url",
            &github_api_url,
        ],
    )?;

    let requests = join_fake_provider(handle)?;
    assert_eq!(requests.len(), 5);
    let request_text = &requests[4];
    assert!(request_text.starts_with(
        "POST /repos/EffortlessMetrics/ub-review/pulls/123/reviews/987/events HTTP/1.1"
    ));
    assert!(request_text.contains("Authorization: Bearer redacted"));
    assert!(request_text.contains("\"event\": \"COMMENT\""));
    assert!(request_text.contains("\"body\": \"## Test proof"));
    assert!(requests[0].starts_with("GET /repos/EffortlessMetrics/ub-review/pulls/123 "));
    assert!(!requests[1].contains("\"event\": \"PENDING\""));
    assert!(
        requests[2]
            .starts_with("GET /repos/EffortlessMetrics/ub-review/pulls/123/reviews/987/comments")
    );
    assert!(requests[3].starts_with("GET /repos/EffortlessMetrics/ub-review/pulls/123 "));

    let post_result_path = out.join("post-result.json");
    assert!(post_result_path.exists());
    assert!(!out.join("post-error.json").exists());
    assert!(out.join("github-review-post-payload.json").exists());
    assert!(out.join("post-stdout.json").exists());
    assert!(out.join("post-stderr.txt").exists());

    let post_result_text = fs::read_to_string(&post_result_path)?;
    let post_result: serde_json::Value = serde_json::from_str(&post_result_text)?;
    assert_eq!(post_result["schema_version"], 1);
    assert_eq!(post_result["status"], "ok");
    assert_eq!(post_result["repo"], "EffortlessMetrics/ub-review");
    assert_eq!(post_result["repo_valid"], true);
    assert_eq!(post_result["pull_number"], 123);
    assert_eq!(post_result["comments"], 0);
    assert_eq!(post_result["review_json_exists"], true);
    assert_eq!(post_result["review_json_valid"], true);
    assert_eq!(post_result["review_event"], "COMMENT");
    assert_eq!(post_result["review_comment_count"], 0);
    assert_eq!(post_result["diff_patch_exists"], false);
    assert_eq!(post_result["http_status"], 200);
    assert_eq!(post_result["token_present"], true);
    assert_eq!(post_result["payload_written"], true);
    assert_eq!(post_result["post_stdout_written"], true);
    assert_eq!(post_result["post_stderr_written"], true);
    assert_eq!(post_result["response"]["id"], 987);
    assert_eq!(
        post_result["response"]["delivery_confirmation"]["kind"],
        "submitted_review"
    );
    assert_eq!(
        post_result["response"]["delivery_confirmation"]["exact_head_sha"],
        "test-head"
    );
    assert_eq!(post_result["response"]["state"], "COMMENTED");

    for path in [
        post_result_path,
        out.join("github-review-post-payload.json"),
        out.join("post-stdout.json"),
        out.join("post-stderr.txt"),
    ] {
        let text = fs::read_to_string(path)?;
        assert!(!text.contains(token));
        assert!(!text.contains("Authorization"));
        assert!(!text.contains("Bearer"));
    }
    Ok(())
}

#[test]
fn post_payload_renders_suggestion_blocks_for_github_api() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let review_json = temp.path().join("github-review.json");
    let diff_patch = temp.path().join("diff.patch");
    let out = temp.path().join("post");
    let token = "redacted";
    fs::write(
        &diff_patch,
        "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@
 pub fn active_len(len: usize) -> usize {
+    let header = unsafe { ptr.cast::<Header>().read() };
     len
}
",
    )
    .with_context(|| format!("write {}", diff_patch.display()))?;
    fs::write(
        &review_json,
        serde_json::to_vec_pretty(&serde_json::json!({
            "event": "COMMENT",
            "body": "## Verification questions\n\n- Confirm the unsafe guard proof.",
            "comments": [
                {
                    "path": "src/lib.rs",
                    "line": 2,
                    "side": "RIGHT",
                    "body": "[ub] Guard evidence is missing.",
                    "suggestion": "    let header = guarded_header_read(ptr)?;"
                }
            ]
        }))?,
    )
    .with_context(|| format!("write {}", review_json.display()))?;
    fs::write(
        temp.path().join("claim_graph.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": "ub-review.claim_graph.v1",
            "head_sha": "test-head",
            "topics": [{
                "claim_id": "claim-inline-1",
                "head_sha": "test-head",
                "path": "src/lib.rs",
                "anchor": 2,
                "planned_action": "inline"
            }]
        }))?,
    )?;
    let (github_api_url, handle) = spawn_fake_github_api_with_inline_comment(true)?;

    run(
        temp.path(),
        env!("CARGO_BIN_EXE_ub-review"),
        &[
            "post",
            "--review-json",
            path_str(&review_json)?,
            "--diff-patch",
            path_str(&diff_patch)?,
            "--out",
            path_str(&out)?,
            "--repo",
            "EffortlessMetrics/ub-review",
            "--pull-number",
            "123",
            "--github-token",
            token,
            "--github-api-url",
            &github_api_url,
        ],
    )?;

    let requests = join_fake_provider(handle)?;
    assert_eq!(requests.len(), 5);
    let request_text = &requests[1];
    assert!(
        request_text.contains("```suggestion\\n    let header = guarded_header_read(ptr)?;\\n```")
    );
    assert!(
        !request_text.contains("\"suggestion\""),
        "GitHub API payload must not contain internal suggestion field: {request_text}"
    );

    let post_payload_text = fs::read_to_string(out.join("github-review-post-payload.json"))?;
    assert!(
        post_payload_text
            .contains("```suggestion\\n    let header = guarded_header_read(ptr)?;\\n```")
    );
    assert!(
        !post_payload_text.contains("\"suggestion\""),
        "post payload artifact must not leak internal suggestion field: {post_payload_text}"
    );
    let post_result: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(out.join("post-result.json"))?)?;
    assert_eq!(post_result["status"], "ok");
    assert_eq!(post_result["comments"], 1);
    Ok(())
}

#[test]
fn post_failure_attempts_cleanup_and_receipts_cleanup_success() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let review_json = temp.path().join("github-review.json");
    let out = temp.path().join("post");
    fs::write(
        &review_json,
        serde_json::to_vec_pretty(&serde_json::json!({
            "event": "COMMENT",
            "body": "## Test proof\n\n- Submit failure must clean up the pending review.",
            "comments": []
        }))?,
    )?;
    let (github_api_url, handle) = spawn_fake_github_api_submit_failure(true)?;
    let stderr = run_expect_failure(
        temp.path(),
        env!("CARGO_BIN_EXE_ub-review"),
        &[
            "post",
            "--review-json",
            path_str(&review_json)?,
            "--out",
            path_str(&out)?,
            "--repo",
            "EffortlessMetrics/ub-review",
            "--pull-number",
            "123",
            "--github-token",
            "redacted",
            "--github-api-url",
            &github_api_url,
            "--fail-on-post-error",
        ],
    )?;
    let requests = join_fake_provider(handle)?;
    assert!(
        requests[4]
            .starts_with("POST /repos/EffortlessMetrics/ub-review/pulls/123/reviews/987/events")
    );
    assert!(
        requests[5].starts_with("DELETE /repos/EffortlessMetrics/ub-review/pulls/123/reviews/987")
    );
    assert!(stderr.contains("pending-review delivery transaction"));
    let transaction: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("delivery-transaction.json"))?)?;
    assert_eq!(
        transaction["state"], "cleaned_up",
        "transaction={transaction}"
    );
    assert_eq!(transaction["cleanup"]["status"], "succeeded");
    assert!(transaction["failure"]["reason"].as_str().is_some());
    assert!(!out.join("delivery-reconciliation.json").exists());
    assert!(!out.join("delivery-receipts.json").exists());
    Ok(())
}

#[test]
fn post_failure_receipts_cleanup_failure() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let review_json = temp.path().join("github-review.json");
    let out = temp.path().join("post");
    fs::write(
        &review_json,
        serde_json::to_vec_pretty(&serde_json::json!({
            "event": "COMMENT",
            "body": "## Test proof\n\n- Cleanup failure remains explicit.",
            "comments": []
        }))?,
    )?;
    let (github_api_url, handle) = spawn_fake_github_api_submit_failure(false)?;
    let stderr = run_expect_failure(
        temp.path(),
        env!("CARGO_BIN_EXE_ub-review"),
        &[
            "post",
            "--review-json",
            path_str(&review_json)?,
            "--out",
            path_str(&out)?,
            "--repo",
            "EffortlessMetrics/ub-review",
            "--pull-number",
            "123",
            "--github-token",
            "redacted",
            "--github-api-url",
            &github_api_url,
            "--fail-on-post-error",
        ],
    )?;
    let requests = join_fake_provider(handle)?;
    assert!(
        requests[5].starts_with("DELETE /repos/EffortlessMetrics/ub-review/pulls/123/reviews/987")
    );
    let transaction: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("delivery-transaction.json"))?)?;
    assert_eq!(transaction["state"], "failed");
    assert_eq!(transaction["cleanup"]["status"], "failed");
    assert!(transaction["cleanup"]["reason"].as_str().is_some());
    assert!(stderr.contains("pending-review delivery transaction"));
    assert!(!out.join("delivery-reconciliation.json").exists());
    assert!(!out.join("delivery-receipts.json").exists());
    Ok(())
}

#[test]
fn gate_check_exit_codes_follow_fail_on_gate_resolution() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    let pass = temp.path().join("gate-pass.json");
    write_file(
        &pass,
        r#"{"schema":"ub-review.gate_outcome.v1","conclusion":"pass","reasons":[]}"#,
    )?;
    let fail = temp.path().join("gate-fail.json");
    write_file(
        &fail,
        r#"{
  "schema": "ub-review.gate_outcome.v1",
  "conclusion": "fail",
  "reasons": [
    {"kind": "required-proof", "id": "cargo-check", "detail": "exit 101", "receipt": "review/proof_receipts.json#x"},
    {"kind": "tool-gate", "id": "ripr", "detail": "threshold exceeded", "receipt": "review/tool-gate-outcomes.json#ripr"}
  ]
}"#,
    )?;
    let inconclusive = temp.path().join("gate-inconclusive.json");
    write_file(
        &inconclusive,
        r#"{
  "schema": "ub-review.gate_outcome.v1",
  "conclusion": "inconclusive",
  "reasons": [
    {"kind": "required-sensor", "id": "runner", "detail": "runner unavailable", "receipt": "review/sensors/status.json"}
  ]
}"#,
    )?;
    let missing = temp.path().join("absent/gate_outcome.json");

    // Exit 0: passing outcome under enforcement.
    run(
        temp.path(),
        bin,
        &[
            "gate-check",
            "--gate-outcome",
            path_str(&pass)?,
            "--fail-on-gate",
            "true",
            "--mode",
            "review-byok",
        ],
    )?;
    // Exit 0: failing outcome with enforcement off (explicit and auto).
    run(
        temp.path(),
        bin,
        &[
            "gate-check",
            "--gate-outcome",
            path_str(&fail)?,
            "--fail-on-gate",
            "false",
            "--mode",
            "intelligent-ci",
        ],
    )?;
    run(
        temp.path(),
        bin,
        &[
            "gate-check",
            "--gate-outcome",
            path_str(&fail)?,
            "--fail-on-gate",
            "auto",
            "--mode",
            "review-byok",
        ],
    )?;
    run(
        temp.path(),
        bin,
        &[
            "gate-check",
            "--gate-outcome",
            path_str(&missing)?,
            "--fail-on-gate",
            "auto",
            "--mode",
            "review-byok",
        ],
    )?;
    // Non-zero: failing outcome with enforcement on names reason ids + path.
    let enforced = run_expect_failure(
        temp.path(),
        bin,
        &[
            "gate-check",
            "--gate-outcome",
            path_str(&fail)?,
            "--fail-on-gate",
            "true",
            "--mode",
            "review-byok",
        ],
    )?;
    assert!(
        enforced.contains("cargo-check, ripr"),
        "gate-check output must list blocking reason ids: {enforced}"
    );
    assert!(
        enforced.contains("gate-fail.json"),
        "gate-check output must name the artifact path: {enforced}"
    );
    // Non-zero: auto resolves to enforcement for intelligent-ci.
    run_expect_failure(
        temp.path(),
        bin,
        &[
            "gate-check",
            "--gate-outcome",
            path_str(&fail)?,
            "--fail-on-gate",
            "auto",
            "--mode",
            "intelligent-ci",
        ],
    )?;
    let inconclusive_enforced = run_expect_failure(
        temp.path(),
        bin,
        &[
            "gate-check",
            "--gate-outcome",
            path_str(&inconclusive)?,
            "--fail-on-gate",
            "true",
            "--mode",
            "review-byok",
        ],
    )?;
    assert!(
        inconclusive_enforced.contains("required evidence unavailable")
            && inconclusive_enforced.contains("gate-inconclusive.json"),
        "inconclusive enforcement must name unavailable evidence and its receipt: {inconclusive_enforced}"
    );
    run(
        temp.path(),
        bin,
        &[
            "gate-check",
            "--gate-outcome",
            path_str(&inconclusive)?,
            "--fail-on-gate",
            "false",
            "--mode",
            "intelligent-ci",
        ],
    )?;
    // Non-zero: enforcement on with a missing artifact is a hard error.
    let missing_enforced = run_expect_failure(
        temp.path(),
        bin,
        &[
            "gate-check",
            "--gate-outcome",
            path_str(&missing)?,
            "--fail-on-gate",
            "true",
            "--mode",
            "review-byok",
        ],
    )?;
    assert!(
        missing_enforced.contains("is missing"),
        "{missing_enforced}"
    );
    // Non-zero: enforcement fails closed on any conclusion that is not
    // exactly `pass`, `fail`, or `inconclusive` (missing key, null, casing drift, other
    // strings), naming the unexpected value and the artifact path.
    let weird = temp.path().join("gate-weird.json");
    for conclusion_json in [r#""error""#, r#""Fail""#, "null"] {
        write_file(
            &weird,
            &format!(
                r#"{{"schema":"ub-review.gate_outcome.v1","conclusion":{conclusion_json},"reasons":[]}}"#
            ),
        )?;
        let failed_closed = run_expect_failure(
            temp.path(),
            bin,
            &[
                "gate-check",
                "--gate-outcome",
                path_str(&weird)?,
                "--fail-on-gate",
                "true",
                "--mode",
                "review-byok",
            ],
        )?;
        assert!(
            failed_closed.contains("unrecognized conclusion"),
            "conclusion {conclusion_json}: {failed_closed}"
        );
        assert!(
            failed_closed.contains("gate-weird.json"),
            "conclusion {conclusion_json}: {failed_closed}"
        );
        // Exit 0: enforcement off tolerates the same artifact.
        run(
            temp.path(),
            bin,
            &[
                "gate-check",
                "--gate-outcome",
                path_str(&weird)?,
                "--fail-on-gate",
                "false",
                "--mode",
                "intelligent-ci",
            ],
        )?;
    }
    // Non-zero: a schema mismatch fails closed under enforcement even when
    // the conclusion claims `pass`.
    let wrong_schema = temp.path().join("gate-wrong-schema.json");
    write_file(
        &wrong_schema,
        r#"{"schema":"ub-review.gate_outcome.v2","conclusion":"pass","reasons":[]}"#,
    )?;
    let schema_enforced = run_expect_failure(
        temp.path(),
        bin,
        &[
            "gate-check",
            "--gate-outcome",
            path_str(&wrong_schema)?,
            "--fail-on-gate",
            "true",
            "--mode",
            "review-byok",
        ],
    )?;
    assert!(
        schema_enforced.contains("ub-review.gate_outcome.v2"),
        "{schema_enforced}"
    );
    // Exit 0: the schema drift is informational with enforcement off.
    run(
        temp.path(),
        bin,
        &[
            "gate-check",
            "--gate-outcome",
            path_str(&wrong_schema)?,
            "--fail-on-gate",
            "false",
            "--mode",
            "intelligent-ci",
        ],
    )?;
    // Non-zero: clap rejects unknown fail-on-gate values, replacing the old
    // bash `*)` case.
    run_expect_failure(
        temp.path(),
        bin,
        &[
            "gate-check",
            "--gate-outcome",
            path_str(&pass)?,
            "--fail-on-gate",
            "sometimes",
            "--mode",
            "review-byok",
        ],
    )?;
    Ok(())
}

/// Driver for `isolated_command_scrubs_ambient_profile_env_from_child_runs`.
/// Runs only when re-invoked by that test with `UB_SCRUB_*` coordinates; it
/// spawns `ub-review plan --write` through the scrubbing `isolated_command`
/// helper while ambient `UB_REVIEW_*` variables are present in this process.
#[test]
#[ignore = "driver: invoked as a subprocess by the env-scrub test"]
fn env_scrub_driver_invokes_isolated_plan() -> Result<()> {
    let (Ok(repo), Ok(out)) = (
        std::env::var("UB_SCRUB_REPO"),
        std::env::var("UB_SCRUB_OUT"),
    ) else {
        return Ok(());
    };
    let repo = Path::new(&repo);
    let bin = env!("CARGO_BIN_EXE_ub-review");
    run(
        repo,
        bin,
        &[
            "plan",
            "--write",
            "--root",
            path_str(repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            &out,
        ],
    )
}

#[test]
fn isolated_command_scrubs_ambient_profile_env_from_child_runs() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_minimal_repo(&repo)?;
    let out = temp.path().join("packet");
    // Re-invoke this test binary so the gh-runner-full overrides live in the
    // *parent* process environment around an isolated_command-spawned run,
    // exactly like the dogfood gate's GitHub Actions step exports them.
    let driver = std::env::current_exe()?;
    let output = Command::new(&driver)
        .arg("env_scrub_driver_invokes_isolated_plan")
        .arg("--exact")
        .arg("--ignored")
        .arg("--nocapture")
        .env("UB_REVIEW_PROFILE", "gh-runner-full")
        .env("UB_REVIEW_RUNTIME_PROFILE", "gh-runner-full")
        .env("GITHUB_ACTIONS", "true")
        .env("RUNNER_ENVIRONMENT", "github-hosted")
        .env("UB_SCRUB_REPO", &repo)
        .env("UB_SCRUB_OUT", &out)
        .fixture_output()?;
    assert!(
        output.status.success(),
        "scrub driver failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let resolved_profile: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("resolved-profile.json"))?)?;
    // Pin the invariant, not the symptom: ambient UB_REVIEW_* overrides in
    // the parent environment must never leak into isolated_command children,
    // so the child resolves gh-runner defaults rather than gh-runner-full.
    assert_eq!(
        resolved_profile["selected_profile"], "gh-runner",
        "ambient UB_REVIEW_PROFILE leaked into an isolated_command child"
    );
    assert_eq!(
        resolved_profile["selected_runtime_profile"], "gh-runner",
        "ambient UB_REVIEW_RUNTIME_PROFILE leaked into an isolated_command child"
    );
    let box_state: serde_json::Value =
        serde_json::from_slice(&fs::read(out.join("box-state.json"))?)?;
    assert_eq!(
        box_state["github_actions"], false,
        "ambient GITHUB_ACTIONS leaked into an isolated_command child"
    );
    Ok(())
}

#[test]
fn synchronize_pass_honors_profile_post_review_on_policy() -> Result<()> {
    let _cli_subprocess_guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    fs::create_dir_all(&repo)?;
    init_minimal_repo(&repo)?;
    let bin = env!("CARGO_BIN_EXE_ub-review");

    // Two-pass consumer default: synchronize is not in [gate].post_review_on,
    // so a posting=review synchronize pass must skip with a receipt naming
    // the pass policy instead of a reviewer-value sentence.
    let two_pass_out = temp.path().join("two-pass");
    let bun_config = Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles/bun-ub-v0.toml");
    run(
        temp.path(),
        bin,
        &[
            "run",
            "--dry-run",
            "--config",
            path_str(&bun_config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&two_pass_out)?,
            "--run-pass",
            "synchronize",
            "--posting",
            "review",
            "--model-mode",
            "off",
            "--no-github-summary",
        ],
    )?;
    assert!(!two_pass_out.join("review/github-review.json").exists());
    let skip: serde_json::Value = serde_json::from_slice(&fs::read(
        two_pass_out.join("review/github-review-skip.json"),
    )?)?;
    assert_eq!(skip["status"], "skipped");
    assert_eq!(skip["review_payload_status"], "skipped_pass_policy");
    assert_eq!(skip["run_pass"], "synchronize");
    let reason = skip["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("pass `synchronize` is not in [gate].post_review_on"),
        "skip reason should name the pass policy: {reason}"
    );

    // The repo's own gate policy keeps synchronize gate-only: the gate still
    // runs on every head SHA, but a posting=review synchronize pass must skip
    // with the pass-policy receipt, exactly like the consumer default.
    let self_pass_out = temp.path().join("self-pass");
    let self_config = Path::new(env!("CARGO_MANIFEST_DIR")).join(".ub-review.toml");
    run(
        temp.path(),
        bin,
        &[
            "run",
            "--dry-run",
            "--config",
            path_str(&self_config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&self_pass_out)?,
            "--run-pass",
            "synchronize",
            "--posting",
            "review",
            "--model-mode",
            "off",
            "--no-github-summary",
        ],
    )?;
    let self_skip: serde_json::Value = serde_json::from_slice(&fs::read(
        self_pass_out.join("review/github-review-skip.json"),
    )?)?;
    assert_eq!(self_skip["run_pass"], "synchronize");
    assert_eq!(
        self_skip["review_payload_status"], "skipped_pass_policy",
        "repo gate policy keeps synchronize gate-only"
    );

    // A policy that lists synchronize must still be admitted by the pass
    // gate; this dry run has no reviewer-value content, so the only
    // acceptable skip is the empty-smoke one - never the pass policy.
    let every_pass_out = temp.path().join("every-pass");
    let every_pass_config = temp.path().join("every-pass.toml");
    fs::write(
        &every_pass_config,
        r#"[gate]
post_review_on = ["opened", "reopened", "ready_for_review", "synchronize"]
"#,
    )?;
    run(
        temp.path(),
        bin,
        &[
            "run",
            "--dry-run",
            "--config",
            path_str(&every_pass_config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&every_pass_out)?,
            "--run-pass",
            "synchronize",
            "--posting",
            "review",
            "--model-mode",
            "off",
            "--no-github-summary",
        ],
    )?;
    let every_pass_skip: serde_json::Value = serde_json::from_slice(&fs::read(
        every_pass_out.join("review/github-review-skip.json"),
    )?)?;
    assert_eq!(every_pass_skip["run_pass"], "synchronize");
    assert_ne!(
        every_pass_skip["review_payload_status"], "skipped_pass_policy",
        "a policy listing synchronize in [gate].post_review_on must admit the pass"
    );
    let every_pass_reason = every_pass_skip["reason"].as_str().unwrap_or_default();
    assert!(
        !every_pass_reason.contains("[gate].post_review_on"),
        "admitted pass must not skip for pass policy: {every_pass_reason}"
    );
    Ok(())
}

fn init_minimal_repo(repo: &Path) -> Result<()> {
    write_file(
        &repo.join("src/lib.rs"),
        "pub fn answer() -> usize {\n    41\n}\n",
    )?;
    run(repo, "git", &["init"])?;
    run(
        repo,
        "git",
        &["config", "user.email", "ub-review@example.invalid"],
    )?;
    run(repo, "git", &["config", "user.name", "UB Review Test"])?;
    run(repo, "git", &["add", "."])?;
    run(repo, "git", &["commit", "-m", "baseline"])?;
    write_file(
        &repo.join("src/lib.rs"),
        "pub fn answer() -> usize {\n    42\n}\n",
    )?;
    run(repo, "git", &["add", "."])?;
    run(repo, "git", &["commit", "-m", "change"])?;
    Ok(())
}

fn write_file(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)?;
    Ok(())
}

fn write_bad_init_audit_ci_fixture(dir: &Path) {
    let created = fs::create_dir_all(dir);
    assert!(
        created.is_ok(),
        "bad audit fixture directory should be writable: {created:?}"
    );
    let written = fs::write(
        dir.join("inventory.json"),
        "{ \"schema\": \"wrong.schema\", \"jobs\": [] }\n",
    );
    assert!(
        written.is_ok(),
        "bad audit fixture inventory receipt should be writable: {written:?}"
    );
}

fn write_fake_bun(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(windows)]
    {
        let cache_dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("target/ub-review-test-fake-bun");
        let source = cache_dir.join("fake_bun.rs");
        let cached_exe = cache_dir.join("bun.exe");
        let needs_compile = !cached_exe.exists()
            || fs::read_to_string(&source).unwrap_or_default() != FAKE_BUN_SOURCE;
        if needs_compile {
            fs::create_dir_all(&cache_dir)?;
            write_file(&source, FAKE_BUN_SOURCE)?;
            run(
                &cache_dir,
                "rustc",
                &[path_str(&source)?, "-o", path_str(&cached_exe)?],
            )?;
        }
        fs::copy(cached_exe, dir.join("bun.exe"))?;
    }
    #[cfg(not(windows))]
    {
        #[cfg(not(unix))]
        use write_file as write_executable_fixture;
        let script = dir.join("bun");
        write_executable_fixture(
            &script,
            r#"#!/bin/sh
echo "fake bun $*"
config="$(dirname "$0")/fake-bun-config.txt"
if [ -f "$config" ]; then
  sleep_seconds=$(sed -n 's/^sleep_seconds=//p' "$config" | head -n 1)
  if [ -n "$sleep_seconds" ]; then
    sleep "$sleep_seconds"
  fi
fi
if [ -f .git ] && grep -q base-plus-tests .git; then
  echo "base failure" >&2
  exit 1
fi
case "$PWD" in
  *base-plus-tests*)
    echo "base failure" >&2
    exit 1
    ;;
esac
exit 0
"#,
        )?;
    }
    Ok(())
}

/// Stub tools take their operational controls (invocation log path, proof
/// timing sleeps) from a config file beside the stub binary instead of the
/// process environment. Proof children run under the #1062 deny-by-default
/// environment allowlist, so ambient fixture variables no longer reach them
/// and must not: only documented non-secret entries cross that boundary.
fn write_fake_tool_config(dir: &Path, tool: &str, entries: &[(&str, &str)]) -> Result<()> {
    let mut body = String::new();
    for (key, value) in entries {
        body.push_str(key);
        body.push('=');
        body.push_str(value);
        body.push('\n');
    }
    write_file(&dir.join(format!("fake-{tool}-config.txt")), &body)
}

fn write_fake_cargo(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(windows)]
    {
        let cache_dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("target/ub-review-test-fake-cargo");
        let source = cache_dir.join("fake_cargo.rs");
        let cached_exe = cache_dir.join("cargo.exe");
        let needs_compile = !cached_exe.exists()
            || fs::read_to_string(&source).unwrap_or_default() != FAKE_CARGO_SOURCE;
        if needs_compile {
            fs::create_dir_all(&cache_dir)?;
            write_file(&source, FAKE_CARGO_SOURCE)?;
            run(
                &cache_dir,
                "rustc",
                &[path_str(&source)?, "-o", path_str(&cached_exe)?],
            )?;
        }
        fs::copy(cached_exe, dir.join("cargo.exe"))?;
    }
    #[cfg(not(windows))]
    {
        #[cfg(not(unix))]
        use write_file as write_executable_fixture;
        let script = dir.join("cargo");
        write_executable_fixture(
            &script,
            r#"#!/bin/sh
echo "fake cargo $*"
if [ "$1" = test ] && [ "$2" = --locked ] && [ "$#" = 3 ]; then
  echo "     Running unittests src/lib.rs (target/debug/deps/fixture-abc)" >&2
  echo "running 1 test"
  echo "test $3 ... ok"
  echo "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s"
fi
config="$(dirname "$0")/fake-cargo-config.txt"
if [ -f "$config" ]; then
  log=$(sed -n 's/^log=//p' "$config" | head -n 1)
  if [ -n "$log" ]; then
    printf '%s\n' "fake cargo $*" >> "$log"
  fi
  sleep_seconds=$(sed -n 's/^sleep_seconds=//p' "$config" | head -n 1)
  if [ -n "$sleep_seconds" ]; then
    sleep "$sleep_seconds"
  fi
fi
exit 0
"#,
        )?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn real_fake_tool_writers_survive_concurrent_launches() -> Result<()> {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let temp = tempfile::tempdir()?;
    let cwd = tempfile::tempdir_in("/tmp")?;
    let start = Arc::new(Barrier::new(5));
    thread::scope(|scope| -> Result<()> {
        let mut launchers = Vec::new();
        for _ in 0..4 {
            let start = Arc::clone(&start);
            launchers.push(scope.spawn(move || -> Result<()> {
                start.wait();
                for _ in 0..100 {
                    assert!(Command::new("/bin/true").fixture_status()?.success());
                }
                Ok(())
            }));
        }
        start.wait();
        for index in 0..100 {
            let dir = temp.path().join(index.to_string());
            write_fake_bun(&dir)?;
            write_fake_cargo(&dir)?;
            for tool in ["bun", "cargo"] {
                let output = Command::new(dir.join(tool))
                    .current_dir(cwd.path())
                    .fixture_output()?;
                assert!(output.status.success());
                assert_eq!(output.stdout, format!("fake {tool} \n").as_bytes());
            }
        }
        for launcher in launchers {
            launcher
                .join()
                .map_err(|_| anyhow::anyhow!("launcher panicked"))??;
        }
        Ok(())
    })
}

#[cfg(windows)]
const FAKE_BUN_SOURCE: &str = r#"use std::{env, fs, process, thread, time::Duration};

fn sleep_ms_config() -> Option<u64> {
    let config = env::current_exe()
        .ok()?
        .parent()?
        .join("fake-bun-config.txt");
    let text = fs::read_to_string(config).ok()?;
    text.lines().find_map(|line| {
        let value = line.strip_prefix("sleep_ms=")?;
        value.parse::<u64>().ok()
    })
}

fn main() {
    let cwd = env::current_dir().expect("current dir");
    let args = env::args().skip(1).collect::<Vec<_>>();
    println!("fake bun {}", args.join(" "));
    if let Some(ms) = sleep_ms_config() {
        thread::sleep(Duration::from_millis(ms));
    }
    let mut base_plus_tests = cwd.to_string_lossy().contains("base-plus-tests");
    let git_file = cwd.join(".git");
    if git_file.is_file() {
        let text = fs::read_to_string(git_file).unwrap_or_default();
        base_plus_tests |= text.contains("base-plus-tests");
    }
    if base_plus_tests {
        eprintln!("base failure");
        process::exit(1);
    }
}
"#;

#[cfg(windows)]
const FAKE_CARGO_SOURCE: &str = r#"use std::{env, fs, thread, time::Duration};

fn config_value(key: &str) -> Option<String> {
    let config = env::current_exe()
        .ok()?
        .parent()?
        .join("fake-cargo-config.txt");
    let text = fs::read_to_string(config).ok()?;
    text.lines().find_map(|line| {
        let value = line.strip_prefix(key)?.strip_prefix('=')?;
        Some(value.to_owned())
    })
}

fn main() {
    let args = env::args().skip(1).collect::<Vec<_>>();
    println!("fake cargo {}", args.join(" "));
    if args.len() == 3 && args[0] == "test" && args[1] == "--locked" {
        eprintln!("     Running unittests src/lib.rs (target/debug/deps/fixture-abc.exe)");
        println!("running 1 test");
        println!("test {} ... ok", args[2]);
        println!("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s");
    }
    if let Some(path) = config_value("log") {
        let _ = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| {
                use std::io::Write;
                writeln!(file, "fake cargo {}", args.join(" "))
            });
    }
    if let Some(value) = config_value("sleep_ms") {
        if let Ok(ms) = value.parse::<u64>() {
            thread::sleep(Duration::from_millis(ms));
        }
    }
}
"#;

fn write_fake_core_review_tools(dir: &Path, tokmd_version: &str) -> Result<()> {
    write_fake_core_review_tools_with_versions(
        dir,
        &[
            ("tokmd", tokmd_version),
            ("cargo-allow", "0.1.8"),
            ("ripr", "0.10.0"),
            ("unsafe-review", "0.3.4"),
            ("ast-grep", "0.0.0"),
            ("actionlint", "1.7.12"),
        ],
    )
}

fn write_fake_core_review_tools_with_versions(dir: &Path, versions: &[(&str, &str)]) -> Result<()> {
    fs::create_dir_all(dir)?;
    let tools = [
        "tokmd",
        "cargo-allow",
        "ripr",
        "unsafe-review",
        "ast-grep",
        "actionlint",
    ];

    #[cfg(windows)]
    {
        let source = dir.join("fake_review_tool.rs");
        let mut match_arms = String::new();
        for (tool, version) in versions {
            match_arms.push_str(&format!("{tool:?} => {version:?},\n"));
        }
        write_file(
            &source,
            &format!(
                r#"use std::{{env, path::Path}};

fn main() {{
    let executable = env::args().next().unwrap_or_default();
    let name = Path::new(&executable)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("review-tool");
    let version = match name {{
        {match_arms}
        _ => "0.0.0",
    }};
    println!("{{name}} {{version}}");
}}
"#
            ),
        )?;
        let exe = dir.join("fake_review_tool.exe");
        run(dir, "rustc", &[path_str(&source)?, "-o", path_str(&exe)?])?;
        for tool in tools {
            fs::copy(&exe, dir.join(format!("{tool}.exe")))?;
        }
    }

    #[cfg(not(windows))]
    {
        for tool in tools {
            let version = versions
                .iter()
                .find_map(|(name, version)| (*name == tool).then_some(*version))
                .unwrap_or("0.0.0");
            let script = dir.join(tool);
            write_executable_fixture(&script, &format!("#!/bin/sh\necho \"{tool} {version}\"\n"))?;
        }
    }

    Ok(())
}

/// Regression for #760: a transient per-connection handler error must not tear
/// down the fake-server listener. When the client's first connection fails
/// (here, closed before it sends any headers), the fixture must keep listening
/// so a retried connection is served — instead of the client hitting
/// `connection refused` on a listener that a `?`-propagated handler error had
/// already dropped, which then masked the real handler error.
#[test]
fn fake_setup_ci_listener_survives_handler_error() -> Result<()> {
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpStream};

    let (url, handle) = spawn_fake_setup_ci_api(1, false)?;
    let addr = url
        .strip_prefix("http://")
        .context("fake setup-ci url should be http://host:port")?
        .to_owned();

    // First connection: close immediately so the handler bails before headers
    // finish. Under the pre-#760 code this `?`-propagated out of the accept
    // loop and dropped the listener.
    {
        let stream = TcpStream::connect(&addr)?;
        stream.shutdown(Shutdown::Both)?;
    }

    // Second connection: a well-formed request the fixture must still serve.
    let mut stream = TcpStream::connect(&addr)?;
    stream.write_all(
        b"GET /repos/acme/widgets HTTP/1.1\r\nHost: fixture\r\nContent-Length: 0\r\n\r\n",
    )?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response)?;
    assert!(
        String::from_utf8_lossy(&response).contains("default_branch"),
        "fixture should answer the retried request after an earlier handler error"
    );

    let requests = join_fake_provider(handle)?;
    assert_eq!(
        requests.len(),
        1,
        "only the well-formed request is recorded; the errored connection is not"
    );
    assert!(
        requests[0].starts_with("GET /repos/acme/widgets "),
        "recorded request: {}",
        requests[0]
    );
    Ok(())
}

#[path = "cli/finalized_outcome.rs"]
mod finalized_outcome;

#[path = "cli/init_output.rs"]
mod init_output;

#[path = "cli/setup_ci.rs"]
mod setup_ci;

#[path = "cli/summary_evidence.rs"]
mod summary_evidence;

mod common;
use common::*;

#[test]
fn audit_ci_rejects_unrepresentable_history_window() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut command = isolated_command(env!("CARGO_BIN_EXE_ub-review"), temp.path());
    let output = command
        .env("GITHUB_TOKEN", "unused-test-token")
        .env_remove("GITHUB_REPOSITORY")
        .args([
            "audit-ci",
            "--repo",
            "acme/widgets",
            "--window-days",
            "4294967295",
        ])
        .fixture_output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "unexpected success");
    assert!(stderr.contains("window-days"), "unexpected error: {stderr}");
    assert!(!stderr.contains("panicked"), "unexpected panic: {stderr}");
    assert!(!temp.path().join("target/ub-review").exists());
    Ok(())
}

#[test]
fn saved_summary_requires_identical_passing_cases_and_cargo_compile_evidence() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let repo = dir.join("repo");
    write_file(&repo.join(".gitignore"), "/target/\n")?;
    let manifest = "[package]\nname = \"paired\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[features]\nv2 = []\n";
    write_file(&repo.join("Cargo.toml"), manifest)?;
    write_file(
        &repo.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"paired\"\nversion = \"0.1.0\"\n",
    )?;
    // Cargo runs the control on both sides. Only the head enables v2.
    write_file(
        &repo.join("src/checks.rs"),
        r#"#[test]
fn regression_control() { assert!(super::answer() > 0); }
#[cfg(feature = "v2")]
#[test]
fn regression_repaired() { assert_eq!(super::answer(), 43); }
#[test]
fn interrupted_harness() -> std::io::Result<()> {
    use std::io::Write;
    if super::answer() == 42 {
        std::io::stderr().write_all(b"error[E7777]: sample\n --> src/lib.rs:1:1\n |\nerror: could not compile `paired` (lib test) due to 1 previous error\n")?;
        std::process::exit(101);
    }
    Ok(())
}
"#,
    )?;
    init_minimal_repo(&repo)?;
    write_file(
        &repo.join("src/lib.rs"),
        "pub fn answer() -> usize { 42 }\n#[cfg(test)]\nmod checks;\n",
    )?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "record both filters"])?;
    write_file(
        &repo.join("Cargo.toml"),
        &format!("{manifest}default = [\"v2\"]\n"),
    )?;
    write_file(
        &repo.join("src/lib.rs"),
        "pub fn answer() -> usize { 43 }\n#[cfg(test)]\nmod checks;\n",
    )?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "enable repaired case"])?;
    let config = dir.join("config.toml");
    let mut policy =
        "profile = \"gh-runner-full\"\n[repo]\nkind = \"rust\"\nledger = \"\"\n".to_owned();
    for filter in ["regression", "interrupted_harness"] {
        policy.push_str(&format!(
            r#"[[proof.required]]
id = "{filter}"
languages = ["rust"]
diff_classes = ["all"]
command = "cargo test --locked --offline --lib {filter}"
reason = "Exercise both filters"
cost = "focused-test"
timeout_sec = 60
required = true
"#
        ));
    }
    write_file(&config, &policy)?;
    run_impact_fixture_with_config(dir, &config)?;
    let out = dir.join("packet");
    let proofs = read_json(&out.join("review/proof_receipts.json"))?;
    let rows = proofs.as_array().context("proofs")?;
    for (filter, result) in [
        ("regression", "non_discriminating"),
        ("interrupted_harness", "test_execution_unproven"),
    ] {
        let row = rows
            .iter()
            .find(|row| {
                row["commands"][0]["command"]
                    .as_str()
                    .is_some_and(|cmd| cmd.ends_with(filter))
            })
            .context("missing proof")?;
        assert_eq!(row["result"], result, "{proofs}");
        let baseline = &row["commands"][1];
        let text = |row: &serde_json::Value, stream| -> Result<String> {
            Ok(fs::read_to_string(out.join(json_str_field(row, stream)?))?)
        };
        if filter == "regression" {
            let head = text(&row["commands"][0], "stdout")?;
            let base = text(baseline, "stdout")?;
            assert!(head.contains("regression_repaired") && !base.contains("regression_repaired"));
            assert!(base.contains("regression_control"));
        } else {
            assert_eq!(baseline["exit_code"], 101);
            assert!(text(baseline, "stdout")?.contains("running 1 test"));
            assert!(text(baseline, "stderr")?.contains("error[E7777]"));
        }
    }
    let summary = fs::read_to_string(out.join("running-summary.md"))?;
    assert!(summary.contains("Shadow CI `NOT_PROVEN`"), "{summary}");
    assert!(
        !summary.contains("also passed on the baseline")
            && !summary.contains("Baseline compilation failed")
            && !summary.contains("E7777"),
        "{summary}"
    );
    assert!(
        summary.contains("Different sets of tests passed (2 on head, 1 on baseline, 1 shared)"),
        "{summary}"
    );
    assert!(
        summary.contains("did not establish a comparable failure"),
        "{summary}"
    );
    Ok(())
}

#[test]
fn saved_summary_distinguishes_a_case_that_already_passed_on_base() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    write_file(&dir.join("repo/.gitignore"), "/target/\n")?;
    write_file(
        &dir.join("repo/tests/broad.rs"),
        "#[test]\nfn positive() { assert!(impact_fixture::answer() > 0); }\n",
    )?;
    run_required_impact_fixture(
        dir,
        "gh-runner-full",
        "cargo test --locked --offline --test broad",
        "focused-test",
    )?;
    let out = dir.join("packet");
    let proof = read_json(&out.join("review/proof_receipts.json"))?;
    assert_eq!(proof[0]["result"], "non_discriminating", "{proof}");
    assert_eq!(proof[0]["commands"][1]["exit_code"], 0);
    let render = fs::read_to_string(out.join("running-summary.md"))?;
    assert!(render.contains("also passed on the baseline"), "{render}");
    assert!(render.contains("review/proof_receipts.json#/0"));
    assert!(render.contains("Shadow CI `NOT_PROVEN`"));
    Ok(())
}

#[test]
fn saved_summary_explains_the_untransplanted_regression() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let repo = dir.join("repo");
    write_file(&repo.join(".gitignore"), "/target/\n")?;
    write_file(
        &repo.join("Cargo.toml"),
        "[package]\nname = \"paired\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )?;
    write_file(
        &repo.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"paired\"\nversion = \"0.1.0\"\n",
    )?;
    init_minimal_repo(&repo)?;
    write_file(
        &repo.join("src/lib.rs"),
        "mod paired;\npub use paired::answer;\n",
    )?;
    write_file(
        &repo.join("src/paired.rs"),
        "pub fn answer() -> usize { 43 }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn changed_answer() { assert_eq!(super::answer(), 43); }\n}\n",
    )?;
    run(&repo, "git", &["add", "."])?;
    run(&repo, "git", &["commit", "-m", "combine new code and test"])?;
    let config = dir.join("config.toml");
    write_file(
        &config,
        r#"profile = "gh-runner-full"
[repo]
kind = "rust"
ledger = ""
[[proof.required]]
id = "number"
languages = ["rust"]
diff_classes = ["all"]
command = "cargo test --locked --offline --lib changed_answer"
reason = "Exercise the changed answer"
cost = "focused-test"
timeout_sec = 60
required = true
"#,
    )?;
    run_impact_fixture_with_config(dir, &config)?;
    let out = dir.join("packet");
    let proof = read_json(&out.join("review/proof_receipts.json"))?;
    assert_eq!(proof[0]["result"], "base_patch_failed", "{proof}");
    assert_eq!(proof[0]["commands"][0]["exit_code"], 0);
    assert_eq!(proof[0]["commands"][1]["status"], "skipped");
    let summary = || -> Result<String> {
        run(
            dir,
            env!("CARGO_BIN_EXE_ub-review"),
            &["summary", "--run-dir", path_str(&out)?],
        )?;
        Ok(fs::read_to_string(out.join("running-summary.md"))?)
    };
    let initial = fs::read_to_string(out.join("running-summary.md"))?;
    let rendered = summary()?;
    for marker in [
        "Shadow CI `NOT_PROVEN`",
        "Baseline skipped",
        "`src/paired.rs`",
        "separate integration test",
        "review/proof_receipts.json#/0",
        "satisfying receipts: none",
    ] {
        assert!(
            initial.contains(marker) && rendered.contains(marker),
            "missing {marker} in {rendered}"
        );
    }
    // A changed selection cannot keep a trusted diagnosis alive on replay.
    let pid = json_str_field(&proof[0], "id")?;
    fs::write(
        out.join(format!(
            "proof/{pid}/base-plus-tests/base-plus-tests-selection.json"
        )),
        b"{}",
    )?;
    let changed = summary()?;
    assert!(!changed.contains("Baseline skipped"));
    assert!(!changed.contains("Shadow CI"));
    Ok(())
}

#[test]
fn cargo_compile_failure_and_empty_test_filter_do_not_establish_a_repair() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    for filter in ["calls_new_api", "no_matching_case"] {
        let temp = tempfile::tempdir()?;
        let repo = temp.path().join("repo");
        write_file(
            &repo.join("Cargo.toml"),
            "[package]\nname = \"proof-app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )?;
        write_file(
            &repo.join("Cargo.lock"),
            "version = 4\n\n[[package]]\nname = \"proof-app\"\nversion = \"0.1.0\"\n",
        )?;
        init_minimal_repo(&repo)?;
        // Production adds an API. The test-only patch compiles on HEAD and
        // fails to compile on base, before libtest can run an assertion.
        write_file(&repo.join("src/lib.rs"), "pub fn new_api() -> u8 { 42 }\n")?;
        write_file(
            &repo.join("tests/check.rs"),
            "#[test]\nfn calls_new_api() { assert_eq!(proof_app::new_api(), 42); }\n",
        )?;
        run(&repo, "git", &["add", "."])?;
        run(&repo, "git", &["commit", "-m", "exercise the new API"])?;
        let config = temp.path().join("config.toml");
        write_file(
            &config,
            &format!(
                r#"profile = "gh-runner-full"
[repo]
kind = "rust"
ledger = ""
[[proof.required]]
id = "api"
languages = ["rust"]
diff_classes = ["all"]
command = "cargo test --locked --offline --test check {filter} -- --exact"
reason = "Exercise the API"
cost = "focused-test"
timeout_sec = 60
required = true
"#
            ),
        )?;
        run_impact_fixture_with_config(temp.path(), &config)?;
        let out = temp.path().join("packet");
        let rows: Vec<serde_json::Value> =
            serde_json::from_slice(&fs::read(out.join("review/proof_receipts.json"))?)?;
        let proof = rows
            .iter()
            .find(|row| row["kind"] == "focused-red-green")
            .context("missing focused comparison")?;
        let commands = json_array_field(proof, "commands")?;
        assert_eq!(commands[0]["exit_code"], 0);
        if filter == "calls_new_api" {
            assert_eq!(commands.len(), 2);
            assert_eq!(commands[1]["exit_code"], 101);
            let errors = fs::read_to_string(out.join(json_str_field(&commands[1], "stderr")?))?;
            assert!(
                errors.contains("E0425") && errors.contains("new_api"),
                "{errors}"
            );
        } else {
            let output = fs::read_to_string(out.join(json_str_field(&commands[0], "stdout")?))?;
            assert!(output.contains("running 0 tests"), "{output}");
            assert_eq!(
                commands.len(),
                1,
                "zero tests cannot justify a baseline run"
            );
        }
        assert_eq!(proof["result"], "test_execution_unproven", "{proof}");
        let summary = fs::read_to_string(out.join("running-summary.md"))?;
        let expected = if filter == "calls_new_api" {
            "Baseline compilation failed"
        } else {
            "No head test ran"
        };
        assert!(summary.contains(expected), "{summary}");
        if filter == "calls_new_api" {
            assert!(
                summary.contains("`E0425`") && summary.contains("`tests/check.rs:2`"),
                "{summary}"
            );
        }
        assert!(summary.contains("review/proof_receipts.json#/0"));
        let shadow = read_json(&out.join("review/finalized_outcome.json"))?;
        assert_eq!(shadow["ci_evidence_result"], "not_proven");
        assert_eq!(
            shadow["obligations"][0]["result"]["unavailable"],
            "invalid_receipt"
        );
        let gate = read_json(&out.join("review/gate_outcome.json"))?;
        assert_eq!(gate["required_proof"]["passed"], 0);
        assert_eq!(gate["required_proof"]["failed"], 0);
        assert_eq!(gate["required_proof"]["skipped"], 1);
        assert_ne!(gate["gate_result"], "pass");
    }
    Ok(())
}

#[test]
fn same_named_cases_in_distinct_cargo_harnesses_do_not_prove_repair() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    let manifest = |features: &str| {
        format!(
            "[package]\nname = \"proof-app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[features]\nnew = []\ndefault = [{features}]\n"
        )
    };
    write_file(&repo.join("Cargo.toml"), &manifest(""))?;
    write_file(
        &repo.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"proof-app\"\nversion = \"0.1.0\"\n",
    )?;
    init_minimal_repo(&repo)?;
    write_file(&repo.join("Cargo.toml"), &manifest("\"new\""))?;
    write_file(&repo.join("src/lib.rs"), "pub const ACTIVE: bool = true;\n")?;
    write_file(
        &repo.join("tests/a.rs"),
        "#[test]\n#[cfg_attr(not(feature=\"new\"), ignore)]\nfn check() {}\n",
    )?;
    write_file(
        &repo.join("tests/b.rs"),
        "#[test]\n#[cfg_attr(feature=\"new\", ignore)]\nfn check() { assert_eq!(1, 2); }\n",
    )?;
    run(&repo, "git", &["add", "."])?;
    run(
        &repo,
        "git",
        &["commit", "-m", "switch which test is active"],
    )?;
    let config = temp.path().join("config.toml");
    write_file(
        &config,
        r#"profile = "gh-runner-full"
[repo]
kind = "rust"
ledger = ""
[[proof.required]]
id = "cross-harness"
languages = ["rust"]
diff_classes = ["all"]
command = "cargo test --locked --offline --test a --test b check -- --exact"
reason = "Check the selected case"
cost = "focused-test"
timeout_sec = 60
required = true
"#,
    )?;
    run_impact_fixture_with_config(temp.path(), &config)?;
    let out = temp.path().join("packet");
    let rows: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(out.join("review/proof_receipts.json"))?)?;
    let proof = rows
        .iter()
        .find(|row| row["kind"] == "focused-red-green")
        .context("missing focused comparison")?;
    let commands = json_array_field(proof, "commands")?;
    assert_eq!(commands.len(), 2, "{proof}");
    for (command, code, result) in [
        (&commands[0], 0, "test check ... ok"),
        (&commands[1], 101, "test check ... FAILED"),
    ] {
        assert_eq!(command["exit_code"], code, "{command}");
        let stdout = fs::read_to_string(out.join(json_str_field(command, "stdout")?))?;
        assert!(
            stdout.contains(result) && stdout.contains("test check ... ignored"),
            "{stdout}"
        );
        let stderr =
            fs::read_to_string(out.join(json_str_field(command, "stderr")?))?.replace('\\', "/");
        assert!(
            stderr.contains("Running tests/a.rs") && stderr.contains("Running tests/b.rs"),
            "{stderr}"
        );
    }
    assert_eq!(proof["result"], "test_execution_unproven", "{proof}");
    let summary = fs::read_to_string(out.join("running-summary.md"))?;
    assert!(summary.contains("different test harnesses"), "{summary}");
    assert!(!summary.contains("Baseline compilation failed"));
    let gate = read_json(&out.join("review/gate_outcome.json"))?;
    assert_eq!(gate["required_proof"]["passed"], 0);
    assert_eq!(gate["required_proof"]["skipped"], 1);
    assert_ne!(gate["gate_result"], "pass");
    Ok(())
}

fn run_offline_cargo_proof(dir: &Path, config: &Path) -> Result<()> {
    // Preserve the full reader's sensor and coverage inventory while
    // keeping this offline test focused on the actual Cargo commands.
    let tools = "tokmd,cargo-allow,ripr,unsafe-review,ast-grep,actionlint,coverage";
    let mut profile = fs::read_to_string(config)?;
    for tool in tools.split(',') {
        profile.push_str(&format!(
            "\n[tools.{tool}]\nenabled = false\nrequired = false\n"
        ));
    }
    fs::write(config, profile)?;
    run_impact_fixture_with_tools(dir, config, tools)
}

#[test]
fn saved_summary_requires_the_observed_cargo_selection_and_test_patch() -> Result<()> {
    use sha2::{Digest, Sha256};

    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let repo = dir.join("repo");
    let out = dir.join("packet");
    write_file(&repo.join(".gitignore"), "/target/\n")?;
    run_required_impact_fixture(
        dir,
        "gh-runner-full",
        "cargo test --locked --package impact-fixture --test smoke",
        "focused-test",
    )?;
    let summary = || -> Result<String> {
        run(
            dir,
            env!("CARGO_BIN_EXE_ub-review"),
            &["summary", "--run-dir", path_str(&out)?],
        )?;
        Ok(fs::read_to_string(out.join("running-summary.md"))?)
    };
    let verify = |expected| -> Result<()> {
        for reader in [
            "reconcile-task-projections.py",
            "verify-bun-review-artifacts.py",
        ] {
            finalized_outcome::verify(&out, reader, expected)?;
        }
        Ok(())
    };
    let comparison = || -> Result<String> {
        let proofs = read_json(&out.join("review/proof_receipts.json"))?;
        let receipt = &proofs[0];
        assert_eq!(receipt["result"], "discriminating", "{}", receipt["reason"]);
        let id = json_str_field(receipt, "id")?;
        let prefix = format!("proof/{id}/base-plus-tests");
        assert!(
            out.join(&prefix)
                .join("base-plus-tests-selection.json")
                .is_file()
        );
        assert!(summary()?.contains("Shadow CI `"));
        Ok(prefix)
    };

    // An unchanged integration test runs on both revisions without a patch.
    let first = comparison()?;
    finalized_outcome::verify(&out, "reconcile-task-projections.py", true)?;
    assert!(!out.join(&first).join("base-plus-tests.patch").exists());
    let smoke = repo.join("tests/smoke.rs");
    fs::write(
        &smoke,
        format!(
            "{}\n// Check the repaired value.\n",
            fs::read_to_string(&smoke)?
        ),
    )?;
    run(&repo, "git", &["add", "tests/smoke.rs"])?;
    run(&repo, "git", &["commit", "--amend", "--no-edit"])?;
    run_offline_cargo_proof(dir, &dir.join("config.toml"))?;
    let prefix = comparison()?;
    verify(true)?;
    let patch = format!("{prefix}/base-plus-tests.patch");
    let selection = format!("{prefix}/base-plus-tests-selection.json");
    assert!(!fs::read(out.join(&patch))?.is_empty());
    let manifest_path = out.join("review/finalization_sources.json");
    let original = fs::read(&manifest_path)?;
    let reject = |case: &str, paths: &[&str], replacement: Option<&[u8]>| -> Result<()> {
        let mut manifest = read_json(&manifest_path)?;
        let sources = manifest["run_sources"].as_object_mut().context("sources")?;
        let mut saved = Vec::new();
        for path in paths {
            let file = out.join(path);
            saved.push((file.clone(), fs::read(&file)?));
            assert!(sources.remove(*path).is_some());
            if let Some(data) = replacement {
                fs::write(&file, data)?;
                sources.insert((*path).into(), format!("{:x}", Sha256::digest(data)).into());
            } else {
                fs::remove_file(file)?;
            }
        }
        let edited = serde_json::to_vec_pretty(&manifest)?;
        fs::write(&manifest_path, &edited)?;
        let result = summary()?;
        assert!(result.contains("Recorded evidence unavailable"), "{case}");
        assert!(!result.contains("Shadow CI `"), "{case}");
        verify(false)?;
        assert_eq!(fs::read(&manifest_path)?, edited);
        for (file, data) in saved {
            fs::write(file, data)?;
        }
        fs::write(&manifest_path, &original)?;
        Ok(())
    };
    reject("empty patch", &[&patch], Some(b""))?;
    reject("different patch", &[&patch], Some(b"other"))?;
    reject("empty selection", &[&selection], Some(b"{}"))?;
    reject("missing patch", &[&patch], None)?;
    reject("missing selection and patch", &[&selection, &patch], None)?;
    comparison()?;
    assert_eq!(
        fs::read_to_string(dir.join("test-processes"))?,
        "42\n41\n42\n41\n"
    );
    Ok(())
}

#[test]
fn cargo_check_all_targets_before_an_integration_proof_preserves_the_repair() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let repo = dir.join("repo");
    write_file(&repo.join(".gitignore"), "/target/\n")?;
    run_required_impact_fixture(
        dir,
        "gh-runner-full",
        "cargo test --locked --package impact-fixture --test smoke",
        "focused-test",
    )?;
    let review = dir.join("packet/review");
    let check = || -> Result<()> {
        let receipts = read_json(&review.join("proof_receipts.json"))?;
        let proof = &receipts[0];
        assert_eq!(proof["kind"], "focused-red-green");
        assert_eq!(proof["commands"][0]["exit_code"], 0);
        assert_eq!(proof["commands"][1]["exit_code"], 101);
        assert_eq!(proof["result"], "discriminating", "{}", proof["reason"]);
        let outcome = read_json(&review.join("finalized_outcome.json"))?;
        let policy = json_array_field(&outcome, "obligations")?
            .iter()
            .find(|row| row["id"] == "proof-policy:required")
            .context("missing Required consumer")?;
        assert_eq!(policy["result"], "satisfied");
        Ok(())
    };
    check()?;
    // The default late Cargo sensor also checks the integration harness.
    // Keep the exact same checkout, proof policy and real test executions.
    run(
        &repo,
        "cargo",
        &[
            "check",
            "--locked",
            "--offline",
            "--workspace",
            "--all-targets",
            "--target-dir",
            "target",
        ],
    )?;
    run_impact_fixture_with_config(dir, &dir.join("config.toml"))?;
    check()?;
    assert_eq!(
        fs::read_to_string(dir.join("test-processes"))?,
        "42\n41\n42\n41\n"
    );
    Ok(())
}

#[test]
fn terminal_execution_accounts_for_both_proof_sides_once_across_reused_runs() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    run_required_impact_fixture(
        root,
        "gh-runner-full",
        "cargo test --locked --package impact-fixture --test smoke",
        "focused-test",
    )?;
    let packet = root.join("packet");
    let review = packet.join("review");
    let accounting_path = review.join("execution_accounting.json");
    let accounting = read_json(&accounting_path)?;
    let snapshot = read_json(&review.join("task_ledger_snapshot.json"))?;
    let portfolio = read_json(&review.join("proof_portfolio_terminal.json"))?;
    assert_eq!(accounting["schema"], "ub-review.execution_accounting.v1");
    assert_eq!(accounting["authority"], "shadow-only");
    assert_eq!(accounting["revision"], snapshot["revision"]);
    assert_eq!(accounting["revision"], portfolio["revision"]);
    let entries = json_array_field(&accounting, "tasks")?;
    let events = json_array_field(&snapshot, "tasks")?;
    assert_eq!(entries.len(), events.len());
    assert_eq!(
        accounting["physical_executions"],
        events
            .iter()
            .filter(|row| !row["timing"]["process_started_at"].is_null())
            .count()
    );
    for (entry, event) in entries.iter().zip(events) {
        assert_eq!(entry["task_id"], event["id"]);
        assert_eq!(entry["state"], event["state"]);
        assert_eq!(entry["revision_digest"], event["revision_digest"]);
        assert_eq!(entry["process_ms"], event["timing"]["process_ms"]);
        assert_eq!(
            entry["receipt_reference"],
            event["receipt"]["Created"]["reference"]
        );
        if event["source"] == "Sensor" {
            let status = read_json(&packet.join(json_str_field(&entry["observation"], "path")?))?;
            for key in ["status", "reason", "duration_ms", "exit_code", "timed_out"] {
                assert_eq!(entry["observation"][key], status[key]);
            }
        }
    }
    let proofs = read_json(&review.join("proof_receipts.json"))?;
    let aggregate = &proofs[0];
    assert_eq!(aggregate["result"], "discriminating");
    assert_eq!(json_array_field(&portfolio, "receipts")?.len(), 1);
    let physical: Vec<_> = entries
        .iter()
        .filter(|row| row["process_started"] == true && row["observation"]["proof"].is_object())
        .collect();
    assert_eq!(physical.len(), 2);
    for (i, command) in json_array_field(aggregate, "commands")?.iter().enumerate() {
        let row = physical
            .iter()
            .find(|v| {
                v["receipt_reference"] == format!("review/proof_receipts.json#/0/commands/{i}")
            })
            .context("missing physical proof side")?;
        assert_eq!(row["authority"], "Required");
        let evidence = &row["observation"];
        assert_eq!(evidence["proof"]["receipt_id"], aggregate["id"]);
        assert_eq!(evidence["proof"]["side"], command["side"]);
        assert_eq!(evidence["proof"]["result"], aggregate["result"]);
        for key in ["status", "reason", "duration_ms", "exit_code", "timed_out"] {
            assert_eq!(evidence[key], command[key]);
        }
    }
    assert_eq!(fs::read_to_string(root.join("test-processes"))?, "42\n41\n");

    let repo = root.join("repo");
    write_file(
        &repo.join("src/lib.rs"),
        "pub fn answer() -> usize { 43 }\n",
    )?;
    run(&repo, "git", &["commit", "-am", "next exact head"])?;
    let config = root.join("config.toml");
    let original = fs::read_to_string(&config)?;
    let (without_required, _) = original
        .split_once("[[proof.required]]")
        .context("proof policy")?;
    write_file(&config, without_required)?;
    run_impact_fixture_with_config(root, &config)?;
    let next = read_json(&accounting_path)?;
    assert_ne!(next["revision"], accounting["revision"]);
    assert_eq!(
        next["revision"],
        read_json(&review.join("task_ledger_snapshot.json"))?["revision"]
    );
    assert!(
        json_array_field(&next, "tasks")?
            .iter()
            .all(
                |entry| entry["revision_digest"] == next["revision"]["digest"]
                    && entry["observation"]["proof"]["receipt_id"] != aggregate["id"]
            )
    );
    Ok(())
}

#[test]
fn narrowing_tools_preserves_prior_evidence_and_refuses_unclaimed_statuses() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_minimal_repo(&repo)?;
    let out = temp.path().join("packet");
    let draft = |tools: &str| -> Result<std::process::Output> {
        Ok(Command::new(env!("CARGO_BIN_EXE_ub-review"))
            .current_dir(&repo)
            .args([
                "run", "--root", ".", "--base", "HEAD~1", "--head", "HEAD", "--out",
            ])
            .arg(&out)
            .args([
                "--dry-run",
                "--model-mode",
                "off",
                "--no-github-summary",
                "--tools",
                tools,
            ])
            .output()?)
    };
    let success = |result: std::process::Output| {
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    success(draft("tokmd,ripr")?);
    let path = "sensors/tokmd/ub-review-sensor-status.json";
    let old = fs::read(out.join(path))?;
    let accounting = out.join("review/execution_accounting.json");
    let first = read_json(&accounting)?;
    let digest = json_str_field(&first["source_sha256"], path)?;
    let retired = out.join(format!("sensors/tokmd/previous-status-{digest}.json"));

    success(draft("ripr")?);
    assert!(!out.join(path).exists());
    assert_eq!(fs::read(&retired)?, old);
    let current = read_json(&accounting)?;
    assert!(current["source_sha256"].get(path).is_none());
    assert_eq!(current["physical_executions"], 0);
    let summary = fs::read_to_string(out.join("running-summary.md"))?;
    let receipts = read_json(&out.join("review/proof_receipts.json"))?;
    let count = receipts.as_array().context("receipt series")?.len();
    assert!(summary.contains(&format!(
        "Recorded `{count}` proof receipts across all sources, including skips"
    )));
    assert!(!summary.contains("Model-selected proof:"));
    assert!(
        json_array_field(&current, "tasks")?
            .iter()
            .all(|row| row["task_id"] != "sensor-tokmd")
    );

    // An unclaimed status is not ours. Refuse before rewriting the plan
    // or replacing the previous generation's completion marker.
    let plan = fs::read(out.join("plan.json"))?;
    let marker = fs::read(&accounting)?;
    fs::write(out.join(path), &old)?;
    let unknown = draft("ripr")?;
    assert!(!unknown.status.success());
    assert_eq!(fs::read(out.join(path))?, old);
    assert_eq!(fs::read(out.join("plan.json"))?, plan);
    assert_eq!(fs::read(&accounting)?, marker);
    fs::remove_file(out.join(path))?;

    // Repeated narrowing is safe even when the archived bytes exist.
    success(draft("tokmd,ripr")?);
    success(draft("ripr")?);
    assert_eq!(fs::read(&retired)?, old);
    success(draft("tokmd,ripr")?);
    fs::write(out.join(path), b"manual edit")?;
    assert!(!draft("ripr")?.status.success());
    assert_eq!(fs::read(out.join(path))?, b"manual edit");
    Ok(())
}

#[cfg(unix)]
#[test]
fn cli_reconciles_real_proof_and_rejects_changed_delivery() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    run_required_impact_fixture(
        temp.path(),
        "gh-runner-full",
        "cargo test --locked --package impact-fixture --test smoke",
        "focused-test",
    )?;
    let packet = temp.path().join("packet");
    let review = packet.join("review");
    let receipts = read_json(&review.join("proof_receipts.json"))?;
    assert_eq!(receipts[0]["result"], "discriminating");
    assert_eq!(
        fs::read_to_string(temp.path().join("test-processes"))?,
        "42\n41\n"
    );
    let admission = read_json(&packet.join("input/revision-admission.json"))?;
    let recompute = || -> Result<(Option<i32>, serde_json::Value)> {
        let output = Command::new("python3")
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/reconcile-task-projections.py"),
            )
            .arg(&packet)
            .output()?;
        let report = serde_json::from_slice(&output.stdout)
            .with_context(|| String::from_utf8_lossy(&output.stderr).into_owned())?;
        Ok((output.status.code(), report))
    };
    let (result, report) = recompute()?;
    assert_eq!(result, Some(0), "{}", report["issues"]);
    assert_eq!(report["status"], "coherent");
    assert_eq!(report["authority"], "shadow-only");
    assert_eq!(report["revision"]["digest"], admission["identity_digest"]);
    assert_eq!(report["counts"]["executed_proof_command_tasks"], 2);
    let observations = json_array_field(&report, "observations")?;
    assert!(
        observations
            .iter()
            .any(|row| row["code"] == "discriminating_base_failure")
    );
    assert!(
        observations
            .iter()
            .all(|row| row["code"] != "required_consumer_unsatisfied")
    );
    assert_eq!(report["reported_outcome"]["model_disposition"], "disabled");
    assert_eq!(report["reported_outcome"]["gate_result"], "not_proven");
    let shadow = &report["finalized_outcome"];
    assert_eq!(shadow["ci_evidence_result"], "pass");
    assert_eq!(shadow["run_result"], "success");
    assert_eq!(shadow["review_availability"], "disabled");
    assert_eq!(shadow["compatibility"]["gate_result_disagrees"], true);
    assert_eq!(recompute()?.1, report);
    assert!(!review.join("task_projection_reconciliation.json").exists());

    let path = review.join("gate_outcome.json");
    let mut gate = read_json(&path)?;
    gate["publication_result"] = serde_json::json!("posted");
    fs::write(&path, serde_json::to_vec_pretty(&gate)?)?;
    let (result, report) = recompute()?;
    assert_eq!(result, Some(1));
    assert!(
        json_array_field(&report, "issues")?
            .iter()
            .any(|issue| issue["code"] == "posted_without_confirmed_delivery")
    );
    Ok(())
}

#[test]
fn run_and_post_keep_current_publication_separate_from_code() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    for posting in ["review", "artifact-only"] {
        check_explicit_post(posting)?;
    }
    Ok(())
}

fn check_explicit_post(posting: &str) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("repo");
    init_minimal_repo(&repo)?;
    let bin = env!("CARGO_BIN_EXE_ub-review");
    let config = temp.path().join("config.toml");
    fs::write(
        &config,
        r#"[repo]
kind = "rust"
ledger = ""
[review]
enable_default_lanes = false
[review_body]
summary_only_body = "post_all"
[[lanes]]
id = "correctness"
role = "Correctness"
focus = "Inspect the changed answer"
[tools.tokmd]
enabled = false
required = false
"#,
    )?;
    let finding = "Add a regression test for the changed answer";
    let (url, provider) = spawn_fake_openai_provider_with_contents(vec![
        fake_openai_lane_content(),
        serde_json::json!({
            "summary": finding, "inline_comments": [],
            "summary_only_findings": [{
                "severity": "medium", "confidence": "high", "reason": finding,
                "evidence": "src/lib.rs changes answer from 41 to 42 without updating a test."
            }]
        })
        .to_string(),
    ])?;
    let out = temp.path().join("packet");
    run_with_env(
        temp.path(),
        bin,
        &[
            "run",
            "--dry-run",
            "--config",
            path_str(&config)?,
            "--root",
            path_str(&repo)?,
            "--base",
            "HEAD~1",
            "--head",
            "HEAD",
            "--out",
            path_str(&out)?,
            "--run-pass",
            "opened",
            "--no-github-summary",
            "--posting",
            posting,
            "--model-mode",
            "auto",
            "--provider-policy",
            "minimax-only",
            "--minimax-provider-kind",
            "openai",
            "--lanes",
            "correctness",
            "--tools",
            "tokmd",
            "--model-concurrency",
            "1",
            "--max-model-calls",
            "1",
            "--model-timeout-sec",
            "10",
        ],
        &[
            ("UB_REVIEW_MINIMAX_API_KEY", "dummy-local-post-fixture"),
            ("UB_REVIEW_MINIMAX_API_URL", url.as_str()),
        ],
    )?;
    assert_eq!(join_fake_provider(provider)?.len(), 2);
    let review = out.join("review");
    let read = |name: &str| -> Result<serde_json::Value> {
        Ok(serde_json::from_slice(
            &fs::read(review.join(name)).with_context(|| name.to_owned())?,
        )?)
    };
    let gate = || read("gate_outcome.json");
    let prepared = gate()?;
    let initial = read("finalized_outcome.json")?;
    let summary = || -> Result<String> {
        run(temp.path(), bin, &["summary", "--run-dir", path_str(&out)?])?;
        Ok(fs::read_to_string(out.join("running-summary.md"))?)
    };
    let shadow = |delivery: &str| -> Result<()> {
        let observed = read("finalized_outcome.json")?;
        assert_eq!(observed["review_result"], "findings");
        assert_eq!(observed["ci_evidence_result"], "not_proven");
        assert_eq!(observed["delivery_result"], delivery);
        assert_eq!(observed["ci_inputs_sha256"], initial["ci_inputs_sha256"]);
        assert_eq!(observed["revision"], prepared["revision"]);
        let receipt = fs::read(review.join("finalization_sources.json"))?;
        let retained = summary()?;
        assert!(retained.contains("Shadow CI `NOT_PROVEN`"), "{retained}");
        assert!(retained.contains("analysis `findings`"));
        assert!(retained.contains(&format!("publication `{delivery}`")));
        if delivery == "confirmed" {
            let head = json_str_field(&prepared["revision"], "reviewed_commit")?;
            assert!(retained.contains(&format!("Confirmed on PR head `{head}`")));
        } else {
            assert!(!retained.contains("Confirmed on PR head"));
            if delivery == "failed" {
                assert!(retained.contains("Posting was blocked before delivery"));
            }
        }
        assert!(!retained.contains("Recorded evidence unavailable"));
        assert_eq!(fs::read(review.join("finalization_sources.json"))?, receipt);
        assert_eq!(read("finalized_outcome.json")?, observed);
        Ok(())
    };
    shadow("prepared")?;
    if posting == "review" {
        let restored = finalized_outcome::reject_unadmitted_skip(&out)?;
        assert_eq!(restored["finalized_outcome"]["delivery_result"], "prepared");
        assert_eq!(
            restored["finalized_outcome"]["ci_inputs_sha256"],
            initial["ci_inputs_sha256"]
        );
    }
    let payload = review.join("github-review.json");
    assert!(fs::read_to_string(&payload)?.contains(finding));
    assert_eq!(prepared["analysis_result"], "findings");
    assert_eq!(prepared["publication_result"], "not_proven");
    assert_eq!(prepared["delivery_result"], "prepared");
    assert_eq!(prepared["delivery_attempt"], "not_attempted");
    assert_eq!(prepared["gate_result"], "not_proven");
    let gate_path = review.join("gate_outcome.json");
    let legacy = || -> Result<bool> {
        Ok(isolated_command(bin, temp.path())
            .args([
                "gate-check",
                "--gate-outcome",
                path_str(&gate_path)?,
                "--mode",
                "intelligent-ci",
                "--fail-on-gate",
                "true",
            ])
            .fixture_output()?
            .status
            .success())
    };
    assert_eq!(prepared["conclusion"], "pass");
    assert!(legacy()?);
    let code = &prepared["code_gate_result"];
    let verify_code = |current: &serde_json::Value| {
        for field in [
            "revision",
            "conclusion",
            "code_gate_result",
            "reasons",
            "analysis_result",
            "required_proof",
            "model_coverage",
            "sensor_coverage",
        ] {
            assert_eq!(current[field], prepared[field], "{field}");
        }
    };
    let patch = out.join("input/diff.patch");
    let post = |api: &str, extra: &[&str]| -> Result<_> {
        isolated_command(bin, temp.path())
            .args([
                "post",
                "--review-json",
                path_str(&payload)?,
                "--out",
                path_str(&review)?,
                "--diff-patch",
                path_str(&patch)?,
                "--repo",
                "Example/review-fixture",
                "--pull-number",
                "123",
                "--github-api-url",
                api,
            ])
            .args(extra)
            .fixture_output()
            .map_err(Into::into)
    };
    for strict in [false, true] {
        let result = post(
            "http://127.0.0.1:1",
            if strict {
                &["--fail-on-post-error"]
            } else {
                &[]
            },
        )?;
        assert_eq!(result.status.success(), !strict);
        let error = read("post-error.json")?;
        assert_eq!(error["error_kind"], "missing_token");
        assert_eq!(error["would_post"], false);
        assert_eq!(error["failure_tolerated"], !strict);
        let blocked = gate()?;
        verify_code(&blocked);
        shadow("failed")?;
        assert!(legacy()?);
        assert_eq!(
            read("post-current.json")?["receipt"]["file"],
            "post-error.json"
        );
        assert_eq!(blocked["publication_result"], "failed");
        assert_eq!(blocked["delivery_result"], "failed");
        assert_eq!(blocked["delivery_attempt"], "blocked");
        assert_eq!(blocked["delivery_reason"], "missing_token");
        assert_eq!(blocked["gate_result"], "not_proven");
        assert!(!review.join("delivery-attempt.json").exists());
    }
    let head = prepared["revision"]["reviewed_commit"]
        .as_str()
        .context("reviewed commit")?;
    let (api, server) = spawn_fake_github_api_for_head(head)?;
    let result = post(
        &api,
        &["--github-token", "local-test-token", "--fail-on-post-error"],
    )?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let requests = join_fake_provider(server)?;
    assert_eq!(requests.len(), 5);
    assert!(requests[1].contains(head));
    assert!(requests[4].contains(finding));
    let confirmed = gate()?;
    verify_code(&confirmed);
    shadow("confirmed")?;
    for name in [
        "post-current.json",
        "post-result.json",
        "delivery-retry-decisions.json",
        "finalization_sources.json",
        "finalized_outcome.json",
        "execution_accounting.json",
    ] {
        let path = review.join(name);
        let original = fs::read(&path)?;
        fs::write(&path, b"{}")?;
        let untrusted = summary()?;
        assert!(
            untrusted.contains("Recorded evidence unavailable"),
            "{name}"
        );
        assert!(!untrusted.contains("publication `confirmed`"), "{name}");
        assert!(!untrusted.contains("Shadow CI `"), "{name}");
        assert_eq!(fs::read(&path)?, b"{}");
        fs::write(path, original)?;
    }
    // A receipt index is not evidence of submission by itself. Restore
    // each case before testing another, including zero-comment reviews.
    let manifest_path = review.join("finalization_sources.json");
    let original_manifest = fs::read(&manifest_path)?;
    for (name, field, value) in [
        (
            "delivery-transaction.json",
            "state",
            serde_json::json!("submitted"),
        ),
        (
            "delivery-reconciliation.json",
            "review_id",
            serde_json::json!("99999"),
        ),
        (
            "delivery-submit-review-payload.json",
            "body",
            serde_json::json!("another review"),
        ),
        (
            "delivery-attempt.json",
            "pull_number",
            serde_json::json!(90001),
        ),
        ("pending-review-stdout.json", "id", serde_json::json!(0)),
        ("post-stdout.json", "state", serde_json::json!("PENDING")),
    ] {
        use sha2::{Digest, Sha256};
        let path = review.join(name);
        let original = fs::read(&path)?;
        let mut changed = read(name)?;
        assert_ne!(changed[field], value);
        changed[field] = value;
        let bytes = serde_json::to_vec_pretty(&changed)?;
        fs::write(&path, &bytes)?;
        let mut manifest = read("finalization_sources.json")?;
        let key = format!("review/{name}");
        if manifest["delivery_sources"].get(&key).is_some() {
            manifest["delivery_sources"][key] = format!("{:x}", Sha256::digest(&bytes)).into();
            fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest)?)?;
        }
        let untrusted = summary()?;
        assert!(
            untrusted.contains("Recorded evidence unavailable"),
            "{name}"
        );
        assert!(!untrusted.contains("publication `confirmed`"), "{name}");
        assert!(!untrusted.contains("Shadow CI `"), "{name}");
        fs::write(path, original)?;
        fs::write(&manifest_path, &original_manifest)?;
    }
    shadow("confirmed")?;
    let report = finalized_outcome::verify(&out, "reconcile-task-projections.py", true)?;
    let explicit = json_array_field(&report, "observations")?
        .iter()
        .any(|item| item["code"] == "explicit_post_after_artifact_only_run");
    assert_eq!(explicit, posting == "artifact-only");
    assert!(legacy()?);
    assert_eq!(
        read("post-current.json")?["receipt"]["file"],
        "post-result.json"
    );
    assert_eq!(confirmed["publication_result"], "posted");
    assert_eq!(confirmed["delivery_result"], "confirmed");
    assert_eq!(confirmed["delivery_attempt"], "attempted");
    assert_eq!(confirmed["gate_result"], *code);
    assert_eq!(
        read("post-result.json")?["response"]["delivery_confirmation"]["exact_head_sha"],
        head
    );
    assert_eq!(read("post-error.json")?["error_kind"], "missing_token");
    assert!(post("http://127.0.0.1:1", &[])?.status.success());
    let blocked = gate()?;
    verify_code(&blocked);
    assert_eq!(blocked["publication_result"], "failed");
    assert_eq!(blocked["delivery_reason"], "missing_token");
    assert_ne!(
        blocked["delivery_receipt_sha256"],
        confirmed["delivery_receipt_sha256"]
    );
    assert_eq!(read("post-result.json")?["status"], "ok");
    shadow("failed")?;
    // Editing even a non-delivery source before another attempt must
    // invalidate the shadow result. Legacy post and gate behavior stays intact.
    fs::write(review.join("review.json"), b"{}")?;
    assert!(post("http://127.0.0.1:1", &[])?.status.success());
    assert!(!review.join("finalized_outcome.json").exists());
    assert!(legacy()?);
    Ok(())
}

#[test]
fn isolated_rust_test_insertion_keeps_the_baseline_production_code() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let mut outcomes = Vec::new();
    for before_test in [true, false] {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let repo = dir.join("repo");
        write_file(&repo.join(".gitignore"), "/target/\n")?;
        write_file(
            &repo.join("Cargo.toml"),
            "[package]\nname = \"paired\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )?;
        write_file(
            &repo.join("Cargo.lock"),
            "version = 4\n\n[[package]]\nname = \"paired\"\nversion = \"0.1.0\"\n",
        )?;
        init_minimal_repo(&repo)?;
        let common =
            "pub fn answer() -> usize {\n    42\n}\n\npub fn unchanged() -> usize {\n    1\n}\n";
        let existing = "\n#[test]\nfn existing() {\n    assert_eq!(unchanged(), 1);\n}\n";
        let suffix = if before_test { existing } else { "" };
        let base = format!("{common}{suffix}");
        write_file(&repo.join("src/lib.rs"), &base)?;
        run(&repo, "git", &["add", "."])?;
        run(&repo, "git", &["commit", "-m", "keep a separate item"])?;
        let test = if before_test {
            "\n#[test]\nfn pins_43() {\n    assert_eq!(answer(), 43);\n}\n"
        } else {
            "\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn pins_43() { assert_eq!(super::answer(), 43); }\n}\n"
        };
        let head = format!("{common}{test}{suffix}").replace("    42", "    43");
        write_file(&repo.join("src/lib.rs"), &head)?;
        run(&repo, "git", &["add", "."])?;
        run(&repo, "git", &["commit", "-m", "pin the repaired answer"])?;
        let config = dir.join("config.toml");
        write_file(
            &config,
            r#"profile = "gh-runner-full"
[repo]
kind = "rust"
ledger = ""
[[proof.required]]
id = "answer"
languages = ["rust"]
diff_classes = ["all"]
command = "cargo test --locked --offline --lib pins_43"
reason = "Keep the test separate from the change in answer"
cost = "focused-test"
timeout_sec = 60
required = true
"#,
        )?;
        run_offline_cargo_proof(dir, &config)?;
        let out = dir.join("packet");
        let proof = read_json(&out.join("review/proof_receipts.json"))?;
        let attempt = &proof[0];
        assert_eq!(attempt["commands"][0]["exit_code"], 0, "{proof}");
        let result = json_str_field(attempt, "result")?;
        outcomes.push(result.to_owned());
        if result == "discriminating" {
            let baseline = &attempt["commands"][1];
            assert_eq!(baseline["exit_code"], 101);
            let output = fs::read_to_string(out.join(json_str_field(baseline, "stdout")?))?;
            assert!(
                output.contains("pins_43")
                    && output.contains("left: 42")
                    && output.contains("right: 43"),
                "{output}"
            );
            let patch = fs::read_to_string(out.join(format!(
                "proof/{}/base-plus-tests/base-plus-tests.patch",
                json_str_field(attempt, "id")?
            )))?;
            assert!(
                patch.contains("pins_43") && !patch.contains("+    43"),
                "{patch}"
            );
            for script in [
                "reconcile-task-projections.py",
                "verify-bun-review-artifacts.py",
            ] {
                finalized_outcome::verify(&out, script, true)?;
            }
        }
    }
    assert_eq!(outcomes, ["discriminating", "discriminating"]);
    Ok(())
}

#[test]
fn raw_c_string_data_cannot_be_transplanted_as_a_test() -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let repo = dir.join("repo");
    write_file(&repo.join(".gitignore"), "/target/\n")?;
    write_file(
        &repo.join("Cargo.toml"),
        "[package]\nname = \"text\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )?;
    write_file(
        &repo.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"text\"\nversion = \"0.1.0\"\n",
    )?;
    init_minimal_repo(&repo)?;
    // Both real revisions pass. Only importing new production data without
    // the new answer makes this unchanged test fail on the baseline.
    let base = r###"pub fn answer() -> usize {
    42
}

pub const TEXT: &std::ffi::CStr = cr#"
"
fn fixture() {
    42
}
"
"#;

#[test]
fn regression() {
    if TEXT.to_string_lossy().contains("not_a_test") {
        assert_eq!(answer(), 43);
    }
}
"###;
    let head = base.replacen("    42", "    43", 1).replace(
        "    42\n}\n",
        "    42\n}\n\n#[test]\nfn not_a_test() {\n}\n",
    );
    for (label, source) in [("base text", base), ("new text", head.as_str())] {
        write_file(&repo.join("src/lib.rs"), source)?;
        run(&repo, "git", &["add", "."])?;
        run(&repo, "git", &["commit", "-m", label])?;
    }
    let config = dir.join("config.toml");
    write_file(
        &config,
        r#"profile = "gh-runner-full"
[repo]
kind = "rust"
ledger = ""
[[proof.required]]
id = "text"
languages = ["rust"]
diff_classes = ["all"]
command = "cargo test --locked --offline --lib regression -- --exact"
reason = "Check the unmodified test with the actual baseline data"
cost = "focused-test"
timeout_sec = 60
required = true
"#,
    )?;
    run_offline_cargo_proof(dir, &config)?;
    let out = dir.join("packet");
    let proof = read_json(&out.join("review/proof_receipts.json"))?;
    let row = &proof[0];
    assert_eq!(row["result"], "non_discriminating", "{row}");
    for side in [0, 1] {
        assert_eq!(row["commands"][side]["exit_code"], 0);
    }
    let id = json_str_field(row, "id")?;
    assert!(
        !out.join(format!("proof/{id}/base-plus-tests/base-plus-tests.patch"))
            .exists()
    );
    assert_eq!(
        read_json(&out.join("review/finalized_outcome.json"))?["ci_evidence_result"],
        "not_proven"
    );
    for script in [
        "reconcile-task-projections.py",
        "verify-bun-review-artifacts.py",
    ] {
        finalized_outcome::verify(&out, script, true)?;
    }
    Ok(())
}

#[test]
fn a_shadowed_test_attribute_cannot_supply_the_baseline_fix() -> Result<()> {
    check_shadowed_test(false)
}

#[test]
fn an_overlapping_case_cannot_replace_a_missing_inserted_baseline_test() -> Result<()> {
    check_shadowed_test(true)
}

fn check_shadowed_test(only_on_base: bool) -> Result<()> {
    let _guard = cli_subprocess_test_lock()?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let repo = dir.join("repo");
    write_file(&repo.join(".gitignore"), "/target/\n")?;
    write_file(
        &repo.join("Cargo.toml"),
        "[package]\nname=\"alias\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[dependencies]\nshadow={path=\"shadow\"}\n",
    )?;
    write_file(
        &repo.join("shadow/Cargo.toml"),
        "[package]\nname=\"shadow\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[lib]\nproc-macro=true\n",
    )?;
    write_file(
        &repo.join("shadow/src/lib.rs"),
        "use proc_macro::TokenStream;\n#[proc_macro_attribute]\npub fn identity(_: TokenStream, item: TokenStream) -> TokenStream { item }\n",
    )?;
    init_minimal_repo(&repo)?;
    run(&repo, "cargo", &["generate-lockfile", "--offline"])?;
    let base = r#"use shadow::identity as test;
use fallback::*;

pub fn answer() -> usize {
    42
}

mod fallback {
    pub fn ordinary() {}
}

mod checks {
    #[test]
    fn ordinary_control() { super::ordinary(); }
}
"#;
    let mut head = base.replace("    42", "    43").replace(
        "\nmod checks {",
        "\n#[test]\nfn ordinary() {\n    assert_eq!(answer(), 43);\n}\n\nmod checks {",
    );
    if only_on_base {
        head = head.replace("use shadow::identity as test;\n", "");
    }
    for (label, source) in [("fallback", base), ("override", head.as_str())] {
        write_file(&repo.join("src/lib.rs"), source)?;
        run(&repo, "git", &["add", "."])?;
        run(&repo, "git", &["commit", "-m", label])?;
    }
    let config = dir.join("config.toml");
    write_file(
        &config,
        r#"profile = "gh-runner-full"
[repo]
kind = "rust"
ledger = ""
[[proof.required]]
id = "ordinary"
languages = ["rust"]
diff_classes = ["all"]
command = "cargo test --locked --offline --lib ordinary"
reason = "Observe the selected test without replacing its implementation"
cost = "focused-test"
timeout_sec = 60
required = true
"#,
    )?;
    run_offline_cargo_proof(dir, &config)?;
    let out = dir.join("packet");
    let proof = read_json(&out.join("review/proof_receipts.json"))?;
    let row = &proof[0];
    assert_eq!(row["commands"][0]["exit_code"], 0, "{row}");
    let passed = fs::read_to_string(out.join(json_str_field(&row["commands"][0], "stdout")?))?;
    assert!(
        passed.contains("test checks::ordinary_control ... ok"),
        "{passed}"
    );
    assert_eq!(passed.contains("test ordinary ... ok"), only_on_base);
    if row["result"] == "discriminating" {
        let failed = fs::read_to_string(out.join(json_str_field(&row["commands"][1], "stdout")?))?;
        anyhow::bail!("credited an unrelated baseline case {failed}");
    }
    assert_eq!(row["result"], "base_patch_failed", "{row}");
    assert_eq!(row["commands"][1]["status"], "skipped");
    let id = json_str_field(row, "id")?;
    assert!(
        !out.join(format!("proof/{id}/base-plus-tests/base-plus-tests.patch"))
            .exists()
    );
    for script in [
        "reconcile-task-projections.py",
        "verify-bun-review-artifacts.py",
    ] {
        finalized_outcome::verify(&out, script, true)?;
    }
    Ok(())
}
