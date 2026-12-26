//! Read the bounded, fixed inventory underlying an outcome. The manifest
//! records the bytes actually decoded, never a digest supplied by a receipt.
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::sha256_hex;

const MAX_FILE: u64 = 4 * 1024 * 1024;
const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_FILES: usize = 256;
pub(super) type Digests = BTreeMap<String, String>;

pub(super) struct Sources<'a> {
    root: &'a Path,
    bytes: usize,
    pub(super) run: Digests,
    pub(super) publication: Digests,
}

fn file(root: &Path, name: &str) -> Result<Option<PathBuf>> {
    let mut path = root.to_owned();
    ensure!(
        !name.is_empty() && !name.contains(['\\', ':']),
        "invalid source path"
    );
    for part in Path::new(name).components() {
        ensure!(matches!(part, Component::Normal(_)), "unsafe source path");
        path.push(part);
        let meta = match path.symlink_metadata() {
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        ensure!(
            if path == root.join(name) {
                meta.is_file()
            } else {
                meta.is_dir()
            },
            "nonregular source {name}"
        );
    }
    Ok(Some(path))
}

pub(super) fn present(root: &Path, name: &str) -> Result<bool> {
    file(root, name).map(|path| path.is_some())
}

pub(super) fn read(root: &Path, name: &str) -> Result<Vec<u8>> {
    let path = file(root, name)?.with_context(|| format!("missing source {name}"))?;
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_FILE, "oversized source {name}");
    Ok(bytes)
}

impl<'a> Sources<'a> {
    pub(super) fn new(root: &'a Path) -> Self {
        Self {
            root,
            bytes: 0,
            run: Digests::new(),
            publication: Digests::new(),
        }
    }

    pub(super) fn present(&self, name: &str) -> Result<bool> {
        present(self.root, name)
    }

    fn load(&mut self, name: &str, publication: bool) -> Result<Vec<u8>> {
        let bytes = read(self.root, name)?;
        let hash = sha256_hex(&bytes);
        let table = if publication {
            &mut self.publication
        } else {
            &mut self.run
        };
        if let Some(previous) = table.get(name) {
            ensure!(*previous == hash, "changed source {name}");
        } else {
            table.insert(name.to_owned(), hash);
            self.bytes += bytes.len();
            ensure!(
                self.bytes <= MAX_BYTES && self.run.len() + self.publication.len() <= MAX_FILES,
                "too many finalization inputs"
            );
        }
        Ok(bytes)
    }

    // Only the two fixed diff streams can exceed the decoded-record cap.
    // Both are charged against the same total input and file budgets. The run
    // checks the original in-memory diff. Offline, reconstruct that same
    // context using only the admitted patch and the saved plan. Never
    // deserialize another copy of the (possibly large) context document.
    pub(super) fn diff_streams(
        &mut self,
        identity: &crate::revision_identity::RevisionIdentity,
        current: Option<&crate::DiffContext>,
        planned: &mut crate::DiffContext,
    ) -> Result<()> {
        const PATCH: &str = "input/diff.patch";
        const CONTEXT: &str = "input/diff-context.json";
        for path in [PATCH, CONTEXT] {
            let file = file(self.root, path)?.context("missing diff stream")?;
            let mut sha = Sha256::new();
            let mut input = File::open(file)?.take((MAX_BYTES - self.bytes) as u64 + 1);
            if path == PATCH && current.is_none() {
                self.bytes += input.read_to_string(&mut planned.patch)?;
                sha.update(planned.patch.as_bytes());
            } else {
                self.bytes += std::io::copy(&mut input, &mut sha)? as usize;
            }
            ensure!(
                self.bytes <= MAX_BYTES && self.run.len() + self.publication.len() < MAX_FILES,
                "diff exceeds finalization budget"
            );
            self.run
                .insert(path.to_owned(), format!("{:x}", sha.finalize()));
        }
        let diff = current.unwrap_or(planned);
        let mut sha = Sha256::new();
        serde_json::to_writer_pretty(&mut sha, diff)?;
        ensure!(
            identity.matches_diff_bytes(diff.patch.as_bytes())
                && self.run[PATCH] == sha256_hex(diff.patch.as_bytes())
                && self.run[CONTEXT] == format!("{:x}", sha.finalize())
                && serde_json::to_value(&diff.flags)?
                    == serde_json::to_value(crate::classify_diff(
                        &diff.changed_files,
                        &diff.patch
                    ))?,
            "changed diff stream or classification"
        );
        // Offline replay still needs these exact bytes for the selected inline anchors.
        Ok(())
    }

    pub(super) fn raw(&mut self, name: &str) -> Result<Vec<u8>> {
        self.load(name, false)
    }

    pub(super) fn json(&mut self, name: &str) -> Result<Value> {
        crate::receipt_json::decode(&self.raw(name)?).with_context(|| format!("decode {name}"))
    }

    pub(super) fn publication(&mut self, name: &str) -> Result<Value> {
        crate::receipt_json::decode(&self.load(name, true)?)
            .with_context(|| format!("decode {name}"))
    }
}

pub(super) fn remove(root: &Path, name: &str) -> Result<()> {
    if let Some(path) = file(root, name)? {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub(super) fn persist(root: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let target = root.join(name);
    let temp = format!("{name}.tmp");
    ensure!(bytes.len() as u64 <= MAX_FILE, "oversized output {name}");
    remove(root, &temp)?;
    // Refuse an existing non-file or a symlink in any component.
    file(root, name)?;
    let path = root.join(temp);
    let mut file = File::create_new(&path)?;
    file.write_all(bytes)?;
    drop(file);
    fs::rename(path, target)?;
    Ok(())
}
