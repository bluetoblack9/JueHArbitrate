use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use arbitrate_state::assets::{
    AssetsError, DEFAULT_MAX_DOC_BYTES, DEFAULT_MAX_IMAGE_BYTES, load_doc_bytes,
    load_doc_bytes_with_max, load_image_data_url, load_image_data_url_with_max, read_image_source,
    resolve_path, store_doc, store_doc_file, store_doc_file_with_max, store_doc_with_max,
    store_file, store_file_with_max, store_image, store_image_with_max,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};

static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestTempDir {
    path: PathBuf,
}

impl TestTempDir {
    fn new(label: &str) -> Self {
        let n = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "arbitrate-state-assets-it-{label}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create test temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn expected_hex_prefix(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut hex = String::with_capacity(12);
    for b in &digest[..6] {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

fn create_file_symlink(target: &Path, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(target, link)
    }
}

fn list_tmp_files(dir: &Path) -> Vec<PathBuf> {
    if !dir.exists() {
        return Vec::new();
    }
    std::fs::read_dir(dir)
        .expect("read_dir")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let is_tmp = path.extension().and_then(|e| e.to_str()) == Some("tmp");
            is_tmp.then_some(path)
        })
        .collect()
}

#[test]
fn store_image_content_addressed_and_dedup() {
    let tmp = TestTempDir::new("img-dedup");
    let dir = tmp.path().join("assets");

    let data = b"\x89PNG\r\n\x1a\nfake-png-body";
    let expected = format!("{}.png", expected_hex_prefix(data));

    let first = store_image(&dir, "Screenshot.PNG", data).expect("store image");
    assert_eq!(first, expected);
    assert_eq!(std::fs::read(dir.join(&first)).expect("read stored"), data);

    let second = store_image(&dir, "duplicate.png", data).expect("dedup image");
    assert_eq!(second, first);

    for (orig, ext) in [
        ("a.JPG", ".jpg"),
        ("b.JPEG", ".jpeg"),
        ("c.WebP", ".webp"),
        ("d.GiF", ".gif"),
    ] {
        let payload = format!("payload-{orig}").into_bytes();
        let stored = store_image(&dir, orig, &payload).expect("store supported image ext");
        assert_eq!(stored, format!("{}{}", expected_hex_prefix(&payload), ext));
    }
}

#[test]
fn store_image_rejects_unsupported_and_doc_extensions() {
    let tmp = TestTempDir::new("img-bad-ext");
    let dir = tmp.path().join("assets");

    for bad in [
        "note.txt",
        "vector.svg",
        "noext",
        "",
        "doc.pdf",
        "doc.PDF",
        "word.doc",
        "word.docx",
        "slides.ppt",
        "slides.PPTX",
    ] {
        let err = store_image(&dir, bad, b"bytes").expect_err("reject non-image ext");
        assert!(
            matches!(err, AssetsError::UnsupportedImageExt(_)),
            "expected UnsupportedImageExt for {bad:?}, got {err:?}"
        );
    }
    assert!(!dir.exists());
}

#[test]
fn store_image_enforces_size_cap_without_global_mutation() {
    assert_eq!(DEFAULT_MAX_IMAGE_BYTES, 32 << 20);
    assert_eq!(DEFAULT_MAX_DOC_BYTES, 100 << 20);

    let tmp = TestTempDir::new("img-cap");
    let dir = tmp.path().join("assets");

    let too_big = vec![b'x'; 17];
    let err = store_image_with_max(&dir, "big.png", &too_big, 16).expect_err("reject oversize");
    assert!(matches!(
        err,
        AssetsError::Oversize {
            size: 17,
            max: 16,
            ..
        }
    ));
    assert!(!dir.exists());

    let exact = vec![b'x'; 16];
    let stored = store_image_with_max(&dir, "exact.png", &exact, 16).expect("store exact limit");
    assert_eq!(std::fs::read(dir.join(stored)).expect("read"), exact);
}

#[test]
fn load_image_returns_base64_data_url() {
    let tmp = TestTempDir::new("img-load-url");
    let dir = tmp.path().join("assets");

    for (orig, mime) in [
        ("img.png", "image/png"),
        ("img.jpg", "image/jpeg"),
        ("img.jpeg", "image/jpeg"),
        ("img.webp", "image/webp"),
        ("img.gif", "image/gif"),
    ] {
        let payload = format!("data-for-{orig}").into_bytes();
        let name = store_image(&dir, orig, &payload).expect("store image");
        let url = load_image_data_url(&dir, &name).expect("load image data url");
        assert_eq!(
            url,
            format!("data:{mime};base64,{}", STANDARD.encode(&payload))
        );
    }

    let doc_payload = b"%PDF-1.7 test";
    let doc_name = store_doc(&dir, "manual.pdf", doc_payload).expect("store doc");
    let doc_url = load_image_data_url(&dir, &doc_name).expect("fallback mime for non-image ext");
    assert_eq!(
        doc_url,
        format!(
            "data:application/octet-stream;base64,{}",
            STANDARD.encode(doc_payload)
        )
    );
}

#[test]
fn load_image_and_doc_missing_return_not_found_error() {
    let tmp = TestTempDir::new("missing");
    let dir = tmp.path().join("assets");
    std::fs::create_dir_all(&dir).expect("create dir");

    let img_err = load_image_data_url(&dir, "ab12cd34ef56.png").expect_err("missing image");
    assert!(matches!(
        img_err,
        AssetsError::NotFound { ref name, ref path }
            if name == "ab12cd34ef56.png" && path == &dir.join("ab12cd34ef56.png")
    ));

    let doc_err = load_doc_bytes(&dir, "ab12cd34ef56.pdf").expect_err("missing doc");
    assert!(matches!(
        doc_err,
        AssetsError::NotFound { ref name, ref path }
            if name == "ab12cd34ef56.pdf" && path == &dir.join("ab12cd34ef56.pdf")
    ));
}

#[test]
fn resolve_path_rejects_cross_os_traversal_and_accepts_flat_names() {
    let dir = Path::new("/tmp/arbitrate-assets-root");

    for bad in [
        "",
        ".",
        "..",
        "../secret.png",
        "..\\secret.png",
        "sub/file.png",
        "sub\\file.png",
        "a..b.png",
        "C:file.png",
        "file:stream.png",
        "bad\0name.png",
        "/abs.png",
        "\\abs.png",
    ] {
        let err = resolve_path(dir, bad).expect_err("reject invalid asset name");
        assert!(
            matches!(err, AssetsError::InvalidName(_)),
            "expected InvalidName for {bad:?}, got {err:?}"
        );
    }

    for good in ["ab12cd34ef56.png", "report.v1.pdf"] {
        let resolved = resolve_path(dir, good).expect("accept flat name");
        assert_eq!(resolved, dir.join(good));
    }
}

#[test]
fn store_file_reads_and_stores() {
    let tmp = TestTempDir::new("store-file");
    let assets_dir = tmp.path().join("assets");
    let src_dir = tmp.path().join("src");
    std::fs::create_dir_all(&src_dir).expect("create src dir");

    let src_path = src_dir.join("photo.PNG");
    let payload = b"raw-file-png-content";
    std::fs::write(&src_path, payload).expect("write src file");

    let name = store_file(&assets_dir, &src_path).expect("store_file");
    assert_eq!(name, format!("{}.png", expected_hex_prefix(payload)));
    assert_eq!(
        std::fs::read(assets_dir.join(&name)).expect("read stored"),
        payload
    );

    let url = load_image_data_url(&assets_dir, &name).expect("load stored image");
    assert_eq!(
        url,
        format!("data:image/png;base64,{}", STANDARD.encode(payload))
    );

    let bad_src = src_dir.join("manual.pdf");
    std::fs::write(&bad_src, b"%PDF").expect("write pdf");
    let bad_err = store_file(&assets_dir, &bad_src).expect_err("reject doc in store_file");
    assert!(matches!(bad_err, AssetsError::UnsupportedImageExt(_)));

    let missing_err =
        store_file(&assets_dir, &src_dir.join("missing.png")).expect_err("missing src");
    assert!(matches!(missing_err, AssetsError::Io { .. }));
}

#[test]
fn store_doc_content_addressed_dedup_ext_and_cap() {
    let tmp = TestTempDir::new("store-doc");
    let dir = tmp.path().join("assets");

    for (orig, ext) in [
        ("a.PDF", ".pdf"),
        ("b.Doc", ".doc"),
        ("c.DOCX", ".docx"),
        ("d.ppt", ".ppt"),
        ("e.PPTX", ".pptx"),
    ] {
        let payload = format!("doc-payload-{orig}").into_bytes();
        let name = store_doc(&dir, orig, &payload).expect("store doc");
        assert_eq!(name, format!("{}{}", expected_hex_prefix(&payload), ext));
        let dedup = store_doc(&dir, "same.pdf", &payload);
        if ext == ".pdf" {
            assert_eq!(dedup.expect("dedup pdf"), name);
        }
    }

    for bad in [
        "img.png", "img.jpg", "img.jpeg", "img.webp", "img.gif", "note.txt", "noext", "",
    ] {
        let err = store_doc(&dir, bad, b"data").expect_err("reject non-doc ext");
        assert!(
            matches!(err, AssetsError::UnsupportedDocExt(_)),
            "expected UnsupportedDocExt for {bad:?}, got {err:?}"
        );
    }

    let cap_err = store_doc_with_max(&dir, "big.pdf", &[b'z'; 33], 32).expect_err("doc cap");
    assert!(matches!(
        cap_err,
        AssetsError::Oversize {
            size: 33,
            max: 32,
            ..
        }
    ));

    let src = tmp.path().join("deck.PPTX");
    std::fs::write(&src, b"pptx-bytes").expect("write src doc");
    let stored_file = store_doc_file(&dir, &src).expect("store_doc_file");
    assert_eq!(
        stored_file,
        format!("{}.pptx", expected_hex_prefix(b"pptx-bytes"))
    );
    assert_eq!(
        load_doc_bytes(&dir, &stored_file).expect("load doc"),
        b"pptx-bytes"
    );
}

#[test]
fn load_doc_bytes_guards_traversal_missing_and_cap() {
    let tmp = TestTempDir::new("load-doc");
    let dir = tmp.path().join("assets");
    std::fs::create_dir_all(&dir).expect("create dir");

    for bad in [
        "", ".", "..", "../a.pdf", "a/b.pdf", "a\\b.pdf", "C:a.pdf", "a\0.pdf",
    ] {
        let err = load_doc_bytes(&dir, bad).expect_err("reject traversal");
        assert!(matches!(err, AssetsError::InvalidName(_)));
    }

    let missing = load_doc_bytes(&dir, "001122334455.pdf").expect_err("missing");
    assert!(matches!(missing, AssetsError::NotFound { .. }));

    let payload = vec![b'D'; 64];
    let name = store_doc(&dir, "spec.pdf", &payload).expect("store doc");
    assert_eq!(load_doc_bytes(&dir, &name).expect("load doc"), payload);

    let cap_err = load_doc_bytes_with_max(&dir, &name, 63).expect_err("doc load cap");
    assert!(matches!(
        cap_err,
        AssetsError::Oversize {
            size: 64,
            max: 63,
            ..
        }
    ));
}

#[test]
fn bounded_read_stops_at_max_plus_one_and_rejects_non_regular_file() {
    let tmp = TestTempDir::new("bounded-and-nonregular");
    let assets_dir = tmp.path().join("assets");
    std::fs::create_dir_all(&assets_dir).expect("create assets dir");

    // 1. Oversize files on disk for all four bounded entry points.
    let big_img_src = tmp.path().join("big.png");
    let big_doc_src = tmp.path().join("big.pdf");
    std::fs::write(&big_img_src, vec![b'I'; 40]).expect("write big img");
    std::fs::write(&big_doc_src, vec![b'D'; 40]).expect("write big doc");

    let err = store_file_with_max(&assets_dir, &big_img_src, 32).expect_err("store_file cap");
    assert!(matches!(err, AssetsError::Oversize { max: 32, .. }));

    let err =
        store_doc_file_with_max(&assets_dir, &big_doc_src, 32).expect_err("store_doc_file cap");
    assert!(matches!(err, AssetsError::Oversize { max: 32, .. }));

    let stored_img = store_image(&assets_dir, "big.png", &[b'I'; 40]).expect("store img");
    let stored_doc = store_doc(&assets_dir, "big.pdf", &[b'D'; 40]).expect("store doc");

    let err = load_image_data_url_with_max(&assets_dir, &stored_img, 32)
        .expect_err("load_image_data_url_with_max cap");
    assert!(matches!(err, AssetsError::Oversize { max: 32, .. }));

    let err = load_doc_bytes_with_max(&assets_dir, &stored_doc, 32)
        .expect_err("load_doc_bytes_with_max cap");
    assert!(matches!(err, AssetsError::Oversize { max: 32, .. }));

    // 2. Directory at source/managed paths -> NotRegularFile for all four entry points.
    let dir_img_src = tmp.path().join("dir_src.png");
    let dir_doc_src = tmp.path().join("dir_src.pdf");
    std::fs::create_dir_all(&dir_img_src).expect("create dir img src");
    std::fs::create_dir_all(&dir_doc_src).expect("create dir doc src");

    let dir_img_managed = assets_dir.join("0123456789ab.png");
    let dir_doc_managed = assets_dir.join("0123456789ab.pdf");
    std::fs::create_dir_all(&dir_img_managed).expect("create dir img managed");
    std::fs::create_dir_all(&dir_doc_managed).expect("create dir doc managed");

    assert!(matches!(
        store_file_with_max(&assets_dir, &dir_img_src, 64),
        Err(AssetsError::NotRegularFile { .. })
    ));
    assert!(matches!(
        store_doc_file_with_max(&assets_dir, &dir_doc_src, 64),
        Err(AssetsError::NotRegularFile { .. })
    ));
    assert!(matches!(
        load_image_data_url_with_max(&assets_dir, "0123456789ab.png", 64),
        Err(AssetsError::NotRegularFile { .. })
    ));
    assert!(matches!(
        load_doc_bytes_with_max(&assets_dir, "0123456789ab.pdf", 64),
        Err(AssetsError::NotRegularFile { .. })
    ));

    // 3. Unix FIFO at source/managed paths -> NotRegularFile immediately without hanging.
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let make_fifo = |p: &Path| {
            let c_path = CString::new(p.as_os_str().as_bytes()).expect("cstr path");
            // SAFETY: `c_path` is a valid NUL-terminated path string.
            let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
            assert_eq!(rc, 0, "mkfifo failed at {}", p.display());
        };

        let fifo_img_src = tmp.path().join("fifo_src.png");
        let fifo_doc_src = tmp.path().join("fifo_src.pdf");
        let fifo_img_managed = assets_dir.join("fedcba987654.png");
        let fifo_doc_managed = assets_dir.join("fedcba987654.pdf");

        make_fifo(&fifo_img_src);
        make_fifo(&fifo_doc_src);
        make_fifo(&fifo_img_managed);
        make_fifo(&fifo_doc_managed);

        assert!(matches!(
            store_file_with_max(&assets_dir, &fifo_img_src, 64),
            Err(AssetsError::NotRegularFile { .. })
        ));
        assert!(matches!(
            store_doc_file_with_max(&assets_dir, &fifo_doc_src, 64),
            Err(AssetsError::NotRegularFile { .. })
        ));
        assert!(matches!(
            load_image_data_url_with_max(&assets_dir, "fedcba987654.png", 64),
            Err(AssetsError::NotRegularFile { .. })
        ));
        assert!(matches!(
            load_doc_bytes_with_max(&assets_dir, "fedcba987654.pdf", 64),
            Err(AssetsError::NotRegularFile { .. })
        ));
    }
}

#[test]
fn managed_asset_load_and_dedup_reject_links() {
    let tmp = TestTempDir::new("managed-links");
    let assets_dir = tmp.path().join("assets");
    let import_dir = tmp.path().join("imported");
    let outside_dir = tmp.path().join("outside");
    std::fs::create_dir_all(&assets_dir).expect("create assets_dir");
    std::fs::create_dir_all(&outside_dir).expect("create outside_dir");

    let img_payload = b"outside-secret-image-bytes";
    let doc_payload = b"outside-secret-doc-bytes";
    let outside_img = outside_dir.join("target.png");
    let outside_doc = outside_dir.join("target.pdf");
    std::fs::write(&outside_img, img_payload).expect("write outside img");
    std::fs::write(&outside_doc, doc_payload).expect("write outside doc");

    let img_name = format!("{}.png", expected_hex_prefix(img_payload));
    let doc_name = format!("{}.pdf", expected_hex_prefix(doc_payload));
    let managed_img_link = assets_dir.join(&img_name);
    let managed_doc_link = assets_dir.join(&doc_name);

    let mut stderr = io::stderr();

    if let Err(e) = create_file_symlink(&outside_img, &managed_img_link) {
        #[cfg(windows)]
        if e.raw_os_error() == Some(1314) {
            let _ = writeln!(
                stderr,
                "managed_asset_load_and_dedup_reject_links: SKIPPED (windows privilege 1314: {e})"
            );
            return;
        }
        panic!("create managed image symlink failed: {e}");
    }
    if let Err(e) = create_file_symlink(&outside_doc, &managed_doc_link) {
        #[cfg(windows)]
        if e.raw_os_error() == Some(1314) {
            let _ = writeln!(
                stderr,
                "managed_asset_load_and_dedup_reject_links: SKIPPED (windows privilege 1314: {e})"
            );
            return;
        }
        panic!("create managed doc symlink failed: {e}");
    }

    assert!(matches!(
        load_image_data_url(&assets_dir, &img_name),
        Err(AssetsError::NotRegularFile { .. })
    ));
    assert!(matches!(
        load_doc_bytes(&assets_dir, &doc_name),
        Err(AssetsError::NotRegularFile { .. })
    ));
    assert!(matches!(
        store_image(&assets_dir, "dup.png", img_payload),
        Err(AssetsError::NotRegularFile { .. })
    ));
    assert!(matches!(
        store_doc(&assets_dir, "dup.pdf", doc_payload),
        Err(AssetsError::NotRegularFile { .. })
    ));

    assert!(
        std::fs::symlink_metadata(&managed_img_link)
            .expect("img link meta")
            .file_type()
            .is_symlink()
    );
    assert!(
        std::fs::symlink_metadata(&managed_doc_link)
            .expect("doc link meta")
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read(&outside_img).expect("outside img preserved"),
        img_payload
    );
    assert_eq!(
        std::fs::read(&outside_doc).expect("outside doc preserved"),
        doc_payload
    );
    assert!(list_tmp_files(&assets_dir).is_empty());

    // Explicit source symlinks passed to store_file / store_doc_file follow to regular file targets.
    let explicit_img_link = outside_dir.join("link_source.png");
    let explicit_doc_link = outside_dir.join("link_source.pdf");
    create_file_symlink(&outside_img, &explicit_img_link).expect("create explicit img symlink");
    create_file_symlink(&outside_doc, &explicit_doc_link).expect("create explicit doc symlink");

    let imported_img = store_file(&import_dir, &explicit_img_link).expect("import linked image");
    assert_eq!(imported_img, img_name);
    assert_eq!(
        std::fs::read(import_dir.join(&imported_img)).expect("read imported img"),
        img_payload
    );

    let imported_doc = store_doc_file(&import_dir, &explicit_doc_link).expect("import linked doc");
    assert_eq!(imported_doc, doc_name);
    assert_eq!(
        std::fs::read(import_dir.join(&imported_doc)).expect("read imported doc"),
        doc_payload
    );

    let _ = writeln!(
        stderr,
        "managed_asset_load_and_dedup_reject_links: PASSED (rejected managed symlinks; imported explicit source symlinks)"
    );
}

#[test]
fn read_image_source_validates_mime_and_regular_file() {
    let tmp = TestTempDir::new("read-image-source");
    let png = tmp.path.join("pic.png");
    std::fs::write(&png, b"\x89PNG\r\n\x1a\n1234").unwrap();
    let (mime, bytes) = read_image_source(&png).unwrap();
    assert_eq!(mime, "image/png");
    assert_eq!(bytes, b"\x89PNG\r\n\x1a\n1234");

    let bmp = tmp.path.join("unsupported.bmp");
    std::fs::write(&bmp, b"BM1234").unwrap();
    assert!(matches!(
        read_image_source(&bmp),
        Err(AssetsError::UnsupportedImageExt(_))
    ));

    let dir = tmp.path.join("dir.png");
    std::fs::create_dir(&dir).unwrap();
    assert!(matches!(
        read_image_source(&dir),
        Err(AssetsError::NotRegularFile { .. })
    ));
}
