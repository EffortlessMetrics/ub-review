//! Check the recorded Cargo dependency witnesses without executing anything
//! or consulting the current checkout. Keep the same harness and production
//! comparison as the broker, including a transplant on either revision.

use super::{Inputs, Observed, check, executable};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{collections::BTreeSet, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecordedInputs {
    target: String,
    pub(crate) selection_sha256: Option<String>,
    inputs: Option<Inputs>,
    production_inputs: Option<Inputs>,
    transplanted_paths: Option<Vec<String>>,
    tree: Option<String>,
    stdout_sha256: Option<String>,
    stderr_sha256: Option<String>,
}

fn valid_oid(oid: &str, width: usize) -> bool {
    oid.len() == width
        && oid
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && oid.bytes().any(|b| b != b'0')
}

fn valid_path(path: &str) -> bool {
    !path.contains(['\\', '\0'])
        && !path
            .split('/')
            .any(|s| matches!(s, "" | "." | ".." | ".git"))
}

impl RecordedInputs {
    pub(crate) fn bind_streams(
        &self,
        stdout: &str,
        stderr: &str,
        diagnostics: &[u8],
    ) -> Result<()> {
        if self.inputs.is_some() {
            ensure!(
                self.stdout_sha256.as_deref() == Some(stdout)
                    && self.stderr_sha256.as_deref() == Some(stderr),
                "Cargo comparison streams changed"
            );
            executable(&self.target, std::str::from_utf8(diagnostics)?)?;
        }
        Ok(())
    }

    fn observation(
        self,
        target: &str,
        reviewed: &str,
        applied: Option<&BTreeSet<String>>,
    ) -> Result<Observed> {
        let tree = self.tree.context("missing Cargo input tree")?;
        let harness = self.inputs.context("missing Cargo harness inputs")?;
        let production = self
            .production_inputs
            .context("missing Cargo production inputs")?;
        ensure!(
            valid_oid(&tree, reviewed.len())
                && (applied.is_some() || tree == reviewed)
                && self.target == target
                && harness.contains_key(target)
                && production.contains_key("Cargo.toml")
                && production.keys().any(|p| p.ends_with(".rs"))
                && harness
                    .iter()
                    .chain(&production)
                    .all(|(p, oid)| valid_path(p) && valid_oid(oid, tree.len())),
            "invalid Cargo comparison input"
        );

        // Manifests, features and linked local libraries affect the test even
        // when rustc lists only the test root in its own dependency rule.
        let packages = production
            .keys()
            .filter_map(|p| p.strip_suffix("/Cargo.toml"))
            .collect::<BTreeSet<_>>();
        for (p, oid) in &production {
            if matches!(
                p.as_str(),
                "Cargo.toml" | "Cargo.lock" | ".cargo/config" | ".cargo/config.toml"
            ) || Path::new(p)
                .ancestors()
                .skip(1)
                .any(|dir| dir.to_str().is_some_and(|d| packages.contains(d)))
            {
                ensure!(
                    harness.get(p) == Some(oid),
                    "unbound Cargo harness dependency"
                );
            }
        }
        let transplant = match (applied, self.transplanted_paths) {
            (None, None) => BTreeSet::new(),
            (Some(expected), Some(paths))
                if expected.iter().eq(&paths)
                    && paths
                        .iter()
                        .all(|p| valid_path(p) && !Path::new(p).ends_with("Cargo.toml")) =>
            {
                paths.into_iter().collect()
            }
            _ => anyhow::bail!("unaccounted Cargo transplant"),
        };
        Ok(Observed {
            harness,
            production,
            transplant,
        })
    }

    pub(crate) fn compare(
        self,
        base: Self,
        target: &str,
        reviewed: &str,
        applied: &BTreeSet<String>,
        module: Option<&str>,
    ) -> Result<()> {
        if let Some(module) = module {
            let blob = |side: &Self| -> Result<String> {
                let harness = side
                    .inputs
                    .as_ref()
                    .context("missing Cargo harness inputs")?;
                Ok(super::require_module(module, applied, harness)?.to_owned())
            };
            ensure!(blob(&self)? == blob(&base)?, "Cargo module input changed");
        }
        check(
            self.observation(target, reviewed, None),
            Some(base.observation(target, reviewed, Some(applied))),
        )
    }
}
