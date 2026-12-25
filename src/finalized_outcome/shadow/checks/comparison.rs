//! Replay the selected comparison from the physical command streams and
//! per-proof records. Rehashing a leaf in the outer inventory must never
//! detach it from the command, the admitted revision or the selected tests.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::{DiffContext, Run, Sources};
use crate::proof::{
    BASE_PLUS_TESTS_SELECTION_SCHEMA, BasePlusTestsSelection, ProofCommandSpec,
    red_green::{CargoWitness, RecordedInputs},
};

#[derive(Default)]
pub(super) struct Comparison {
    inputs: BTreeMap<String, RecordedInputs>,
    pub(super) selection: Option<BasePlusTestsSelection>,
    witnesses: BTreeMap<String, CargoWitness>,
}

// Limit the summary to conventional Rust paths. Do not echo arbitrary
// libtest display strings or filter expressions in Markdown.
fn case_segment(part: &str) -> bool {
    (part.starts_with('_') || part.as_bytes().first().is_some_and(u8::is_ascii_alphabetic))
        && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn cargo_name(name: &str) -> bool {
    (1..=80).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

// Cargo's "Running tests/x.rs" is package relative, not a Git path.
// Describe the selected target and the package only when unambiguous.
fn harness_label(argv: &[String], target: &str) -> Option<String> {
    let mut flags = argv.iter().map(String::as_str);
    let mut package = None;
    while let Some(flag) = flags.next() {
        if matches!(flag, "--") {
            break;
        }
        if matches!(flag, "--workspace") {
            return None;
        }
        let value = if matches!(flag, "-p" | "--package") {
            flags.next()?
        } else if let Some(name) = flag.strip_prefix("--package=") {
            name
        } else {
            continue;
        };
        if !cargo_name(value) || package.replace(value).is_some() {
            return None;
        }
    }
    let mut label = format!("Cargo test target `{target}`");
    if let Some(package) = package {
        label.push_str(&format!(" of package `{package}`"));
    }
    Some(label)
}

impl Comparison {
    pub(super) fn capture(
        &mut self,
        sources: &mut Sources<'_>,
        pid: &str,
        side: &str,
        execution: &Value,
    ) -> Result<()> {
        let prefix = format!("proof/{pid}/{side}");
        let base = side == "base-plus-tests";
        if let Some(expected) = execution.get("cargo_test_inputs_sha256") {
            let path = format!("{prefix}/cargo-test-inputs.json");
            let inputs: RecordedInputs = serde_json::from_slice(&sources.raw(&path)?)?;
            ensure!(
                *expected == sources.run[&path] && base == inputs.selection_sha256.is_some(),
                "changed Cargo inputs"
            );
            let stderr = format!("{prefix}/stderr.txt");
            let diagnostics = sources.raw(&stderr)?;
            inputs.bind_streams(
                &sources.run[&format!("{prefix}/stdout.txt")],
                &sources.run[&stderr],
                &diagnostics,
            )?;
            self.inputs.insert(side.to_owned(), inputs);
        }
        if base {
            let selection = format!("{prefix}/base-plus-tests-selection.json");
            let patch = format!("{prefix}/base-plus-tests.patch");
            let digest = self
                .inputs
                .get(side)
                .and_then(|i| i.selection_sha256.as_deref());
            if digest.is_some() || sources.present(&selection)? {
                let record: BasePlusTestsSelection =
                    serde_json::from_slice(&sources.raw(&selection)?)?;
                ensure!(
                    digest.is_none_or(|d| d == sources.run[&selection])
                        && record.schema == BASE_PLUS_TESTS_SELECTION_SCHEMA
                        && record.proof_id.as_deref() == Some(pid),
                    "wrong base-plus-tests selection"
                );
                if let Some(expected) = &record.patch_sha256 {
                    ensure!(
                        !sources.raw(&patch)?.is_empty() && *expected == sources.run[&patch],
                        "empty or changed base-plus-tests patch"
                    );
                }
                self.selection = Some(record);
            }
            ensure!(
                self.selection
                    .as_ref()
                    .is_some_and(|s| s.patch_sha256.is_some())
                    || !sources.present(&patch)?,
                "unexpected base-plus-tests patch"
            );
        }
        Ok(())
    }

    pub(super) fn witness(&mut self, side: &str, cases: BTreeSet<(String, String)>) {
        self.witnesses
            .insert(side.to_owned(), CargoWitness::Cases(cases));
    }

    /// A successful head alone does not establish a repair. Only describe
    /// an explicitly selected case observed in its named harness on every
    /// required side. The caller still has to verify the entire comparison.
    pub(super) fn exact_test(
        &self,
        spec: &ProofCommandSpec,
        result: &str,
    ) -> Option<(String, String)> {
        let label = crate::focused_cargo_test_target_label(&spec.argv);
        let target = label.strip_prefix("cargo-test:")?;
        let case = crate::focused_cargo_test_filter_name(&spec.argv)?;
        if !spec.argv.iter().any(|arg| arg == "--exact")
            || !cargo_name(target)
            || !(1..=128).contains(&case.len())
            || !case.split("::").all(case_segment)
        {
            return None;
        }
        let pair = (format!("tests/{target}.rs"), case);
        let observed = |side| {
            matches!(
                self.witnesses.get(side),
                Some(CargoWitness::Cases(cases)) if cases.len() == 1 && cases.contains(&pair)
            )
        };
        let required_sides = (result == "discriminating" && observed("base-plus-tests"))
            || (result == "head_failed" && self.witnesses.len() == 1);
        if !required_sides || !observed("head") {
            return None;
        }
        Some((harness_label(&spec.argv, target)?, pair.1))
    }

    pub(super) fn verify(
        mut self,
        run: &Run<'_>,
        diff: &DiffContext,
        spec: &ProofCommandSpec,
    ) -> Result<()> {
        let head = self.witnesses.get("head").context("missing head witness")?;
        let base = self
            .witnesses
            .get("base-plus-tests")
            .context("missing baseline witness")?;
        ensure!(
            base.comparable_to(head),
            "no shared passing and failing test"
        );
        let selection = self
            .selection
            .context("missing base-plus-tests selection")?;
        ensure!(
            selection.base == run.identity.base_commit()
                && selection.head == run.revision.reviewed_commit
                && selection.refusal.is_none(),
            "inapplicable base-plus-tests selection"
        );
        let mut applied = BTreeSet::new();
        for row in &selection.files {
            if row.mode != "excluded" {
                ensure!(
                    matches!(
                        row.mode.as_str(),
                        "whole-file" | "hunk-split" | "legacy-path-filter"
                    ) && applied.insert(row.path.clone()),
                    "invalid test selection"
                );
            }
        }
        ensure!(
            selection.patch_sha256.is_some() != applied.is_empty(),
            "incomplete test patch"
        );
        let Some(target) = head.integration_root() else {
            ensure!(
                self.inputs.is_empty()
                    && selection.cargo_integration.is_none()
                    && selection.cargo_test_module.is_none(),
                "unexpected Cargo integration evidence"
            );
            return Ok(());
        };
        let whole_file = |path: &str| {
            selection
                .files
                .iter()
                .any(|row| row.path == path && row.mode == "whole-file")
        };
        let scope = selection.cargo_integration.as_deref();
        let module = selection.cargo_test_module.as_deref();
        ensure!(
            head.only_harness(target)
                && base.only_harness(target)
                && whole_file(target) == diff.changed_files.iter().any(|path| path == target),
            "invalid Cargo comparison scope"
        );
        if let Some(path) = module {
            ensure!(
                scope == Some(target)
                    && whole_file(path)
                    && head.changed_test_module(spec, diff) == module
                    && base.changed_test_module(spec, diff) == module,
                "invalid Cargo module scope"
            );
        } else if let Some(scope) = scope {
            ensure!(
                scope == target && head.changed_integration_test(spec, spec, diff) == Some(target),
                "invalid Cargo integration scope"
            );
        }
        let inputs = self.inputs.remove("head").context("missing head inputs")?;
        let baseline = self
            .inputs
            .remove("base-plus-tests")
            .context("missing baseline inputs")?;
        inputs.compare(
            baseline,
            target,
            run.identity.reviewed_tree(),
            &applied,
            module,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_test_case_segment_requires_a_plain_rust_name() {
        assert!(case_segment("_core2"));
        assert!(case_segment("tests"));
        assert!(!case_segment(""));
        assert!(!case_segment("3tests"));
        assert!(!case_segment("a/b"));
        assert!(!case_segment("test`name"));
    }

    fn spec(target: &str, name: &str) -> Result<ProofCommandSpec> {
        crate::focused_cargo_test_command_spec(&format!(
            "cargo test --locked --offline --test={target} {name} -- --exact"
        ))
        .context("focused test")
    }

    #[test]
    fn exact_test_requires_the_selected_case_and_harness_on_every_side() -> Result<()> {
        let spec = spec("cli", "module::check")?;
        let cases = BTreeSet::from([("tests/cli.rs".to_owned(), "module::check".to_owned())]);
        let mut comparison = Comparison::default();
        comparison.witness("head", cases.clone());
        assert_eq!(
            comparison.exact_test(&spec, "head_failed"),
            Some((
                "Cargo test target `cli`".to_owned(),
                "module::check".to_owned()
            ))
        );
        assert_eq!(comparison.exact_test(&spec, "head_passed"), None);
        assert_eq!(comparison.exact_test(&spec, "discriminating"), None);
        for (harness, name) in [
            ("tests/other.rs", "module::check"),
            ("tests/cli.rs", "different"),
        ] {
            comparison.witness(
                "base-plus-tests",
                BTreeSet::from([(harness.to_owned(), name.to_owned())]),
            );
            assert_eq!(comparison.exact_test(&spec, "discriminating"), None);
        }
        comparison.witness("base-plus-tests", cases.clone());
        assert_eq!(
            comparison.exact_test(&spec, "discriminating"),
            Some((
                "Cargo test target `cli`".to_owned(),
                "module::check".to_owned()
            ))
        );
        let mut broad = spec.clone();
        broad.argv.truncate(broad.argv.len() - 2);
        assert_eq!(comparison.exact_test(&broad, "discriminating"), None);
        let mut multiple = cases;
        multiple.insert(("tests/other.rs".to_owned(), "module::check".to_owned()));
        comparison.witness("head", multiple);
        assert_eq!(comparison.exact_test(&spec, "discriminating"), None);
        Ok(())
    }

    #[test]
    fn harness_label_stops_at_libtest_args_and_rejects_incomplete_package_names() {
        let flags = ["--offline", "--", "-p", "ignored"].map(String::from);
        assert_eq!(
            harness_label(&flags, "check"),
            Some("Cargo test target `check`".to_owned())
        );
        let package = ["-p", "xtask", "--", "--exact"].map(String::from);
        assert_eq!(
            harness_label(&package, "check"),
            Some("Cargo test target `check` of package `xtask`".to_owned())
        );
        assert_eq!(harness_label(&["--package".into()], "check"), None);
        assert_eq!(harness_label(&["--package=".into()], "check"), None);
        assert_eq!(harness_label(&["--workspace".into()], "check"), None);
        assert_eq!(harness_label(&["-p".into(), "x".repeat(81)], "check"), None);
    }

    #[test]
    fn package_context_requires_one_short_literal_selection() -> Result<()> {
        for (flags, expected) in [
            ("-p xtask", true),
            ("--package xtask", true),
            ("--package=xtask", true),
            ("-p xtask --package=other", false),
            ("--workspace", false),
            ("-p xtask --workspace", false),
            ("--package=xtask:1.2.3", false),
        ] {
            let spec = crate::focused_cargo_test_command_spec(&format!(
                "cargo test --locked {flags} --test check same -- --exact"
            ))
            .context("package test")?;
            assert_eq!(
                harness_label(&spec.argv, "check"),
                expected.then(|| "Cargo test target `check` of package `xtask`".to_owned()),
                "{flags}"
            );
        }
        Ok(())
    }

    #[test]
    fn exact_test_keeps_short_literal_identifiers_only() -> Result<()> {
        for (target, name, show) in [
            ("a".repeat(80), "b".repeat(128), true),
            ("a".repeat(81), "b".repeat(128), false),
            ("a".repeat(80), "b".repeat(129), false),
            ("cli".to_owned(), "module:::test".to_owned(), false),
            ("cli".to_owned(), "module/path".to_owned(), false),
        ] {
            let spec = spec(&target, &name)?;
            let path = format!("tests/{target}.rs");
            let mut comparison = Comparison::default();
            comparison.witness("head", BTreeSet::from([(path.clone(), name.clone())]));
            assert_eq!(
                comparison.exact_test(&spec, "head_failed"),
                show.then_some((format!("Cargo test target `{target}`"), name))
            );
        }
        Ok(())
    }
}
