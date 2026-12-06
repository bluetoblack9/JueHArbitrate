use arbitrate_state::skillmgr::{
    CommitOptions, FetchError, GitFetchRequest, GitFetchResult, GitFetcher, MAX_ARCHIVE_ENTRIES,
    MAX_ARCHIVE_EXTRACTED_BYTES, MAX_PACKAGE_FILES, SkillMgrError, SourceType, StageOptions,
    StageStore, TarballFetcher,
};
use flate2::Compression;
use flate2::write::GzEncoder;
use std::fs;
use std::io::{self, Cursor, Write};
use std::path::Path;
use std::sync::Arc;
use zip::write::SimpleFileOptions;

use super::TestDir;

const SKILL: &[u8] =
    b"---\nname: archive-skill\ndescription: Use for synthetic fixtures.\n---\n\n# Body\n";

#[derive(Clone, Copy)]
enum FixtureEntry<'a> {
    File(&'a [u8]),
    Dir,
    Symlink,
    Hardlink,
}

fn tar_bytes(entries: &[(&str, FixtureEntry<'_>)]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for &(path, kind) in entries {
        let mut header = tar::Header::new_gnu();
        let (entry_type, bytes) = match kind {
            FixtureEntry::File(bytes) => (tar::EntryType::Regular, bytes),
            FixtureEntry::Dir => (tar::EntryType::Directory, &[][..]),
            FixtureEntry::Symlink => (tar::EntryType::Symlink, &[][..]),
            FixtureEntry::Hardlink => (tar::EntryType::Link, &[][..]),
        };
        header.set_entry_type(entry_type);
        header.set_mode(0o644);
        header.set_size(bytes.len() as u64);
        if matches!(kind, FixtureEntry::Symlink | FixtureEntry::Hardlink) {
            header.set_link_name("SKILL.md").unwrap();
        }
        // Feed the fixture's exact name bytes to the reader instead of letting
        // the builder normalize separators or reject test-only names.
        header.as_mut_bytes()[..path.len()].copy_from_slice(path.as_bytes());
        header.set_cksum();
        builder.append(&header, bytes).unwrap();
    }
    builder.into_inner().unwrap()
}

fn zip_bytes(entries: &[(&str, FixtureEntry<'_>)]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let file_options =
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for &(path, kind) in entries {
        match kind {
            FixtureEntry::File(bytes) => {
                zip.start_file(path, file_options).unwrap();
                zip.write_all(bytes).unwrap();
            }
            FixtureEntry::Dir => zip.add_directory(path, file_options).unwrap(),
            FixtureEntry::Symlink => zip.add_symlink(path, "SKILL.md", file_options).unwrap(),
            FixtureEntry::Hardlink => panic!("ZIP fixture has no hardlink kind"),
        }
    }
    zip.finish().unwrap().into_inner()
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

fn pax_archive_with_large_extension(data: &[u8]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    builder.append_pax_extensions([("comment", data)]).unwrap();
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(0o644);
    header.set_size(SKILL.len() as u64);
    header.as_mut_bytes()[.."SKILL.md".len()].copy_from_slice(b"SKILL.md");
    header.set_cksum();
    builder.append(&header, SKILL).unwrap();
    builder.into_inner().unwrap()
}

fn pax_archive_with_size_override(data: &[u8]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    let size = data.len().to_string();
    builder
        .append_pax_extensions([("size", size.as_bytes())])
        .unwrap();
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(0o644);
    header.set_size(data.len() as u64);
    header.as_mut_bytes()[.."data".len()].copy_from_slice(b"data");
    header.set_cksum();
    builder.append(&header, data).unwrap();

    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(0o644);
    header.set_size(SKILL.len() as u64);
    header.as_mut_bytes()[.."SKILL.md".len()].copy_from_slice(b"SKILL.md");
    header.set_cksum();
    builder.append(&header, SKILL).unwrap();

    let mut bytes = builder.into_inner().unwrap();
    let header_offset = {
        let mut archive = tar::Archive::new(Cursor::new(bytes.as_slice()));
        let entry = archive.entries().unwrap().next().unwrap().unwrap();
        entry.raw_header_position() as usize
    };
    let mut header = tar::Header::new_gnu();
    header
        .as_mut_bytes()
        .copy_from_slice(&bytes[header_offset..header_offset + 512]);
    header.set_size(0);
    header.set_cksum();
    bytes[header_offset..header_offset + 512].copy_from_slice(header.as_bytes());
    bytes
}

struct FixedDownload(Vec<u8>);

impl TarballFetcher for FixedDownload {
    fn fetch(&self, _url: &str) -> Result<Vec<u8>, FetchError> {
        Ok(self.0.clone())
    }
}

struct FailedDownload;

impl TarballFetcher for FailedDownload {
    fn fetch(&self, _url: &str) -> Result<Vec<u8>, FetchError> {
        Err(FetchError::new("HTTP 404"))
    }
}

fn options(source: String, source_type: SourceType) -> StageOptions {
    StageOptions {
        source,
        source_type,
        name: None,
        subpath: None,
        sha256: None,
        tarball_fetcher: None,
        git_fetcher: None,
    }
}

fn https_options(suffix: &str, payload: Vec<u8>) -> StageOptions {
    let mut opts = options(
        format!("https://example.invalid/package.{suffix}"),
        SourceType::Https,
    );
    opts.tarball_fetcher = Some(Arc::new(FixedDownload(payload)));
    opts
}

fn write_reserved(path: &Path, entry: FixtureEntry<'_>) -> io::Result<()> {
    match entry {
        FixtureEntry::File(bytes) => fs::write(path, bytes),
        FixtureEntry::Dir => fs::create_dir(path),
        #[cfg(unix)]
        FixtureEntry::Symlink => std::os::unix::fs::symlink("SKILL.md", path),
        _ => panic!("unsupported on-disk fixture entry"),
    }
}

struct ReservedCheckout {
    reserved_name: &'static str,
    reserved_entry: FixtureEntry<'static>,
}

impl GitFetcher for ReservedCheckout {
    fn fetch_repo(&self, request: &GitFetchRequest) -> Result<GitFetchResult, FetchError> {
        let checkout = &request.dest_dir;
        let pkg = checkout.join("pkg");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(pkg.join("SKILL.md"), SKILL).unwrap();
        write_reserved(&pkg.join(self.reserved_name), self.reserved_entry).unwrap();
        Ok(GitFetchResult {
            checkout_dir: checkout.clone(),
            resolved_commit: "0123456789012345678901234567890123456789".into(),
        })
    }
}

fn must_reject_reserved(opts: &StageOptions, name: &str) {
    let result = StageStore::new().stage(opts);
    assert!(
        matches!(&result, Err(SkillMgrError::ReservedMetadata(path))
            if path.file_name().is_some_and(|actual| actual == name)),
        "expected ReservedMetadata for {name} in {:?}, got {result:?}",
        opts.source_type
    );
}

#[test]
fn reserved_install_metadata_is_rejected_before_preview() {
    let local_and_git = [
        (".install.json", FixtureEntry::File(b"external")),
        (".INSTALL.JSON", FixtureEntry::Dir),
        #[cfg(unix)]
        (".Install.Json", FixtureEntry::Symlink),
    ];
    for (name, entry) in local_and_git {
        let local = TestDir::new();
        fs::write(local.0.join("SKILL.md"), SKILL).unwrap();
        write_reserved(&local.0.join(name), entry).unwrap();
        must_reject_reserved(
            &options(local.0.to_str().unwrap().into(), SourceType::Local),
            name,
        );

        let mut opts = options(
            "https://example.invalid/source.git#tag".into(),
            SourceType::Git,
        );
        opts.subpath = Some("pkg".into());
        opts.git_fetcher = Some(Arc::new(ReservedCheckout {
            reserved_name: name,
            reserved_entry: entry,
        }));
        must_reject_reserved(&opts, name);
    }
    for (name, kind) in [
        (".install.json", FixtureEntry::File(b"external")),
        (".INSTALL.JSON", FixtureEntry::Dir),
        (".Install.Json", FixtureEntry::Symlink),
    ] {
        let archived_name = format!("top/{name}");
        let entries = [
            ("top/SKILL.md", FixtureEntry::File(SKILL)),
            (&archived_name, kind),
        ];
        must_reject_reserved(&https_options("tar", tar_bytes(&entries)), name);
        must_reject_reserved(&https_options("zip", zip_bytes(&entries)), name);
    }
    let entries = [
        ("top/SKILL.md", FixtureEntry::File(SKILL)),
        ("top/.install.json", FixtureEntry::Hardlink),
    ];
    must_reject_reserved(&https_options("tar", tar_bytes(&entries)), ".install.json");
}

#[test]
fn wrapped_archive_strips_exactly_one_directory_and_skips_links() {
    for (extension, bytes) in [
        (
            "tar",
            tar_bytes(&[
                ("top/SKILL.md", FixtureEntry::File(SKILL)),
                ("top/top/SKILL.md", FixtureEntry::File(b"nested content")),
                ("top/link", FixtureEntry::Symlink),
                ("top/hardlink", FixtureEntry::Hardlink),
            ]),
        ),
        (
            "zip",
            zip_bytes(&[
                ("top/SKILL.md", FixtureEntry::File(SKILL)),
                ("top/top/SKILL.md", FixtureEntry::File(b"nested content")),
                ("top/link", FixtureEntry::Symlink),
            ]),
        ),
    ] {
        let store = StageStore::new();
        let preview = store.stage(&https_options(extension, bytes)).unwrap();
        assert_eq!(preview.files, ["SKILL.md", "top/SKILL.md"]);
        assert_eq!(preview.body_preview, "# Body");
        assert_eq!(
            store
                .read_staged_file(&preview.stage_id, "top/SKILL.md")
                .unwrap(),
            b"nested content"
        );
    }
}

#[test]
fn standard_relative_tarball_publishes_at_both_levels() {
    let bytes = gzip(&tar_bytes(&[
        ("./", FixtureEntry::Dir),
        ("./SKILL.md", FixtureEntry::File(SKILL)),
        ("./docs//./reference.md", FixtureEntry::File(b"references")),
        (
            "./.git/objects/entry",
            FixtureEntry::File(b"version control data"),
        ),
        (
            "./docs/.install.json",
            FixtureEntry::File(b"nested metadata"),
        ),
    ]));
    let root = TestDir::new();
    let store = StageStore::new();
    for project in [false, true] {
        let mut options = https_options("tar.gz", bytes.clone());
        options.source.push_str("?download=1#tag");
        let preview = store.stage(&options).unwrap();
        assert_eq!(
            preview.files,
            ["SKILL.md", "docs/.install.json", "docs/reference.md"]
        );
        let published = store
            .commit(
                &preview.stage_id,
                &CommitOptions {
                    project,
                    project_dir: Some(root.0.clone()),
                    user_dir: Some(root.0.join("user")),
                    now: Some(123),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(fs::read(published.dir.join("SKILL.md")).unwrap(), SKILL);
        assert_eq!(
            fs::read(published.dir.join("docs/.install.json")).unwrap(),
            b"nested metadata"
        );
        let sidecar = published.dir.join(".install.json");
        if project {
            assert!(!sidecar.exists());
        } else {
            let record: serde_json::Value =
                serde_json::from_slice(&fs::read(sidecar).unwrap()).unwrap();
            assert_eq!(record["schema_version"], 1);
            assert_eq!(record["source"], options.source);
            assert_eq!(record["name"], "archive-skill");
            assert_eq!(record["installed_at"], 123);
            assert!(record.get("sha256").is_none());
        }
    }
}

#[test]
fn archives_reject_paths_unsafe_on_either_platform() {
    let cases = [
        "../outside",
        "docs/../other",
        "docs\\..\\other",
        "/absolute",
        "\\absolute",
        "C:/drive",
        "docs/SKILL.md:stream",
        "docs/trailing.",
        "docs/trailing ",
        "docs/cOn.txt",
        "docs/LPT9 .txt",
        "docs/COM¹.txt",
        "docs/LPT².txt",
        "docs/COM³.txt",
        ".",
    ];
    for path in cases {
        let entries = [
            ("SKILL.md", FixtureEntry::File(SKILL)),
            (path, FixtureEntry::File(b"x")),
        ];
        for (extension, bytes) in [("tar", tar_bytes(&entries)), ("zip", zip_bytes(&entries))] {
            let result = StageStore::new().stage(&https_options(extension, bytes));
            assert!(
                matches!(result, Err(SkillMgrError::UnsafeArchivePath(_))),
                "{extension} {path:?}: {result:?}"
            );
        }
    }
}

#[test]
fn zip_rejects_nul_inside_entry_name() {
    let entries = [
        ("SKILL.md", FixtureEntry::File(SKILL)),
        ("docs/name\0suffix", FixtureEntry::File(b"x")),
    ];
    let result = StageStore::new().stage(&https_options("zip", zip_bytes(&entries)));
    assert!(
        matches!(result, Err(SkillMgrError::UnsafeArchivePath(_))),
        "{result:?}"
    );
}

#[test]
fn zip_rejects_duplicate_central_directory_names() {
    let entries = [
        ("SKILL.md", FixtureEntry::File(SKILL)),
        ("link-one", FixtureEntry::Symlink),
        ("link-two", FixtureEntry::Symlink),
    ];
    let mut bytes = zip_bytes(&entries);
    // The ZIP writer requires unique names. Change the second name in
    // both headers without altering their lengths or data checksums.
    let occurrences: Vec<_> = bytes
        .windows(b"link-two".len())
        .enumerate()
        .filter_map(|(index, window)| (window == b"link-two").then_some(index))
        .collect();
    assert_eq!(occurrences.len(), 2);
    for index in occurrences {
        bytes[index..index + b"link-one".len()].copy_from_slice(b"link-one");
    }
    let result = StageStore::new().stage(&https_options("zip", bytes));
    assert!(
        matches!(result, Err(SkillMgrError::InvalidInput(detail)) if detail.contains("duplicate"))
    );
}

#[test]
fn archive_fetch_failure_is_returned_before_preview() {
    let mut options = options(
        "https://example.invalid/archive.tar.gz".into(),
        SourceType::Https,
    );
    options.tarball_fetcher = Some(Arc::new(FailedDownload));
    let result = StageStore::new().stage(&options);
    assert!(matches!(result, Err(SkillMgrError::Fetch(error)) if error.message() == "HTTP 404"));
}

#[test]
fn archive_entry_limit_counts_skipped_links() {
    let link_paths: Vec<_> = (0..MAX_ARCHIVE_ENTRIES)
        .map(|index| format!("link-{index}"))
        .collect();
    let mut entries = vec![("SKILL.md", FixtureEntry::File(SKILL))];
    entries.extend(
        link_paths
            .iter()
            .map(|path| (path.as_str(), FixtureEntry::Symlink)),
    );
    for (extension, bytes) in [("tar", tar_bytes(&entries)), ("zip", zip_bytes(&entries))] {
        let result = StageStore::new().stage(&https_options(extension, bytes));
        assert!(
            matches!(result, Err(SkillMgrError::ArchiveLimitExceeded(detail)) if detail.contains("entries"))
        );
    }
}

#[test]
fn archive_file_limit_counts_regular_files() {
    let paths: Vec<_> = (0..MAX_PACKAGE_FILES)
        .map(|index| format!("file-{index}"))
        .collect();
    let mut entries = vec![("SKILL.md", FixtureEntry::File(SKILL))];
    entries.extend(
        paths
            .iter()
            .map(|path| (path.as_str(), FixtureEntry::File(b""))),
    );
    for (extension, bytes) in [("tar", tar_bytes(&entries)), ("zip", zip_bytes(&entries))] {
        let result = StageStore::new().stage(&https_options(extension, bytes));
        assert!(
            matches!(result, Err(SkillMgrError::ArchiveLimitExceeded(detail)) if detail.contains("regular files"))
        );
    }
}

#[test]
fn compressed_archive_rejects_even_one_byte_over_extraction_limit() {
    let data = vec![0; MAX_ARCHIVE_EXTRACTED_BYTES as usize - SKILL.len() + 1];
    let entries = [
        ("SKILL.md", FixtureEntry::File(SKILL)),
        ("data", FixtureEntry::File(&data)),
    ];
    for (extension, bytes) in [
        ("tgz", gzip(&tar_bytes(&entries))),
        ("zip", zip_bytes(&entries)),
    ] {
        let result = StageStore::new().stage(&https_options(extension, bytes));
        assert!(
            matches!(result, Err(SkillMgrError::ArchiveLimitExceeded(detail)) if detail.contains("extracted bytes"))
        );
    }
}

#[test]
fn compressed_tar_counts_skipped_git_payload_against_extraction_limit() {
    let data = vec![0; MAX_ARCHIVE_EXTRACTED_BYTES as usize + 1];
    let bytes = gzip(&tar_bytes(&[
        (".git/pad", FixtureEntry::File(&data)),
        ("SKILL.md", FixtureEntry::File(SKILL)),
    ]));

    let result = StageStore::new().stage(&https_options("tgz", bytes));

    assert!(
        matches!(&result, Err(SkillMgrError::ArchiveLimitExceeded(detail)) if detail.contains("extracted bytes")),
        "{result:?}"
    );
}

#[test]
fn compressed_tar_accepts_exact_extraction_limit_with_tar_overhead() {
    let data = vec![0; MAX_ARCHIVE_EXTRACTED_BYTES as usize - SKILL.len()];
    let bytes = gzip(&tar_bytes(&[
        ("SKILL.md", FixtureEntry::File(SKILL)),
        ("data", FixtureEntry::File(&data)),
    ]));

    let preview = StageStore::new()
        .stage(&https_options("tgz", bytes))
        .unwrap();

    assert_eq!(preview.files, ["SKILL.md", "data"]);
}

#[test]
fn compressed_tar_counts_pax_extension_payload_against_extraction_limit() {
    let metadata = vec![b'x'; MAX_ARCHIVE_EXTRACTED_BYTES as usize + 1];
    let bytes = gzip(&pax_archive_with_large_extension(&metadata));

    let result = StageStore::new().stage(&https_options("tgz", bytes));

    assert!(matches!(
        &result,
        Err(SkillMgrError::ArchiveLimitExceeded(detail)) if detail.contains("extracted bytes")
    ));
}

#[test]
fn compressed_tar_payload_scan_respects_pax_size_override() {
    let bytes = gzip(&pax_archive_with_size_override(b"payload"));
    let store = StageStore::new();

    let preview = store.stage(&https_options("tgz", bytes)).unwrap();

    assert_eq!(preview.files, ["SKILL.md", "data"]);
    assert_eq!(
        store.read_staged_file(&preview.stage_id, "data").unwrap(),
        b"payload"
    );
}

#[test]
fn compressed_tar_payload_scan_keeps_gnu_sparse_extension_positions() {
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::GNUSparse);
    header.set_mode(0o644);
    header.set_size(513);
    header.as_mut_bytes()[..".git/sparse".len()].copy_from_slice(b".git/sparse");
    let gnu = header.as_gnu_mut().unwrap();
    gnu.set_real_size(1025);
    gnu.sparse[0].set_offset(0);
    gnu.sparse[0].set_length(512);
    gnu.isextended[0] = 1;
    header.set_cksum();
    builder.append(&header, vec![b'a'; 513].as_slice()).unwrap();

    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(0o644);
    header.set_size(SKILL.len() as u64);
    header.as_mut_bytes()[.."SKILL.md".len()].copy_from_slice(b"SKILL.md");
    header.set_cksum();
    builder.append(&header, SKILL).unwrap();

    let mut raw = builder.into_inner().unwrap();
    let mut extension = tar::GnuExtSparseHeader::new();
    extension.sparse_mut()[0].set_offset(1024);
    extension.sparse_mut()[0].set_length(1);
    raw.splice(512..512, extension.as_bytes().iter().copied());
    let bytes = gzip(&raw);

    let preview = StageStore::new()
        .stage(&https_options("tgz", bytes))
        .unwrap();

    assert_eq!(preview.files, ["SKILL.md"]);
}

#[test]
fn compressed_tar_counts_hidden_extension_headers_toward_entry_limit() {
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(0o644);
    header.set_size(SKILL.len() as u64);
    header.as_mut_bytes()[.."SKILL.md".len()].copy_from_slice(b"SKILL.md");
    header.set_cksum();
    builder.append(&header, SKILL).unwrap();

    for index in 0..(MAX_ARCHIVE_ENTRIES / 2 + 1) {
        builder
            .append_pax_extensions([("comment", b"x".as_slice())])
            .unwrap();
        let name = format!("dir-{index}");
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_mode(0o644);
        header.set_size(0);
        header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        header.set_cksum();
        builder.append(&header, &[][..]).unwrap();
    }
    let bytes = gzip(&builder.into_inner().unwrap());

    let result = StageStore::new().stage(&https_options("tgz", bytes));

    assert!(matches!(
        &result,
        Err(SkillMgrError::ArchiveLimitExceeded(detail)) if detail.contains("entries")
    ));
}
