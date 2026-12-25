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
