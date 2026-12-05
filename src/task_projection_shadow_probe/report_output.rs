//! Shadow-only canonical output adapter, independent of current/legacy reports.
//! The packet directory must stay stable during read/replace; portable metadata
//! checks are not a substitute for directory custody. Nothing calls this in the CLI.
use serde_json::Value;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const SCHEMA: &str = "ub-review.task_projection_reconciliation.v1";
const NAME: &str = "task_projection_reconciliation.json";
const LIMIT: usize = 512 * 1024;

type ActionResult<T> = io::Result<T>;
fn reject(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum OutputMode {
    ReadOnly,
    Replace,
}

struct BoundedBytes(Vec<u8>);
impl Write for BoundedBytes {
    fn write(&mut self, bytes: &[u8]) -> ActionResult<usize> {
        if bytes.len() > LIMIT.saturating_sub(self.0.len()) {
            return Err(reject("reconciliation report exceeds its byte limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> ActionResult<()> {
        Ok(())
    }
}

pub(super) fn canonical(mut report: Value) -> ActionResult<Vec<u8>> {
    report.sort_all_objects();
    let mut bytes = BoundedBytes(Vec::new());
    serde_json::to_writer(&mut bytes, &report).map_err(io::Error::other)?;
    bytes.write_all(b"\n")?;
    Ok(bytes.0)
}

pub(super) fn receipt_exit(report: &Value) -> ActionResult<u8> {
    if report["schema"] != SCHEMA || report["authority"] != "shadow-only" {
        return Err(reject("not a shadow projection report"));
    }
    let status = match report["status"].as_str() {
        Some("coherent") => 0,
        Some("contradictory" | "unverifiable") => 1,
        _ => return Err(reject("unknown shadow reconciliation status")),
    };
    match report["input_unavailable"].as_bool() {
        Some(true) => Ok(2),
        Some(false) => Ok(status),
        None => Err(reject("missing input availability")),
    }
}

struct Destination {
    directory: PathBuf,
    target: PathBuf,
}
impl Destination {
    fn new(root: &Path) -> Self {
        let directory = root.join("review");
        let target = directory.join(NAME);
        Self { directory, target }
    }

    fn checked_exists(path: &Path, directory: bool) -> ActionResult<bool> {
        match path.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => Err(reject("symlink report path")),
            Ok(meta) if (directory && meta.is_dir()) || (!directory && meta.is_file()) => Ok(true),
            Ok(_) => Err(reject("unexpected report path type")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn invalidate_old(&self) -> ActionResult<()> {
        if Self::checked_exists(&self.directory, true)?
            && Self::checked_exists(&self.target, false)?
        {
            fs::remove_file(&self.target)?;
        }
        Ok(())
    }

    fn publish(
        &self,
        bytes: &[u8],
        before_rename: impl FnOnce() -> ActionResult<()>,
    ) -> ActionResult<()> {
        if !Self::checked_exists(&self.directory, true)? {
            fs::create_dir(&self.directory)?;
        }
        // Revalidate after the producer, then write beside the final file so
        // persistence uses one filesystem. NamedTempFile cleans on errors.
        Self::checked_exists(&self.target, false)?;
        let mut staged = tempfile::Builder::new()
            .prefix(".task-projections-")
            .tempfile_in(&self.directory)?;
        staged.write_all(bytes)?;
        staged.as_file().sync_all()?;
        before_rename()?;
        staged.persist(&self.target).map_err(|e| e.error)?;
        Ok(())
    }
}

pub(super) fn execute(
    root: &Path,
    mode: OutputMode,
    stdout: &mut impl Write,
    produce: impl FnOnce() -> ActionResult<Value>,
    before_rename: impl FnOnce() -> ActionResult<()>,
) -> ActionResult<u8> {
    let root = root.canonicalize()?;
    if !root.is_dir() {
        return Err(reject("packet root not a directory"));
    }
    let destination = Destination::new(&root);
    if mode == OutputMode::Replace {
        destination.invalidate_old()?;
    }
    let report = produce()?;
    let code = receipt_exit(&report)?;
    let bytes = canonical(report)?;
    if mode == OutputMode::Replace {
        destination.publish(&bytes, before_rename)?;
    }
    stdout.write_all(&bytes)?;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;

    const STALE: &[u8] = b"{\"schema\":\"older\",\"status\":\"coherent\"}\n";
    #[derive(Deserialize)]
    struct Expect {
        status: u8,
        bytes: usize,
        sha256: String,
        terminal_report: bool,
    }

    #[test]
    #[ignore = "requires independently prepared UB_OUTPUT_CASES corpus"]
    fn output_boundary_matches_existing_cli_current_and_legacy() -> anyhow::Result<()> {
        let manifest = PathBuf::from(std::env::var("UB_OUTPUT_CASES")?);
        let corpus = manifest
            .parent()
            .ok_or_else(|| anyhow::anyhow!("missing corpus"))?;
        let cases: BTreeMap<String, Expect> = serde_json::from_slice(&fs::read(&manifest)?)?;
        assert_eq!(cases.len(), 9);
        for (case, expected) in cases {
            let expected_output = fs::read(corpus.join(format!("{case}.json")))?;
            assert_eq!(expected_output.len(), expected.bytes, "{case}");
            assert_eq!(
                format!("{:x}", Sha256::digest(&expected_output)),
                expected.sha256,
                "{case}"
            );
            for mode in [OutputMode::ReadOnly, OutputMode::Replace] {
                let temp = tempfile::tempdir()?;
                let destination = Destination::new(temp.path());
                fs::create_dir(&destination.directory)?;
                fs::write(&destination.target, STALE)?;
                let mut output = vec![];
                let build = || {
                    if !expected.terminal_report {
                        return Err(reject("producer could not report"));
                    }
                    // Current projections are fixture inputs to this output
                    // slice, not independently produced Rust current reports.
                    if case == "retained-921" || case == "legacy-no-artifacts" {
                        let bytes = super::super::legacy_incidents::inspect(&corpus.join(&case))
                            .map_err(|e| io::Error::other(format!("{e:?}")))?;
                        return serde_json::from_slice(&bytes).map_err(io::Error::other);
                    }
                    serde_json::from_slice(&expected_output).map_err(io::Error::other)
                };
                let actual = execute(temp.path(), mode, &mut output, build, || Ok(()));
                assert_eq!(actual.is_ok(), expected.terminal_report, "{case} {mode:?}");
                assert_eq!(actual.unwrap_or(2), expected.status, "{case} {mode:?}");
                assert_eq!(output, expected_output, "{case} {mode:?}");
                match (mode, expected.terminal_report) {
                    (OutputMode::ReadOnly, _) => assert_eq!(fs::read(&destination.target)?, STALE),
                    (OutputMode::Replace, true) => {
                        assert_eq!(fs::read(&destination.target)?, output)
                    }
                    (OutputMode::Replace, false) => assert!(
                        !destination.target.exists(),
                        "{case}: stale report survived terminal producer failure"
                    ),
                }
            }
        }
        Ok(())
    }

    #[test]
    fn report_budget_includes_newline_and_rejects_authority_drift() -> anyhow::Result<()> {
        let prefix_bytes = canonical(json!(""))?.len();
        let report = json!("x".repeat(LIMIT - prefix_bytes));
        assert_eq!(canonical(report)?.len(), LIMIT);
        assert!(canonical(json!("x".repeat(LIMIT - prefix_bytes + 1))).is_err());
        assert!(receipt_exit(&json!({"schema":SCHEMA,"authority":"gate","status":"coherent","input_unavailable":false})).is_err());
        assert!(receipt_exit(&json!({"schema":SCHEMA,"authority":"shadow-only","status":"coherent","input_unavailable":0})).is_err());
        Ok(())
    }

    #[test]
    fn failed_rename_stage_cannot_leave_stale_authority_or_temporary_file() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let destination = Destination::new(temp.path());
        fs::create_dir(&destination.directory)?;
        fs::write(&destination.target, STALE)?;
        let mut output = vec![];
        let result = execute(
            temp.path(),
            OutputMode::Replace,
            &mut output,
            || {
                Ok(
                    json!({"schema":SCHEMA,"authority":"shadow-only","status":"unverifiable","input_unavailable":false}),
                )
            },
            || {
                assert!(!destination.target.exists());
                assert_eq!(fs::read_dir(&destination.directory)?.count(), 1);
                Err(reject("injected failure before rename"))
            },
        );
        assert!(result.is_err());
        assert!(output.is_empty());
        assert_eq!(fs::read_dir(&destination.directory)?.count(), 0);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn report_output_never_follows_parent_or_target_symlinks() -> anyhow::Result<()> {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let outside_file = outside.path().join(NAME);
        fs::write(&outside_file, b"outside unchanged")?;
        let destination = Destination::new(temp.path());
        symlink(outside.path(), &destination.directory)?;
        let mut output = vec![];
        let calls = std::cell::Cell::new(0);
        let unexpected_produce = || -> ActionResult<Value> {
            calls.set(calls.get() + 1);
            Err(reject("producer should not start"))
        };
        assert!(
            execute(
                temp.path(),
                OutputMode::Replace,
                &mut output,
                unexpected_produce,
                || Ok(())
            )
            .is_err()
        );
        fs::remove_file(&destination.directory)?;
        fs::create_dir(&destination.directory)?;
        symlink(&outside_file, &destination.target)?;
        assert!(
            execute(
                temp.path(),
                OutputMode::Replace,
                &mut output,
                unexpected_produce,
                || Ok(())
            )
            .is_err()
        );
        assert_eq!(fs::read(outside_file)?, b"outside unchanged");
        assert_eq!(calls.get(), 0, "producer must not start");
        assert!(output.is_empty());
        Ok(())
    }
}
