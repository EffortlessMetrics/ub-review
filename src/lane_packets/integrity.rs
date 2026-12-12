//! Check packet contents before reusing a directory for a new run.

use super::{lane_packet_instructions, previous_lane_packets};
use crate::sha256_hex;
use anyhow::{Context, Result, ensure};
use std::{fs, io, path::Path};

// Keep the closing instructions verbatim. This checksum detects local edits
// between runs. It is not an assertion of provenance or review evidence.
fn checksum_line(body: &str) -> String {
    format!(
        "<!-- ub-review lane packet sha256={} -->",
        sha256_hex(body.as_bytes())
    )
}

pub(super) fn finish_lane_packet(text: &mut String, id: &str) {
    let checksum = checksum_line(text);
    text.push_str("\n\n");
    text.push_str(&checksum);
    text.push_str(&lane_packet_instructions(id));
}

pub(super) fn unchanged_lane_packet(packet: &str, id: &str) -> bool {
    packet
        .strip_suffix(&lane_packet_instructions(id))
        .and_then(|prefix| prefix.rsplit_once("\n\n"))
        .is_some_and(|(body, checksum)| checksum == checksum_line(body))
}

/// Refuse uncertain reuse before printing or overwriting plan and run evidence.
/// Check again when publishing because sensors run after the plan is written.
pub(crate) fn check_lane_output(out: &Path) -> Result<()> {
    let dir = out.join("lanes");
    let metadata = fs::symlink_metadata(&dir);
    if matches!(&metadata, Err(err) if err.kind() == io::ErrorKind::NotFound) {
        return Ok(());
    }
    let metadata =
        metadata.with_context(|| format!("inspect lane packets at {}", dir.display()))?;
    ensure!(
        metadata.is_dir(),
        "expected a lane packet directory at {}",
        dir.display()
    );
    previous_lane_packets(fs::read_dir(&dir)?).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_preflight_checks_disk_contents_without_touching_previous_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let out = temp.path();
        let dir = out.join("lanes");
        check_lane_output(out)?;
        assert!(!dir.exists());
        fs::write(&dir, "not a directory")?;
        let error = check_lane_output(out)
            .err()
            .context("regular file accepted")?;
        assert!(
            error
                .to_string()
                .contains("expected a lane packet directory")
        );
        assert_eq!(fs::read(&dir)?, b"not a directory");
        fs::remove_file(&dir)?;
        fs::create_dir(&dir)?;
        let file = dir.join("demo.md");
        let body = "# Lane: `demo`\n\nModel: `demo`\n\nContext λ\n\n<!-- ub-review lane packet sha256=example -->";
        let mut packet = body.to_owned();
        finish_lane_packet(&mut packet, "demo");
        let digest = sha256_hex(body.as_bytes());
        assert!(packet.contains(&format!(
            "\n\n<!-- ub-review lane packet sha256={digest} -->"
        )));
        assert!(unchanged_lane_packet(&packet, "demo"));
        assert!(!unchanged_lane_packet(&packet, "other"));
        assert!(!unchanged_lane_packet(
            &packet.replace(&digest, "changed"),
            "demo"
        ));
        assert!(!unchanged_lane_packet(
            &packet.replace("inline comments", "comments"),
            "demo"
        ));
        fs::write(&file, &packet)?;
        check_lane_output(out)?;
        assert_eq!(fs::read_to_string(&file)?, packet);
        let edited = packet.replace("Context λ", "Context β");
        fs::write(&file, &edited)?;
        let error = check_lane_output(out)
            .err()
            .context("local change ignored")?;
        assert!(error.to_string().contains("demo.md"));
        assert_eq!(fs::read_to_string(&file)?, edited);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn packet_preflight_preserves_link_targets_and_reports_metadata_errors() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("lanes");
        let target = temp.path().join("other");
        fs::create_dir(&target)?;
        std::os::unix::fs::symlink(&target, &dir)?;
        let error = check_lane_output(temp.path())
            .err()
            .context("link accepted")?;
        assert!(
            error
                .to_string()
                .contains("expected a lane packet directory")
        );
        assert!(dir.is_symlink());
        assert_eq!(fs::read_dir(target)?.count(), 0);
        let file = temp.path().join("file");
        fs::write(&file, "keep")?;
        let error = check_lane_output(&file)
            .err()
            .context("invalid output root accepted")?;
        assert_eq!(
            error.to_string(),
            format!("inspect lane packets at {}", file.join("lanes").display())
        );
        assert_eq!(
            error.downcast_ref::<io::Error>().map(io::Error::kind),
            Some(io::ErrorKind::NotADirectory)
        );
        assert_eq!(fs::read_to_string(&file)?, "keep");
        Ok(())
    }
}
