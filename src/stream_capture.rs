//! Bounded evidence for one physical process stream (#1279).
//!
//! Raw head and tail bytes are concatenated without a sentinel. The elision
//! is a separate record so it cannot be mistaken for child output. At most
//! `limit` bytes are held for retention, plus fixed-size digest/decode state
//! and one read buffer. Only that excerpt goes to disk. The caller owns a
//! private attempt directory and decides what truncation means for evidence.
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::num::NonZeroU32;
use std::path::Path;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{RevisionRef, receipt_json, sha256_hex, task_ledger::TaskId};

const CHUNK: usize = 16 * 1024;
const MAX_BYTES: u64 = u64::MAX / 8;
const SCHEMA: &str = "ub-review.stream-capture.v1";
const POLICY: &str = "head-ceil-tail-floor.v1";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Stream {
    Stdout,
    Stderr,
}

/// All bindings come from the admitted invocation. Child ordinals distinguish
/// multiple subprocesses of the same task without adding a second task.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CaptureSpec {
    pub(crate) revision: RevisionRef,
    pub(crate) task: TaskId,
    pub(crate) source: String,
    pub(crate) attempt: NonZeroU32,
    pub(crate) child: Option<NonZeroU32>,
    pub(crate) stream: Stream,
    pub(crate) file: String,
    pub(crate) limit: usize,
}

impl CaptureSpec {
    fn validate(&self) -> Result<&Self> {
        self.revision.validate()?;
        ensure!(
            TaskId::parse(self.task.as_str())? == self.task,
            "invalid capture task"
        );
        ensure!(
            !self.source.is_empty()
                && self.source.trim() == self.source
                && !self.source.chars().any(char::is_control),
            "invalid capture source"
        );
        // Keep evidence names relative and temporary names disjoint. Names
        // may also be e.g. version.stderr.txt or exposure-gaps.ripr.stdout.
        ensure!(
            self.file.starts_with(|c: char| c.is_ascii_alphanumeric())
                && self
                    .file
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                && !self.file.ends_with('.'),
            "invalid capture file"
        );
        Ok(self)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Decode {
    Utf8,
    InvalidUtf8,
    Incomplete,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Failure {
    Read,
    SizeOverflow,
    Allocation,
    Create,
    Write,
    Publish,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CaptureResult {
    Published {
        retained_bytes: usize,
        head_bytes: usize,
        tail_bytes: usize,
        retained_sha256: String,
    },
    Failed {
        stage: Failure,
        cleanup_failed: bool,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StreamReceipt {
    schema: String,
    policy: String,
    pub(crate) spec: CaptureSpec,
    pub(crate) observed_bytes: u64,
    pub(crate) full_sha256: Option<String>,
    pub(crate) decode: Decode,
    pub(crate) truncated: bool,
    pub(crate) truncation_reason: Option<String>,
    pub(crate) result: CaptureResult,
}

/// A single vector. Once full, the suffix alone is a ring; on a large
/// write we can copy just the last tail's worth and reset its cursor.
struct Excerpt {
    data: Vec<u8>,
    limit: usize,
    cursor: usize,
}

impl Excerpt {
    fn new(limit: usize) -> Result<Self, Failure> {
        let mut data = Vec::new();
        data.try_reserve_exact(limit)
            .map_err(|_| Failure::Allocation)?;
        let excerpt = Self {
            data,
            limit,
            cursor: 0,
        };
        Ok(excerpt)
    }

    fn retain_chunk(&mut self, bytes: &[u8]) {
        let initial = bytes.len().min(self.limit - self.data.len());
        self.data.extend_from_slice(&bytes[..initial]);
        let rest = &bytes[initial..];
        let width = self.limit / 2;
        if rest.is_empty() || width == 0 {
            return;
        }
        let tail = &mut self.data[self.limit - width..];
        if rest.len() >= width {
            tail.copy_from_slice(&rest[rest.len() - width..]);
            self.cursor = 0;
            return;
        }
        let first = (width - self.cursor).min(rest.len());
        tail[self.cursor..self.cursor + first].copy_from_slice(&rest[..first]);
        tail[..rest.len() - first].copy_from_slice(&rest[first..]);
        self.cursor = (self.cursor + rest.len()) % width;
    }

    fn finish(mut self) -> Vec<u8> {
        if self.cursor != 0 {
            self.data[self.limit.div_ceil(2)..].rotate_left(self.cursor);
        }
        self.data
    }
}

/// Track a split code point independently of the retained head/tail. In
/// particular, concatenating the excerpt may make valid text invalid or
/// make invalid text look valid.
struct Drain {
    observed: u64,
    digest: Sha256,
    excerpt: Result<Excerpt, Failure>,
}

impl Drain {
    fn new(limit: usize) -> Self {
        Self {
            observed: 0,
            digest: Sha256::new(),
            excerpt: Excerpt::new(limit),
        }
    }

    fn read_all(&mut self, mut reader: impl Read) -> Result<Decode, Failure> {
        let mut buf = [0; CHUNK + 3];
        let mut pending = 0;
        let mut valid = true;
        loop {
            let read = reader.read(&mut buf[pending..pending + CHUNK]);
            if read
                .as_ref()
                .is_err_and(|err| err.kind() == io::ErrorKind::Interrupted)
            {
                continue;
            }
            let next = read.map_err(|_| Failure::Read)?;
            if next == 0 {
                break;
            }
            if next > CHUNK {
                return Err(Failure::Read);
            }
            let end = next + pending;
            let bytes = &buf[pending..end];
            // SHA-256 encodes bit length in a u64. Refuse a wrap.
            self.observed = self
                .observed
                .checked_add(next as u64)
                .filter(|n| *n <= MAX_BYTES)
                .ok_or(Failure::SizeOverflow)?;
            self.digest.update(bytes);
            if let Ok(excerpt) = &mut self.excerpt {
                excerpt.retain_chunk(bytes);
            }
            pending = 0;
            if valid && let Err(error) = std::str::from_utf8(&buf[..end]) {
                valid = error.error_len().is_none();
                if valid {
                    pending = end - error.valid_up_to();
                    buf.copy_within(error.valid_up_to()..end, 0);
                }
            }
        }
        Ok(if valid && pending == 0 {
            Decode::Utf8
        } else {
            Decode::InvalidUtf8
        })
    }
}

/// The only filesystem seam. Only a file we created can be removed on
/// failure. A retry never opens an old destination or stale partial for write.
struct FileOps {
    write: fn(&mut File, &[u8]) -> io::Result<()>,
    publish: fn(&Path, &Path) -> io::Result<()>,
    remove: fn(&Path) -> io::Result<()>,
}

impl Default for FileOps {
    fn default() -> Self {
        Self {
            write: File::write_all,
            publish: |src, dst| fs::rename(src, dst),
            remove: |path| fs::remove_file(path),
        }
    }
}

fn failed(stage: Failure) -> CaptureResult {
    CaptureResult::Failed {
        stage,
        cleanup_failed: false,
    }
}

impl FileOps {
    fn store(&self, directory: &Path, name: &str, data: &[u8], truncated: bool) -> CaptureResult {
        let partial = directory.join(format!(".{name}.partial"));
        let Ok(mut file) = File::create_new(&partial) else {
            return failed(Failure::Create);
        };
        let write = data
            .chunks(CHUNK)
            .try_for_each(|bytes| (self.write)(&mut file, bytes))
            .and_then(|()| file.flush());
        drop(file);
        let published = write.map_err(|_| Failure::Write).and_then(|()| {
            (self.publish)(&partial, &directory.join(name)).map_err(|_| Failure::Publish)
        });
        if let Err(stage) = published {
            return CaptureResult::Failed {
                stage,
                cleanup_failed: (self.remove)(&partial).is_err(),
            };
        }
        let tail_bytes = if truncated { data.len() / 2 } else { 0 };
        CaptureResult::Published {
            retained_bytes: data.len(),
            head_bytes: data.len() - tail_bytes,
            tail_bytes,
            retained_sha256: sha256_hex(data),
        }
    }
}

/// Invalid bindings are rejected before reading or writing. I/O failure
/// produces a terminal observation. Even an allocation failure drains the
/// stream, and publication is attempted only after EOF.
pub(crate) fn capture(
    spec: CaptureSpec,
    directory: &Path,
    reader: impl Read,
) -> Result<StreamReceipt> {
    capture_with(spec, directory, reader, &FileOps::default())
}

fn capture_with(
    spec: CaptureSpec,
    directory: &Path,
    reader: impl Read,
    files: &FileOps,
) -> Result<StreamReceipt> {
    spec.validate()?;
    let mut state = Drain::new(spec.limit);
    let decoded = state.read_all(reader);
    let truncated = state.observed > spec.limit as u64;
    let result = decoded.and(state.excerpt).map_or_else(failed, |buffer| {
        files.store(directory, &spec.file, &buffer.finish(), truncated)
    });
    let full_sha256 = decoded
        .ok()
        .map(|_| format!("{:x}", state.digest.finalize()));
    Ok(StreamReceipt {
        schema: SCHEMA.to_owned(),
        policy: POLICY.to_owned(),
        spec,
        observed_bytes: state.observed,
        full_sha256,
        decode: decoded.unwrap_or(Decode::Incomplete),
        truncated,
        truncation_reason: truncated.then(|| "byte_limit".to_owned()),
        result,
    })
}

impl StreamReceipt {
    /// The caller supplies its own invocation and receipt pin. An excerpt
    /// alone cannot authenticate the omitted bytes of a truncated stream.
    pub(crate) fn read_checked(
        bytes: &[u8],
        expected: &CaptureSpec,
        receipt_sha256: &str,
        directory: &Path,
    ) -> Result<Self> {
        expected.validate()?;
        ensure!(
            sha256_hex(bytes) == receipt_sha256,
            "unbound capture receipt"
        );
        let wire = receipt_json::decode(bytes)?;
        let receipt: Self = serde_json::from_value(wire.clone())?;
        ensure!(
            receipt.schema == SCHEMA
                && receipt.policy == POLICY
                && receipt.spec == *expected
                && serde_json::to_value(&receipt)? == wire,
            "wrong capture schema, policy or identity"
        );
        // The overflow read itself is never counted. Even the largest
        // allowed read cannot overflow a prefix below this boundary.
        let overflow = matches!(
            receipt.result,
            CaptureResult::Failed {
                stage: Failure::SizeOverflow,
                ..
            }
        );
        ensure!(
            receipt.observed_bytes <= MAX_BYTES
                && (!overflow || receipt.observed_bytes > MAX_BYTES - CHUNK as u64),
            "impossible observed byte count"
        );
        let partial = matches!(
            receipt.result,
            CaptureResult::Failed {
                stage: Failure::Read | Failure::SizeOverflow,
                ..
            }
        );
        let truncated = receipt.observed_bytes > expected.limit as u64;
        ensure!(
            receipt.truncated == truncated
                && receipt.truncation_reason.as_deref() == truncated.then_some("byte_limit")
                && (receipt.decode == Decode::Incomplete) == partial
                && receipt.full_sha256.is_none() == partial
                && receipt.full_sha256.as_ref().is_none_or(|s| s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())),
            "invalid capture accounting"
        );
        if let CaptureResult::Published {
            retained_bytes,
            head_bytes,
            tail_bytes,
            retained_sha256,
        } = &receipt.result
        {
            let len = receipt.observed_bytes.min(expected.limit as u64) as usize;
            let tail = if truncated { len / 2 } else { 0 };
            ensure!(
                (*retained_bytes, *head_bytes, *tail_bytes) == (len, len - tail, tail),
                "incorrect excerpt shape"
            );
            let path = directory.join(&expected.file);
            let meta = fs::symlink_metadata(&path)?;
            ensure!(
                meta.is_file() && meta.len() == len as u64,
                "invalid excerpt file"
            );
            let mut check = Drain::new(0);
            let decode = check
                .read_all(File::open(path)?.take((len as u64).saturating_add(1)))
                .map_err(|_| anyhow::anyhow!("unreadable capture excerpt"))?;
            ensure!(
                check.observed == len as u64
                    && format!("{:x}", check.digest.finalize()) == *retained_sha256,
                "incorrect excerpt digest"
            );
            if !truncated {
                ensure!(
                    receipt.full_sha256.as_ref() == Some(retained_sha256)
                        && receipt.decode == decode,
                    "incorrect whole stream digest or decode state"
                );
            }
        } else if let CaptureResult::Failed {
            stage,
            cleanup_failed,
        } = &receipt.result
        {
            ensure!(
                !*cleanup_failed || matches!(stage, Failure::Write | Failure::Publish),
                "impossible capture cleanup failure"
            );
        }
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests;
