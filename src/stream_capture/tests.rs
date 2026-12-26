use std::io::Cursor;

use anyhow::Context;
use serde_json::{Value, json};

use super::*;

fn spec(stream: Stream, file: &str, limit: usize) -> Result<CaptureSpec> {
    let revision = RevisionRef {
        semantics: "candidate_head".into(),
        digest: "a".repeat(64),
        reviewed_commit: "b".repeat(40),
    };
    Ok(CaptureSpec {
        revision,
        task: TaskId::parse("sensor:ripr")?,
        source: "ripr".into(),
        attempt: NonZeroU32::MIN,
        child: NonZeroU32::new(2),
        stream,
        file: file.to_owned(),
        limit,
    })
}

fn replay(receipt: &StreamReceipt, dir: &Path) -> Result<StreamReceipt> {
    let bytes = serde_json::to_vec(receipt)?;
    let checked = StreamReceipt::read_checked(&bytes, &receipt.spec, &sha256_hex(&bytes), dir)?;
    assert_eq!(&checked, receipt);
    assert_eq!(serde_json::to_vec(&checked)?, bytes);
    Ok(checked)
}

struct Fragments<'a> {
    data: &'a [u8],
    sizes: &'a [usize],
    index: usize,
}

impl Read for Fragments<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let size = self.sizes[self.index % self.sizes.len()];
        self.index += 1;
        // A zero slot injects a retryable interruption, never a false EOF.
        let width = std::num::NonZeroUsize::new(size).ok_or(io::ErrorKind::Interrupted)?;
        let n = width.get().min(buffer.len());
        self.data.read(&mut buffer[..n])
    }
}

#[test]
fn independent_excerpts_are_invariant_under_read_boundaries() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let dir = dir.path();
    let raw = (0..(2 * CHUNK + 17))
        .map(|i| b'a' + (i % 26) as u8)
        .collect::<Vec<_>>();
    for limit in [0, 1, 2, 7, 8, CHUNK + 1] {
        let binding = spec(Stream::Stdout, "stdout.txt", limit)?;
        for len in [
            0,
            limit.saturating_sub(1),
            limit,
            limit + 1,
            limit + 3,
            raw.len(),
        ] {
            let input = &raw[..len];
            let head = if len > limit { limit.div_ceil(2) } else { len };
            let tail = len.min(limit) - head;
            let expected = [&input[..head], &input[len - tail..]].concat();
            let receipt = capture(binding.clone(), dir, input)?;
            assert_eq!(receipt.spec, binding);
            assert_eq!(receipt.observed_bytes, len as u64);
            assert_eq!(receipt.full_sha256, Some(sha256_hex(input)));
            assert_eq!(receipt.decode, Decode::Utf8);
            assert_eq!(receipt.truncated, len > limit);
            assert_eq!(
                receipt.truncation_reason.as_deref(),
                (len > limit).then_some("byte_limit")
            );
            assert_eq!(
                receipt.result,
                CaptureResult::Published {
                    retained_bytes: expected.len(),
                    head_bytes: head,
                    tail_bytes: tail,
                    retained_sha256: sha256_hex(&expected),
                }
            );
            assert_eq!(fs::read(dir.join("stdout.txt"))?, expected);
            replay(&receipt, dir)?;
            for sizes in [&[1][..], &[2, 1, 5, 3], &[0, 1, CHUNK, 4]] {
                let next = capture(
                    binding.clone(),
                    dir,
                    Fragments {
                        data: input,
                        sizes,
                        index: 0,
                    },
                )?;
                assert_eq!(next, receipt);
                assert_eq!(fs::read(dir.join("stdout.txt"))?, expected);
                assert_eq!(serde_json::to_vec(&next)?, serde_json::to_vec(&receipt)?);
            }
        }
    }
    assert_eq!(fs::read_dir(dir)?.count(), 1);
    Ok(())
}

#[test]
fn decode_covers_the_whole_stream_and_never_the_splice() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for (data, decode) in [
        ("é🙂雪🎈".as_bytes(), Decode::Utf8),
        (b"abc\xffdef", Decode::InvalidUtf8),
        (b"a\xc3\xff\xa9z", Decode::InvalidUtf8),
        (b"ok\xf0\x9f\x98", Decode::InvalidUtf8),
        (b"ok\xed\xa0\xbf", Decode::InvalidUtf8),
        (b"ok\x00\r\n", Decode::Utf8),
    ] {
        for limit in [1, 4, data.len()] {
            for sizes in [&[1][..], &[0, 2, 3, 1], &[CHUNK]] {
                let receipt = capture(
                    spec(Stream::Stderr, "stderr.txt", limit)?,
                    dir.path(),
                    Fragments {
                        data,
                        sizes,
                        index: 0,
                    },
                )?;
                assert_eq!(receipt.observed_bytes, data.len() as u64);
                assert_eq!(receipt.full_sha256, Some(sha256_hex(data)));
                assert_eq!(receipt.decode, decode);
                replay(&receipt, dir.path())?;
            }
        }
    }
    Ok(())
}

#[test]
fn physical_streams_have_independent_budgets_names_and_receipts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let out = capture(
        spec(Stream::Stdout, "stdout.txt", 5)?,
        root,
        &b"abcdefgh"[..],
    )?;
    let err = capture(spec(Stream::Stderr, "stderr.txt", 3)?, root, &b"x\xffz"[..])?;
    assert_eq!(fs::read(root.join("stdout.txt"))?, b"abcgh");
    assert_eq!(fs::read(root.join("stderr.txt"))?, b"x\xffz");
    assert_eq!(out.spec.stream, Stream::Stdout);
    assert_eq!(err.spec.stream, Stream::Stderr);
    assert_eq!(out.decode, Decode::Utf8);
    assert_eq!(err.decode, Decode::InvalidUtf8);
    assert_eq!((out.truncated, err.truncated), (true, false));
    replay(&out, root)?;
    replay(&err, root)?;
    let bytes = serde_json::to_vec(&out)?;
    assert!(StreamReceipt::read_checked(&bytes, &err.spec, &sha256_hex(&bytes), root).is_err());
    Ok(())
}

/// Generates one very long line. No source-sized backing store.
struct Generated {
    remaining: usize,
    largest_request: usize,
}

impl Read for Generated {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        self.largest_request = self.largest_request.max(dst.len());
        let count = self.remaining.min(dst.len());
        dst[..count].fill(b'a');
        self.remaining -= count;
        Ok(count)
    }
}

#[test]
fn long_line_uses_only_one_bounded_retention_buffer_and_file() -> Result<()> {
    const SIZE: usize = 16 * 1024 * 1024;
    const LIMIT: usize = 2 * CHUNK + 7;
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut source = Generated {
        remaining: SIZE,
        largest_request: 0,
    };
    let mut check = Sha256::new();
    for _ in 0..SIZE / 1024 {
        check.update([b'a'; 1024]);
    }
    let digest = format!("{:x}", check.finalize());
    let mut state = Drain::new(LIMIT);
    let capacity = state.excerpt.as_ref().map(|e| e.data.capacity());
    assert_eq!(capacity, Ok(LIMIT));
    assert_eq!(state.read_all(&mut source), Ok(Decode::Utf8));
    assert_eq!(source.remaining, 0);
    assert_eq!(source.largest_request, CHUNK);
    assert_eq!(state.observed, SIZE as u64);
    assert_eq!(format!("{:x}", state.digest.finalize()), digest);
    let retained = state
        .excerpt
        .map_err(|_| anyhow::anyhow!("capture allocation"))?;
    assert_eq!(retained.data.capacity(), LIMIT);
    assert_eq!(retained.data.len(), LIMIT);
    let ops = FileOps {
        write: |file, bytes| {
            assert!(bytes.len() <= CHUNK);
            file.write_all(bytes)?;
            assert!(file.metadata()?.len() <= LIMIT as u64);
            Ok(())
        },
        publish: |src, dst| {
            assert_eq!(fs::metadata(src)?.len(), LIMIT as u64);
            assert!(!dst.exists());
            fs::rename(src, dst)
        },
        ..FileOps::default()
    };
    source.remaining = SIZE;
    let receipt = capture_with(
        spec(Stream::Stdout, "stdout.txt", LIMIT)?,
        root,
        &mut source,
        &ops,
    )?;
    assert_eq!(source.remaining, 0);
    assert_eq!(receipt.observed_bytes, SIZE as u64);
    assert_eq!(receipt.full_sha256, Some(digest));
    assert_eq!(
        receipt.result,
        CaptureResult::Published {
            retained_bytes: LIMIT,
            head_bytes: CHUNK + 4,
            tail_bytes: CHUNK + 3,
            retained_sha256: sha256_hex(&[b'a'; LIMIT]),
        }
    );
    replay(&receipt, root)?;
    assert_eq!(fs::read_dir(root)?.count(), 1);
    Ok(())
}

struct ReadError;
impl Read for ReadError {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("reader stopped"))
    }
}

#[test]
fn failed_drains_never_claim_a_full_stream_or_replace_old_bytes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let path = root.join("stdout.txt");
    fs::write(&path, b"prior")?;
    let reader = Cursor::new(b"partial").chain(ReadError);
    let receipt = capture(spec(Stream::Stdout, "stdout.txt", 3)?, root, reader)?;
    assert_eq!(
        receipt.result,
        CaptureResult::Failed {
            stage: Failure::Read,
            cleanup_failed: false
        }
    );
    assert_eq!(receipt.observed_bytes, 7);
    assert_eq!(receipt.full_sha256, None);
    assert_eq!(receipt.decode, Decode::Incomplete);
    assert!(receipt.truncated);
    replay(&receipt, root)?;

    let mut source = Cursor::new(b"drained");
    let receipt = capture(
        spec(Stream::Stdout, "stdout.txt", usize::MAX)?,
        root,
        &mut source,
    )?;
    assert_eq!(source.position(), 7);
    assert_eq!(receipt.full_sha256, Some(sha256_hex(b"drained")));
    assert_eq!(
        receipt.result,
        CaptureResult::Failed {
            stage: Failure::Allocation,
            cleanup_failed: false
        }
    );
    replay(&receipt, root)?;
    let mut state = Drain::new(1);
    state.observed = u64::MAX / 8 - 1;
    let next = [b'x'];
    assert_eq!(state.read_all(next.as_slice()), Ok(Decode::Utf8));
    assert_eq!(state.observed, u64::MAX / 8);
    assert_eq!(state.read_all(next.as_slice()), Err(Failure::SizeOverflow));
    assert_eq!(state.observed, u64::MAX / 8);
    assert_eq!(fs::read(path)?, b"prior");
    assert_eq!(fs::read_dir(root)?.count(), 1);
    Ok(())
}

#[test]
fn failed_publication_has_an_explicit_stage_and_cleanup_result() -> Result<()> {
    fn partial(file: &mut File, bytes: &[u8]) -> io::Result<()> {
        file.write_all(&bytes[..1])?;
        Err(io::Error::other("short write"))
    }
    fn fail_rename(_: &Path, _: &Path) -> io::Result<()> {
        Err(io::Error::other("rename"))
    }
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let dst = root.join("stdout.txt");
    let tmp = root.join(".stdout.txt.partial");
    fs::write(&dst, b"prior")?;
    for (ops, stage, cleanup_failed) in [
        (
            FileOps {
                write: partial,
                ..FileOps::default()
            },
            Failure::Write,
            false,
        ),
        (
            FileOps {
                publish: fail_rename,
                ..FileOps::default()
            },
            Failure::Publish,
            false,
        ),
        (
            FileOps {
                write: partial,
                remove: |_| Err(io::ErrorKind::Interrupted.into()),
                ..FileOps::default()
            },
            Failure::Write,
            true,
        ),
        (FileOps::default(), Failure::Create, false),
    ] {
        let mut input = Cursor::new(b"abcdef");
        let receipt = capture_with(
            spec(Stream::Stdout, "stdout.txt", 3)?,
            root,
            &mut input,
            &ops,
        )?;
        assert_eq!(input.position(), 6);
        assert_eq!(receipt.observed_bytes, 6);
        assert_eq!(receipt.full_sha256, Some(sha256_hex(b"abcdef")));
        assert_eq!(
            receipt.result,
            CaptureResult::Failed {
                stage,
                cleanup_failed
            }
        );
        assert_eq!(fs::read(&dst)?, b"prior");
        if cleanup_failed || stage == Failure::Create {
            assert_eq!(fs::read(&tmp)?, b"a");
        } else {
            assert!(!tmp.exists());
        }
        replay(&receipt, root)?;
    }
    fs::remove_file(&tmp)?;
    let receipt = capture(spec(Stream::Stdout, "stdout.txt", 3)?, root, &b"abcdef"[..])?;
    assert_eq!(fs::read(&dst)?, b"abf");
    assert!(!tmp.exists());
    replay(&receipt, root)?;
    Ok(())
}

#[test]
fn identity_errors_precede_all_io() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let binding = spec(Stream::Stdout, "stdout.txt", 2)?;
    for (key, value) in [
        ("task", json!(" ")),
        ("task", json!(" padded")),
        ("task", json!("t\nx")),
        ("source", json!("")),
        ("source", json!("s ")),
        ("source", json!("s\0x")),
        ("file", json!("")),
        ("file", json!("a/b")),
        ("file", json!("a\\b")),
        ("file", json!(".x.partial")),
        ("file", json!("file.")),
        ("file", json!("..")),
        ("file", json!("/dev/null")),
    ] {
        let mut candidate = serde_json::to_value(&binding)?;
        candidate[key] = value;
        let spec = serde_json::from_value(candidate)?;
        let mut reader = Cursor::new(b"never");
        assert!(capture(spec, dir.path(), &mut reader).is_err());
        assert_eq!(reader.position(), 0);
    }
    let mut bad = binding.clone();
    bad.revision.reviewed_commit = "0".repeat(40);
    assert!(capture(bad, dir.path(), io::empty()).is_err());
    let mut bad = binding.clone();
    bad.revision.digest = "bad".to_owned();
    assert!(capture(bad, dir.path(), io::empty()).is_err());
    for key in ["attempt", "child"] {
        let mut candidate = serde_json::to_value(&binding)?;
        candidate[key] = json!(0);
        assert!(serde_json::from_value::<CaptureSpec>(candidate).is_err());
    }
    assert_eq!(fs::read_dir(dir.path())?.count(), 0);
    Ok(())
}

#[test]
fn strict_reader_binds_identity_shape_digest_and_file() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let binding = spec(Stream::Stdout, "stdout.txt", 6)?;
    let receipt = capture(binding.clone(), root, &b"abc123"[..])?;
    let raw = serde_json::to_vec(&receipt)?;
    let pin = sha256_hex(&raw);
    assert_eq!(
        StreamReceipt::read_checked(&raw, &binding, &pin, root)?,
        receipt
    );
    let wire = serde_json::to_value(&receipt)?;
    replay(&receipt, root)?;
    for (pointer, value) in [
        ("/schema", json!("ub-review.stream-capture.v2")),
        ("/policy", json!("unknown")),
        ("/spec/source", json!("other")),
        ("/spec/task", json!("sensor:other")),
        ("/spec/revision/digest", json!("c".repeat(64))),
        ("/spec/revision/reviewed_commit", json!("d".repeat(40))),
        ("/spec/revision/semantics", json!("merge_result")),
        ("/spec/attempt", json!(2)),
        ("/spec/child", Value::Null),
        ("/spec/file", json!("else")),
        ("/spec/stream", json!("stderr")),
        ("/spec/limit", json!(9)),
        ("/truncated", json!(true)),
        ("/truncation_reason", json!("byte_limit")),
        ("/observed_bytes", json!(4)),
        ("/decode", json!("invalid_utf8")),
        ("/decode", json!("incomplete")),
        ("/full_sha256", json!("c".repeat(64))),
        ("/full_sha256", Value::Null),
        ("/result/head_bytes", json!(2)),
        ("/result/tail_bytes", json!(2)),
        ("/result/retained_bytes", json!(0)),
        ("/result/retained_sha256", json!("d".repeat(64))),
    ] {
        let mut other = wire.clone();
        *other.pointer_mut(pointer).context("fixture path")? = value;
        let bytes = serde_json::to_vec(&other)?;
        assert!(
            StreamReceipt::read_checked(&bytes, &binding, &pin, root).is_err(),
            "{pointer}"
        );
        assert!(
            StreamReceipt::read_checked(&bytes, &binding, &sha256_hex(&bytes), root).is_err(),
            "{pointer}"
        );
    }
    for obj in ["", "/spec", "/spec/revision", "/result"] {
        let mut other = wire.clone();
        other.pointer_mut(obj).context("fixture object")?["extra"] = json!("wrong");
        let bytes = serde_json::to_vec(&other)?;
        assert!(
            StreamReceipt::read_checked(&bytes, &binding, &sha256_hex(&bytes), root).is_err(),
            "{obj}"
        );
    }
    let text = std::str::from_utf8(&raw)?;
    let duplicate = format!(r#"{{"schema":"{SCHEMA}",{}"#, &text[1..]);
    let bytes = duplicate.as_bytes();
    assert!(StreamReceipt::read_checked(bytes, &binding, &sha256_hex(bytes), root).is_err());
    let mut other = wire;
    other
        .as_object_mut()
        .context("object")?
        .remove("truncation_reason");
    let bytes = serde_json::to_vec(&other)?;
    assert!(StreamReceipt::read_checked(&bytes, &binding, &sha256_hex(&bytes), root).is_err());
    let file = root.join("stdout.txt");
    for data in [&b"xyz123"[..], b"abc1234", b"abc"] {
        fs::write(&file, data)?;
        assert!(StreamReceipt::read_checked(&raw, &binding, &pin, root).is_err());
    }
    fs::remove_file(file)?;
    assert!(StreamReceipt::read_checked(&raw, &binding, &pin, root).is_err());
    Ok(())
}

#[test]
fn replay_pins_the_complete_wire_value_and_the_read_contract() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let directory = dir.path();
    let binding = spec(Stream::Stdout, "stdout.txt", 2)?;
    let revision = binding.revision.clone();
    assert_eq!(
        revision,
        RevisionRef {
            digest: "a".repeat(64),
            semantics: "candidate_head".into(),
            reviewed_commit: "b".repeat(40)
        }
    );
    assert_eq!(binding.validate()?, &binding);
    assert_eq!(binding.file, "stdout.txt");
    assert_eq!(binding.stream, Stream::Stdout);
    let files = FileOps::default();
    let mut generated = Generated {
        remaining: 3,
        largest_request: 0,
    };
    let mut buffer = [0; 3];
    let count = generated.read(&mut buffer)?;
    assert_eq!(count, 3);
    assert_eq!(generated.read(&mut buffer)?, 0);
    let mut fragments = Fragments {
        data: &buffer,
        sizes: &[0, 1],
        index: 0,
    };
    let mut byte = [0; 1];
    assert_eq!(
        fragments.read(&mut byte).map_err(|e| e.kind()),
        Err(io::ErrorKind::Interrupted)
    );
    assert_eq!(fragments.read(&mut byte)?, 1);
    let receipt = capture_with(binding.clone(), directory, fragments, &files)?;
    let bytes = serde_json::to_vec(&receipt)?;
    let receipt_sha256 = sha256_hex(&bytes);
    assert_eq!(
        StreamReceipt::read_checked(&bytes, &binding, &receipt_sha256, directory)?,
        receipt
    );
    let checked = replay(&receipt, directory)?;
    assert_eq!(checked, receipt);
    let full_sha256 = sha256_hex(b"aa");
    assert_eq!(checked.full_sha256.as_deref(), Some(full_sha256.as_str()));
    assert_eq!(
        serde_json::to_value(&receipt)?,
        json!({
            "schema":"ub-review.stream-capture.v1","policy":"head-ceil-tail-floor.v1",
            "spec":{"task":"sensor:ripr","source":"ripr","revision":revision,
                    "attempt":1,"child":2,"stream":"stdout","file":"stdout.txt","limit":2},
            "full_sha256":full_sha256,"observed_bytes":2,"decode":"utf8","truncated":false,
            "truncation_reason":null,"result":{"status":"published","retained_bytes":2,
                "head_bytes":2,"tail_bytes":0,"retained_sha256":sha256_hex(b"aa")}
        })
    );
    assert_eq!(fs::read(directory.join("stdout.txt"))?, b"aa");
    Ok(())
}

#[test]
fn allocated_excerpt_retains_a_rotated_suffix_after_short_and_long_reads() -> Result<()> {
    assert!(matches!(Excerpt::new(usize::MAX), Err(Failure::Allocation)));
    let mut excerpt = Excerpt::new(7).map_err(|_| anyhow::anyhow!("allocation"))?;
    assert_eq!(excerpt.data, Vec::<u8>::new());
    assert_eq!(excerpt.cursor, 0);
    assert_eq!(excerpt.limit, 7);
    for bytes in [b"12".as_slice(), b"34567", b"89", b"AB", b"CDEFGH", b"I"] {
        excerpt.retain_chunk(bytes);
    }
    assert_eq!(excerpt.cursor, 1);
    assert_eq!(excerpt.finish(), b"1234GHI");
    Ok(())
}

#[test]
fn receipt_byte_counts_cannot_exceed_a_completed_sha256_stream() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let binding = spec(Stream::Stdout, "stdout.txt", 3)?;
    let receipt = capture(binding.clone(), root, &b"partial"[..])?;
    let old = sha256_hex(&serde_json::to_vec(&receipt)?);
    let mut over = receipt.clone();
    over.observed_bytes = u64::MAX / 8 + 1;
    let bytes = serde_json::to_vec(&over)?;
    assert!(StreamReceipt::read_checked(&bytes, &binding, &old, root).is_err());
    assert_eq!(
        StreamReceipt::read_checked(&bytes, &binding, &sha256_hex(&bytes), root)
            .map_err(|e| e.to_string()),
        Err("impossible observed byte count".into())
    );
    over.observed_bytes -= 1;
    replay(&over, root)?;
    replay(&receipt, root)?;
    Ok(())
}

#[test]
fn size_overflow_requires_a_read_within_one_chunk_of_the_bit_limit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let binding = spec(Stream::Stderr, "stderr.txt", 3)?;
    let receipt = capture(
        binding.clone(),
        root,
        Cursor::new(b"partial").chain(ReadError),
    )?;
    let prior = sha256_hex(&serde_json::to_vec(&receipt)?);
    let mut changed = receipt.clone();
    changed.result = CaptureResult::Failed {
        stage: Failure::SizeOverflow,
        cleanup_failed: false,
    };
    let threshold = u64::MAX / 8 - CHUNK as u64;
    for count in [7, threshold - 1, threshold] {
        changed.observed_bytes = count;
        let bytes = serde_json::to_vec(&changed)?;
        assert!(StreamReceipt::read_checked(&bytes, &binding, &prior, root).is_err());
        assert_eq!(
            StreamReceipt::read_checked(&bytes, &binding, &sha256_hex(&bytes), root)
                .map_err(|e| e.to_string()),
            Err("impossible observed byte count".into())
        );
    }
    changed.observed_bytes = threshold + 1;
    replay(&changed, root)?;
    replay(&receipt, root)?;
    Ok(())
}
