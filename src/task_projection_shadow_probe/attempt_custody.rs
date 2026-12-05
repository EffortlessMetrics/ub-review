//! Verify independently issued runner handoff records against a pinned attempt.
//! This prototype cannot attest who launched a process. The expected packet
//! and producer digests must come from the runner's own custody. Hence the
//! nested report remains explicitly a caller-supplied observation.
use super::{PacketInput, admission_revision, current_metadata, strict_json, transition_receipt};
use crate::{RevisionRef, receipt_builders::read_prefix_with_probe};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io,
    path::Path,
};

const SCOPE_SCHEMA: &str = "ub-review.projection_attempt_scope.v1";
const CAPTURE_SCHEMA: &str = "ub-review.projection_attempt_capture.v1";
const RECEIPT_SCHEMA: &str = "ub-review.projection_attempt_observation.v1";
const METADATA_LIMIT: u64 = 8192;
const STDOUT_LIMIT: u64 = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    run_id: u64,
    attempt: u32,
    checkout_oid: String,
    packet_sha256: String,
    revision: RevisionRef,
}

impl Scope {
    fn valid(&self) -> bool {
        self.run_id > 0
            && self.attempt > 0
            && matches!(self.checkout_oid.len(), 40 | 64)
            && self.checkout_oid.bytes().any(|b| b != b'0')
            && hex(&self.checkout_oid, self.checkout_oid.len())
            && hex(&self.packet_sha256, 64)
            && self.revision.validate().is_ok()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    schema: String,
    scope: Scope,
    python_sha256: String,
    rust_sha256: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Producer {
    PythonWriter,
    RustReadOnly,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProducerCapture {
    schema: String,
    scope: Scope,
    producer: Producer,
    producer_sha256: String,
    stdout_sha256: String,
    stdout_bytes: u64,
    exit: u8,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Failure {
    InvalidAttempt,
    DifferentAdmission,
    DifferentPacket,
    UnavailableCapture,
    DifferentAttempt,
    DifferentProducer,
    DifferentStdout,
}

#[derive(Serialize)]
struct Receipt {
    schema: &'static str,
    authority: &'static str,
    provenance: &'static str,
    status: &'static str,
    failure: Option<Failure>,
    report: Option<transition_receipt::Receipt>,
}

fn hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn read(root: &Path, name: &str, limit: u64) -> Result<Vec<u8>, Failure> {
    let path = root.join(name);
    let stat = fs::symlink_metadata(&path).map_err(|_| Failure::UnavailableCapture)?;
    if !stat.is_file() || stat.len() > limit {
        return Err(Failure::UnavailableCapture);
    }
    let f = File::open(path).map_err(|_| Failure::UnavailableCapture)?;
    let bytes = read_prefix_with_probe(f, limit).map_err(|_| Failure::UnavailableCapture)?;
    if u64::try_from(bytes.len()).map_or(true, |n| n > limit) {
        return Err(Failure::UnavailableCapture);
    }
    Ok(bytes)
}

fn capture<'a>(
    expected: &Expected,
    meta: &ProducerCapture,
    producer: Producer,
    stdout: &'a [u8],
) -> Result<transition_receipt::Capture<'a>, Failure> {
    if meta.schema != CAPTURE_SCHEMA || meta.scope != expected.scope {
        return Err(Failure::DifferentAttempt);
    }
    let expected_sha = match producer {
        Producer::PythonWriter => &expected.python_sha256,
        Producer::RustReadOnly => &expected.rust_sha256,
    };
    if meta.producer != producer || &meta.producer_sha256 != expected_sha {
        return Err(Failure::DifferentProducer);
    }
    if u64::try_from(stdout.len()).ok() != Some(meta.stdout_bytes)
        || meta.stdout_bytes > STDOUT_LIMIT
        || meta.stdout_sha256 != format!("{:x}", Sha256::digest(stdout))
    {
        return Err(Failure::DifferentStdout);
    }
    Ok(transition_receipt::Capture::Completed {
        exit: meta.exit,
        stdout,
    })
}

fn evaluate(
    expected: &Expected,
    admitted: &RevisionRef,
    python_meta: &ProducerCapture,
    python: &[u8],
    rust_meta: &ProducerCapture,
    rust: &[u8],
) -> Result<transition_receipt::Receipt, Failure> {
    if expected.schema != SCOPE_SCHEMA
        || !expected.scope.valid()
        || !hex(&expected.python_sha256, 64)
        || !hex(&expected.rust_sha256, 64)
    {
        return Err(Failure::InvalidAttempt);
    }
    if &expected.scope.revision != admitted {
        return Err(Failure::DifferentAdmission);
    }
    let python = capture(expected, python_meta, Producer::PythonWriter, python)?;
    let rust = capture(expected, rust_meta, Producer::RustReadOnly, rust)?;
    Ok(transition_receipt::compare(Some(admitted), python, rust))
}

fn packet_digest(packet: &Path) -> Result<String, Failure> {
    let root = packet
        .canonicalize()
        .map_err(|_| Failure::DifferentPacket)?;
    if !root.is_dir() || root != packet {
        return Err(Failure::DifferentPacket);
    }
    let mut input = PacketInput::new(&root).map_err(|_| Failure::DifferentPacket)?;
    let mut paths: Vec<_> = current_metadata::review_projection_paths()
        .map(str::to_owned)
        .collect();
    paths.extend(current_metadata::sensor_paths(&root).map_err(|_| Failure::DifferentPacket)?);
    paths.sort_unstable();
    paths.dedup();
    let mut digest = Sha256::new();
    digest.update(b"ub-review.projection_attempt.packet.v1\0");
    for path in paths {
        digest.update(
            u64::try_from(path.len())
                .map_err(|_| Failure::DifferentPacket)?
                .to_be_bytes(),
        );
        digest.update(path.as_bytes());
        match input.read(&path).map_err(|_| Failure::DifferentPacket)? {
            Some(bytes) => {
                digest.update([1]);
                digest.update(
                    u64::try_from(bytes.len())
                        .map_err(|_| Failure::DifferentPacket)?
                        .to_be_bytes(),
                );
                digest.update(Sha256::digest(bytes));
            }
            None => digest.update([0]),
        }
    }
    Ok(format!("{:x}", digest.finalize()))
}

pub(super) fn snapshot(packet: &Path, mut out: impl io::Write) -> io::Result<u8> {
    let digest = packet_digest(packet).map_err(|_| io::Error::other("packet unavailable"))?;
    writeln!(out, "{digest}")?;
    out.flush()?;
    Ok(0)
}

fn observe_from(
    expectation: &Path,
    directory: &Path,
    packet: &Path,
) -> Result<transition_receipt::Receipt, Failure> {
    // Caller pins the expectation independently of side outputs. Canonical
    // directory checks defend accidental path reuse, not a concurrent
    // same-user adversary. Recompute the actual bounded packet digest against
    // the runner's independent expectation before and after the capture reads.
    if !directory.is_absolute()
        || directory.canonicalize().ok().as_deref() != Some(directory)
        || !directory.is_dir()
        || !expectation.is_absolute()
        || expectation.canonicalize().ok().as_deref() != Some(expectation)
        || expectation.starts_with(directory)
    {
        return Err(Failure::InvalidAttempt);
    }
    let expected_dir = expectation.parent().ok_or(Failure::InvalidAttempt)?;
    let expected_name = expectation
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(Failure::InvalidAttempt)?;
    let expected: Expected =
        strict_json::decode(&read(expected_dir, expected_name, METADATA_LIMIT)?)
            .map_err(|_| Failure::InvalidAttempt)?;
    if packet_digest(packet)? != expected.scope.packet_sha256 {
        return Err(Failure::DifferentPacket);
    }
    let admit = admission_revision(packet).ok_or(Failure::DifferentAdmission)?;
    let py_meta = strict_json::decode(&read(directory, "python.json", METADATA_LIMIT)?)
        .map_err(|_| Failure::UnavailableCapture)?;
    let rs_meta = strict_json::decode(&read(directory, "rust.json", METADATA_LIMIT)?)
        .map_err(|_| Failure::UnavailableCapture)?;
    let report = evaluate(
        &expected,
        &admit,
        &py_meta,
        &read(directory, "python.stdout", STDOUT_LIMIT)?,
        &rs_meta,
        &read(directory, "rust.stdout", STDOUT_LIMIT)?,
    )?;
    if packet_digest(packet)? != expected.scope.packet_sha256 {
        return Err(Failure::DifferentPacket);
    }
    Ok(report)
}

pub(super) fn observe(
    expectation: &Path,
    directory: &Path,
    packet: &Path,
    mut out: impl io::Write,
) -> io::Result<u8> {
    let (status, failure, report) = match observe_from(expectation, directory, packet) {
        Ok(report) => ("handoff_consistent", None, Some(report)),
        Err(failure) => ("unavailable", Some(failure), None),
    };
    let row = Receipt {
        schema: RECEIPT_SCHEMA,
        authority: "shadow-only",
        provenance: "runner_supplied_handoff_observation",
        status,
        failure,
        report,
    };
    serde_json::to_writer(&mut out, &row).map_err(io::Error::other)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expected() -> Expected {
        Expected {
            schema: SCOPE_SCHEMA.into(),
            scope: Scope {
                run_id: 444,
                attempt: 2,
                checkout_oid: "a".repeat(40),
                packet_sha256: "b".repeat(64),
                revision: RevisionRef {
                    digest: "c".repeat(64),
                    semantics: "merge_result".into(),
                    reviewed_commit: "a".repeat(40),
                },
            },
            python_sha256: "d".repeat(64),
            rust_sha256: "e".repeat(64),
        }
    }

    fn meta(expect: &Expected, producer: Producer, stdout: &[u8]) -> ProducerCapture {
        ProducerCapture {
            schema: CAPTURE_SCHEMA.into(),
            scope: expect.scope.clone(),
            producer,
            producer_sha256: match producer {
                Producer::PythonWriter => expect.python_sha256.clone(),
                Producer::RustReadOnly => expect.rust_sha256.clone(),
            },
            stdout_sha256: format!("{:x}", Sha256::digest(stdout)),
            stdout_bytes: stdout.len() as u64,
            exit: 2,
        }
    }

    #[test]
    fn same_shutdown_status_still_keeps_the_nested_report_unavailable() -> anyhow::Result<()> {
        let e = expected();
        let a = meta(&e, Producer::PythonWriter, b"");
        let b = meta(&e, Producer::RustReadOnly, b"");
        let nested = evaluate(&e, &e.scope.revision, &a, b"", &b, b"")
            .map_err(|f| anyhow::anyhow!("{f:?}"))?;
        let nested = serde_json::to_value(nested)?;
        assert_eq!(nested["comparison"], "unavailable");
        assert_eq!(nested["capture_scope"], "caller_supplied_observation");
        Ok(())
    }

    #[test]
    fn rejects_adjacent_attempt_even_at_exact_same_revision() {
        let e = expected();
        let a = meta(&e, Producer::PythonWriter, b"report");
        let mut b = meta(&e, Producer::RustReadOnly, b"report");
        b.scope.attempt = 1;
        assert!(matches!(
            evaluate(&e, &e.scope.revision, &a, b"report", &b, b"report"),
            Err(Failure::DifferentAttempt)
        ));
        b.scope = e.scope.clone();
        b.scope.packet_sha256 = "f".repeat(64);
        assert!(matches!(
            evaluate(&e, &e.scope.revision, &a, b"report", &b, b"report"),
            Err(Failure::DifferentAttempt)
        ));
    }

    #[test]
    fn swapped_and_unpinned_producers_never_supply_a_comparison() {
        let e = expected();
        let a = meta(&e, Producer::PythonWriter, b"report");
        assert!(matches!(
            evaluate(&e, &e.scope.revision, &a, b"report", &a, b"report"),
            Err(Failure::DifferentProducer)
        ));
        let mut b = meta(&e, Producer::RustReadOnly, b"report");
        b.producer_sha256 = "1".repeat(64);
        assert!(matches!(
            evaluate(&e, &e.scope.revision, &a, b"report", &b, b"report"),
            Err(Failure::DifferentProducer)
        ));
    }

    #[test]
    fn replaces_neither_expected_scope_nor_actual_stdout() {
        let e = expected();
        let a = meta(&e, Producer::PythonWriter, b"report");
        let b = meta(&e, Producer::RustReadOnly, b"report");
        let mut admitted = e.scope.revision.clone();
        admitted.reviewed_commit = "2".repeat(40);
        assert!(matches!(
            evaluate(&e, &admitted, &a, b"report", &b, b"report"),
            Err(Failure::DifferentAdmission)
        ));
        assert!(matches!(
            evaluate(&e, &e.scope.revision, &a, b"report", &b, b"Report"),
            Err(Failure::DifferentStdout)
        ));
    }
}
