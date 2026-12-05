//! Bounded, cached input for a read-only task-projection shadow report.
//! The caller must hold an immutable packet directory throughout the read.
//! Portable metadata checks do not establish race-free directory custody.

use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::receipt_builders::read_prefix_with_probe;

pub(super) const FILE_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const INPUT_BYTES: u64 = 32 * 1024 * 1024;
pub(super) const INPUT_FILES: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Refusal {
    Path,
    FileType,
    FileCount,
    ByteCount,
    Io,
}

#[derive(Debug)]
enum Input {
    Missing,
    Refused(Refusal),
    Read(Vec<u8>),
}

#[derive(Debug)]
pub(super) struct PacketInput {
    root: PathBuf,
    entries: BTreeMap<String, Input>,
    observed: u64,
    limits: Limits,
}

#[derive(Debug)]
struct Limits {
    file_bytes: u64,
    input_bytes: u64,
    input_files: usize,
}

impl PacketInput {
    pub(super) fn new(root: &Path) -> io::Result<Self> {
        let root = root.canonicalize()?;
        if !root.metadata()?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "packet root is not a directory",
            ));
        }
        Ok(Self {
            root,
            entries: BTreeMap::new(),
            observed: 0,
            limits: Limits {
                file_bytes: FILE_BYTES,
                input_bytes: INPUT_BYTES,
                input_files: INPUT_FILES,
            },
        })
    }

    pub(super) fn read(&mut self, name: &str) -> Result<Option<&[u8]>, Refusal> {
        if !self.entries.contains_key(name) {
            if self.entries.len() >= self.limits.input_files {
                return Err(Refusal::FileCount);
            }
            let input = self.read_once(name).unwrap_or_else(Input::Refused);
            self.entries.insert(name.to_owned(), input);
        }
        match self.entries.get(name) {
            Some(Input::Read(bytes)) => Ok(Some(bytes)),
            Some(Input::Missing) => Ok(None),
            Some(Input::Refused(reason)) => Err(*reason),
            None => Err(Refusal::Io),
        }
    }

    // Replay and report evidence share these exact cached bytes. This is
    // intentionally a read-only iterator rather than a second file traversal.
    pub(super) fn cached_evidence(
        &self,
    ) -> impl Iterator<Item = (&str, Result<Option<&[u8]>, Refusal>)> {
        self.entries.iter().map(|(name, input)| {
            (
                name.as_str(),
                match input {
                    Input::Missing => Ok(None),
                    Input::Refused(reason) => Err(*reason),
                    Input::Read(bytes) => Ok(Some(bytes.as_slice())),
                },
            )
        })
    }

    fn read_once(&mut self, name: &str) -> Result<Input, Refusal> {
        let path = self.checked_path(name)?;
        let Some(path) = path else {
            return Ok(Input::Missing);
        };
        let remaining = self.limits.input_bytes.saturating_sub(self.observed);
        if remaining == 0 {
            return Err(Refusal::ByteCount);
        }
        let file = File::open(path).map_err(|_| Refusal::Io)?;
        if !file.metadata().map_err(|_| Refusal::Io)?.is_file() {
            return Err(Refusal::FileType);
        }
        let cap = remaining.min(self.limits.file_bytes);
        let bytes = read_prefix_with_probe(file, cap).map_err(|_| Refusal::Io)?;
        self.observed = self.observed.saturating_add(bytes.len() as u64);
        if bytes.len() as u64 > cap {
            return Err(Refusal::ByteCount);
        }
        Ok(Input::Read(bytes))
    }

    fn checked_path(&self, name: &str) -> Result<Option<PathBuf>, Refusal> {
        let relative = Path::new(name);
        if name.contains(['\\', ':', '\0'])
            || name.split('/').any(|part| matches!(part, "" | "." | ".."))
            || !relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(Refusal::Path);
        }
        let mut target = self.root.clone();
        let mut parts = relative.components().peekable();
        while let Some(part) = parts.next() {
            target.push(part.as_os_str());
            match target.symlink_metadata() {
                Ok(meta) if meta.file_type().is_symlink() => return Err(Refusal::Path),
                Ok(meta) if parts.peek().is_some() && !meta.is_dir() => {
                    return Err(Refusal::FileType);
                }
                Ok(meta) if parts.peek().is_none() && !meta.is_file() => {
                    return Err(Refusal::FileType);
                }
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(_) => return Err(Refusal::Io),
            }
        }
        Ok(Some(target))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn packet(root: &Path) -> io::Result<PacketInput> {
        let mut packet = PacketInput::new(root)?;
        packet.limits = Limits {
            file_bytes: 8,
            input_bytes: 16,
            input_files: 4,
        };
        Ok(packet)
    }

    #[test]
    fn aggregates_rejected_probe_and_does_not_recount_cached_input() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        for (name, data) in [
            ("a", &b"0123456789"[..]),
            ("b", b"01234567"),
            ("c", b""),
            ("d", b"12"),
        ] {
            fs::write(root.path().join(name), data)?;
        }
        let mut input = packet(root.path())?;
        assert_eq!(input.read("a"), Err(Refusal::ByteCount));
        assert_eq!(input.observed, 9);
        assert_eq!(input.read("a"), Err(Refusal::ByteCount));
        assert_eq!(input.observed, 9);
        assert_eq!(input.read("b"), Err(Refusal::ByteCount));
        assert_eq!(input.observed, 17);
        assert_eq!(input.read("c"), Err(Refusal::ByteCount));
        assert_eq!(input.observed, 17);
        assert_eq!(input.read("d"), Err(Refusal::ByteCount));
        assert_eq!(input.read("e"), Err(Refusal::FileCount));
        Ok(())
    }

    #[test]
    fn caches_exact_cap_and_absent_without_spending_either_twice() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        fs::create_dir(root.path().join("review"))?;
        fs::write(root.path().join("review/snapshot"), b"12345678")?;
        let mut input = packet(root.path())?;
        assert_eq!(input.read("review/snapshot"), Ok(Some(&b"12345678"[..])));
        assert_eq!(input.read("review/snapshot"), Ok(Some(&b"12345678"[..])));
        assert_eq!(input.read("review/missing"), Ok(None));
        assert_eq!(input.read("review/missing"), Ok(None));
        assert_eq!(input.observed, 8);
        assert_eq!(input.entries.len(), 2);
        assert_eq!(input.read("review"), Err(Refusal::FileType));
        assert_eq!(
            input.read("review/snapshot/nonchild"),
            Err(Refusal::FileType)
        );
        assert_eq!(input.read("other"), Err(Refusal::FileCount));
        Ok(())
    }

    #[test]
    fn rejects_noncanonical_names_before_filesystem_access() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let mut input = PacketInput::new(root.path())?;
        for name in [
            "",
            "/needle",
            "./needle",
            "review//needle",
            "review/../needle",
            "review/needle/",
            "review\\needle",
            "C:needle",
            "nul\0tail",
        ] {
            assert_eq!(input.read(name), Err(Refusal::Path), "{name:?}");
        }
        assert_eq!(input.observed, 0);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn refuses_static_links_in_leaf_and_parent_components() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        fs::create_dir(root.path().join("review"))?;
        std::os::unix::fs::symlink(root.path().join("review"), root.path().join("alias"))?;
        std::os::unix::fs::symlink(root.path().join("missing"), root.path().join("broken"))?;
        let mut input = PacketInput::new(root.path())?;
        assert_eq!(input.read("alias/file"), Err(Refusal::Path));
        assert_eq!(input.read("broken"), Err(Refusal::Path));
        assert_eq!(input.observed, 0);
        Ok(())
    }
}
