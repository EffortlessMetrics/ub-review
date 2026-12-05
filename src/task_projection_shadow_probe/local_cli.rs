//! Temporary feature-gated Linux process-boundary probe. Not an installed command.
use std::{
    env,
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    path::Path,
};

use super::{
    PacketInput, PacketKind, bind_review, current_integration, report_output, transition_receipt,
};
use crate::receipt_builders::read_prefix_with_probe;

fn report(packet: &Path, kind: PacketKind, mode: report_output::OutputMode) -> io::Result<u8> {
    let mut stdout = io::stdout().lock();
    let code = report_output::execute(
        packet,
        mode,
        &mut stdout,
        || {
            current_integration::build(packet, kind)
                .map_err(|_| io::Error::other("shadow packet unavailable"))
        },
        || Ok(()),
    )?;
    stdout.flush()?;
    Ok(code)
}

fn capture(exit: &OsStr, path: &OsStr) -> io::Result<Option<(u8, Vec<u8>)>> {
    if exit == "unavailable" && path == "-" {
        return Ok(None);
    }
    let exit = exit
        .to_str()
        .and_then(|s| s.parse::<u8>().ok())
        .ok_or_else(|| io::Error::other("invalid producer exit"))?;
    let path = Path::new(path);
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::other("producer capture must be a regular file"));
    }
    // The caller owns a fresh isolated directory; reject oversize without
    // allocating from file metadata or reading a second increment.
    let bytes = read_prefix_with_probe(File::open(path)?, 512 * 1024)?;
    Ok(Some((exit, bytes)))
}

fn borrowed(data: &Option<(u8, Vec<u8>)>) -> transition_receipt::Capture<'_> {
    match data {
        Some((exit, stdout)) => transition_receipt::Capture::Completed {
            exit: *exit,
            stdout,
        },
        None => transition_receipt::Capture::Unavailable,
    }
}

fn compare(
    packet: &Path,
    python_exit: &OsStr,
    python_file: &OsStr,
    rust_exit: &OsStr,
    rust_file: &OsStr,
) -> io::Result<u8> {
    let revision = PacketInput::new(packet)
        .ok()
        .and_then(|mut p| bind_review(&mut p).ok());
    let python = capture(python_exit, python_file)?;
    let rust = capture(rust_exit, rust_file)?;
    let receipt =
        transition_receipt::compare(revision.as_ref(), borrowed(&python), borrowed(&rust));
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, &receipt).map_err(io::Error::other)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(0)
}

pub(crate) fn dispatch() -> Option<u8> {
    let mut args = env::args_os().skip(1);
    let command = args.next()?;
    let command = command.to_str()?;
    if !matches!(
        command,
        "__local-shadow-report"
            | "__local-shadow-compare"
            | "__local-shadow-observe-attempt"
            | "__local-shadow-snapshot"
    ) {
        return None;
    }
    let rest: Vec<_> = args.collect();
    let result = match (command, rest.as_slice()) {
        ("__local-shadow-report", [kind, mode, packet]) => {
            let kind = match kind.to_str()? {
                "review" => PacketKind::Review,
                "worker" => PacketKind::Worker,
                _ => return Some(2),
            };
            let mode = match mode.to_str()? {
                "read-only" => report_output::OutputMode::ReadOnly,
                "replace" => report_output::OutputMode::Replace,
                _ => return Some(2),
            };
            report(Path::new(packet), kind, mode)
        }
        ("__local-shadow-compare", [packet, py_exit, py_file, rs_exit, rs_file]) => {
            compare(Path::new(packet), py_exit, py_file, rs_exit, rs_file)
        }
        ("__local-shadow-snapshot", [packet]) => {
            super::attempt_custody::snapshot(Path::new(packet), io::stdout().lock())
        }
        ("__local-shadow-observe-attempt", [expected, captures, packet]) => {
            super::attempt_custody::observe(
                Path::new(expected),
                Path::new(captures),
                Path::new(packet),
                io::stdout().lock(),
            )
        }
        _ => return Some(2),
    };
    Some(result.unwrap_or(2))
}
