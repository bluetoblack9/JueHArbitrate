use super::*;
use std::io::{Seek, Write};

fn fixture(zip: bool, entries: &[(&str, u64, bool)]) -> File {
    let mut out = tempfile::tempfile().unwrap();
    if zip {
        let mut archive = zip::ZipWriter::new(&mut out);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .compression_level(Some(1));
        for &(path, size, link) in entries {
            if link {
                archive.add_symlink(path, "elsewhere", options).unwrap();
            } else {
                archive.start_file(path, options).unwrap();
                io::copy(&mut io::repeat(b'x').take(size), &mut archive).unwrap();
            }
        }
        archive.finish().unwrap();
    } else {
        let compressed = flate2::write::GzEncoder::new(&mut out, flate2::Compression::fast());
        let mut archive = tar::Builder::new(compressed);
        for &(path, size, link) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o755);
            header.set_size(size);
            if link {
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_link_name("elsewhere").unwrap();
            }
            // Write the exact header name, including intentionally unsafe paths.
            header.as_mut_bytes()[..path.len()].copy_from_slice(path.as_bytes());
            header.set_cksum();
            archive
                .append(&header, io::repeat(b'x').take(size))
                .unwrap();
        }
        archive.into_inner().unwrap().finish().unwrap();
    }
    out.rewind().unwrap();
    out
}

#[test]
fn extracts_exact_name_into_exclusive_sibling() {
    let dir = tempfile::tempdir().unwrap();
    for zip in [false, true] {
        for name in ["arbitrate", "package/arbitrate"] {
            let fixture = fixture(zip, &[("other-executable", 10, false), (name, 3, false)]);
            let candidate = extract(fixture, dir.path(), "arbitrate", zip).unwrap();
            assert_eq!(candidate.path().parent(), Some(dir.path()));
            assert_eq!(std::fs::read(candidate.path()).unwrap(), b"xxx");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    candidate.as_file().metadata().unwrap().permissions().mode() & 0o777,
                    0o755
                );
            }
        }
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn rejects_ambiguous_unsafe_empty_missing_and_corrupt_entries() {
    let dir = tempfile::tempdir().unwrap();
    for zip in [false, true] {
        for entries in [
            &[("arbitrate", 0, false)][..],
            &[("/arbitrate", 2, false)],
            &[("nested/../arbitrate", 2, false)],
            &[("Arbitrate", 2, false)],
            &[("arbitrate", 0, true)],
            &[("arbitrate/", 2, false)],
            &[("other-executable", 2, false)],
            &[("arbitrate", 1, false), ("nested/arbitrate", 1, false)],
        ] {
            assert!(
                matches!(
                    extract(fixture(zip, entries), dir.path(), "arbitrate", zip),
                    Err(UpgradeError::Verification(_))
                ),
                "zip={zip} entries={entries:?}",
            );
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        }
        let mut truncated = fixture(zip, &[("arbitrate", 5, false)]);
        truncated
            .set_len(truncated.metadata().unwrap().len() - 8)
            .unwrap();
        truncated.flush().unwrap();
        assert!(matches!(
            extract(truncated, dir.path(), "arbitrate", zip),
            Err(UpgradeError::Verification(_))
        ));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

#[test]
fn enforces_limit_on_decompressed_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let size = 128 * 1024 * 1024;
    for zip in [false, true] {
        let file = extract(
            fixture(zip, &[("arbitrate", size, false)]),
            dir.path(),
            "arbitrate",
            zip,
        )
        .unwrap();
        assert_eq!(file.as_file().metadata().unwrap().len(), size);
        drop(file);
        assert!(matches!(
            extract(
                fixture(zip, &[("arbitrate", size + 1, false)]),
                dir.path(),
                "arbitrate",
                zip
            ),
            Err(UpgradeError::Verification(_))
        ));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

#[test]
fn failed_read_and_write_are_reported_with_their_context() {
    let failed_read = io::Error::other("simulated truncated input");
    let mut reader = io::Cursor::new(b"partial");
    let mut writer = Vec::new();
    let path = Path::new("candidate");
    struct Failure(Option<io::Error>);
    impl Read for Failure {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            Err(self.0.take().unwrap())
        }
    }
    impl Write for Failure {
        fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
            Err(self.0.take().unwrap())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let err = copy_binary(
        &mut io::Cursor::new(b"partial").chain(Failure(Some(failed_read))),
        &mut writer,
        path,
    )
    .unwrap_err();
    assert!(
        matches!(err, UpgradeError::Verification(ref detail) if detail.contains("simulated truncated input"))
    );
    let err = copy_binary(
        &mut reader,
        &mut Failure(Some(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "write interrupted",
        ))),
        path,
    )
    .unwrap_err();
    assert!(
        matches!(err, UpgradeError::PermissionDenied(ref detail) if detail.contains("write interrupted") && detail.contains("candidate"))
    );
}

#[test]
fn rejects_zip_with_repeated_identical_central_directory_names() {
    let dir = tempfile::tempdir().unwrap();
    let mut file = fixture(true, &[("arbitrate", 2, false), ("arbitrato", 3, false)]);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    let offsets: Vec<_> = bytes
        .windows(b"arbitrato".len())
        .enumerate()
        .filter_map(|(offset, name)| (name == b"arbitrato").then_some(offset))
        .collect();
    assert_eq!(
        offsets.len(),
        2,
        "fixture should include local and central names"
    );
    for offset in offsets {
        bytes[offset..offset + b"arbitrate".len()].copy_from_slice(b"arbitrate");
    }
    file.rewind().unwrap();
    file.write_all(&bytes).unwrap();
    file.rewind().unwrap();
    assert!(matches!(
        extract(file, dir.path(), "arbitrate", true),
        Err(UpgradeError::Verification(_))
    ));
}
