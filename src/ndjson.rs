//! Record framing shared by the event and cross-lane logs.

use std::io::Write;

use anyhow::{Context, Result};
use serde::Serialize;

/// Encode a complete line before touching the destination. Callers keep
/// the append lock through short writes. Disk errors are still fallible and
/// can leave a partial record, but serializer failures cannot.
pub(crate) fn append(writer: &mut impl Write, record: &impl Serialize) -> Result<()> {
    let mut line = serde_json::to_vec(record)?;
    line.push(b'\n');
    writer.write_all(&line).context("append NDJSON record")
}

#[cfg(test)]
pub(crate) fn assert_append_error(error: &anyhow::Error) {
    assert!(error.is::<std::io::Error>(), "{error:#}");
    assert_eq!(error.to_string(), "append NDJSON record");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EventLog;
    use std::fs;

    #[test]
    fn event_serialization_failure_leaves_no_partial_record() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("events.ndjson");
        let log = EventLog::open(&path)?;
        log.append("before", "escaped\nline")?;
        let before = fs::read(&path)?;
        // JSON only admits scalar object keys. This fails after the outer
        // event's timestamp, kind and payload prefix have been encoded.
        let invalid = std::collections::BTreeMap::from([((1, 2), true)]);
        let error = log
            .append("invalid", invalid)
            .err()
            .context("invalid event accepted")?;
        assert!(error.is::<serde_json::Error>());
        assert_eq!(fs::read(&path)?, before);
        log.append("after", 42)?;
        log.sync()?;
        let text = fs::read_to_string(&path)?;
        let events = text
            .lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<serde_json::Result<Vec<_>>>()?;
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["payload"], "escaped\nline");
        assert_eq!(events[1]["kind"], "after");
        assert_eq!(events[1]["payload"], 42);
        assert!(text.ends_with('\n'));
        Ok(())
    }

    struct Sink {
        limit: usize,
        calls: usize,
        data: Vec<u8>,
    }

    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.calls += 1;
            let count = buf.len().min(self.limit);
            self.data.extend_from_slice(&buf[..count]);
            Ok(count)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn complete_lines_handle_short_writes_and_zero_progress() -> Result<()> {
        let mut sink = Sink {
            limit: usize::MAX,
            calls: 0,
            data: Vec::new(),
        };
        append(&mut sink, &["a\nb", "λ"])?;
        assert_eq!(sink.calls, 1);
        assert_eq!(sink.data, "[\"a\\nb\",\"λ\"]\n".as_bytes());
        sink.limit = 2;
        append(&mut sink, &12345)?;
        assert_eq!(sink.calls, 4);
        assert_eq!(sink.data, "[\"a\\nb\",\"λ\"]\n12345\n".as_bytes());
        sink.limit = 0;
        let error = append(&mut sink, &true)
            .err()
            .context("zero write succeeded")?;
        assert_append_error(&error);
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .map(std::io::Error::kind),
            Some(std::io::ErrorKind::WriteZero)
        );
        assert_eq!(sink.calls, 5);
        assert_eq!(sink.data, "[\"a\\nb\",\"λ\"]\n12345\n".as_bytes());
        Ok(())
    }
}
