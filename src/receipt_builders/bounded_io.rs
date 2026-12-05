//! Bounded byte reads for complete streams with a one-byte overflow probe.

use std::io::{self, Read};

/// Read at most `limit.saturating_add(1)` bytes, including one probe where possible.
/// Returning the probe lets a caller account for rejected bytes as well as
/// accepted bytes. This does not allocate from the ceiling in advance or
/// decide whether surplus data should be truncated or refused.
pub(crate) fn read_prefix_with_probe(reader: impl Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn exact_cap_and_overflow_preserve_the_consumed_byte_count() -> io::Result<()> {
        let mut exact = Cursor::new(b"abc");
        assert_eq!(read_prefix_with_probe(&mut exact, 3)?, b"abc");
        assert_eq!(exact.position(), 3);

        let mut over = Cursor::new(b"abcde");
        assert_eq!(read_prefix_with_probe(&mut over, 3)?, b"abcd");
        assert_eq!(over.position(), 4);
        Ok(())
    }

    #[test]
    fn zero_limit_probes_once_without_mistaking_empty_for_oversized() -> io::Result<()> {
        let mut over = Cursor::new(b"ab");
        assert_eq!(read_prefix_with_probe(&mut over, 0)?, b"a");
        assert_eq!(over.position(), 1);
        assert!(read_prefix_with_probe(io::empty(), 0)?.is_empty());
        Ok(())
    }

    #[test]
    fn interrupted_probe_is_retried_and_permanent_error_is_not_a_success() -> io::Result<()> {
        struct InterruptedThenByte {
            step: u8,
            terminal_error: bool,
        }
        impl Read for InterruptedThenByte {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                self.step += 1;
                match self.step {
                    1 => Err(io::ErrorKind::Interrupted.into()),
                    2 => {
                        if let Some(first) = buffer.first_mut() {
                            *first = b'x';
                            Ok(1)
                        } else {
                            Ok(0)
                        }
                    }
                    _ if self.terminal_error => Err(io::ErrorKind::Other.into()),
                    _ => Ok(0),
                }
            }
        }
        let make = |terminal_error| InterruptedThenByte {
            step: 0,
            terminal_error,
        };
        assert_eq!(read_prefix_with_probe(make(false), 1)?, b"x");
        assert_eq!(
            read_prefix_with_probe(make(true), 1)
                .err()
                .map(|error| error.kind()),
            Some(io::ErrorKind::Other),
        );
        Ok(())
    }

    #[test]
    fn maximum_limit_does_not_overflow_or_preallocate_the_ceiling() -> io::Result<()> {
        assert_eq!(
            read_prefix_with_probe(Cursor::new(b"tiny"), u64::MAX)?,
            b"tiny"
        );
        Ok(())
    }
}
