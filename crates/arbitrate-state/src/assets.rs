//! Project-scoped content-addressed image and document asset store.

use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};

use crate::atomic;

/// Default maximum size for stored/loaded images (32 MiB).
pub const DEFAULT_MAX_IMAGE_BYTES: usize = 32 << 20;

/// Default maximum size for stored/loaded documents (100 MiB).
pub const DEFAULT_MAX_DOC_BYTES: usize = 100 << 20;

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

/// Errors returned by project asset store operations.
#[derive(Debug)]
pub enum AssetsError {
    UnsupportedImageExt(String),
    UnsupportedDocExt(String),
    Oversize {
        kind: &'static str,
        size: usize,
        max: usize,
    },
    InvalidName(String),
    NotRegularFile {
        path: PathBuf,
    },
    NotFound {
        name: String,
        path: PathBuf,
    },
    Io {
        path: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for AssetsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedImageExt(ext) => write!(f, "unsupported image extension: {ext:?}"),
            Self::UnsupportedDocExt(ext) => write!(f, "unsupported document extension: {ext:?}"),
            Self::Oversize { kind, size, max } => {
                write!(f, "{kind} exceeds maximum size ({size} > {max} bytes)")
            }
            Self::InvalidName(name) => write!(f, "invalid asset name: {name:?}"),
            Self::NotRegularFile { path } => {
                write!(f, "asset path is not a regular file: {}", path.display())
            }
            Self::NotFound { name, path } => {
                write!(f, "asset {name:?} not found at {}", path.display())
            }
            Self::Io { path, source } => {
                if path.as_os_str().is_empty() {
                    write!(f, "asset I/O error: {source}")
                } else {
                    write!(f, "asset I/O error at {}: {source}", path.display())
                }
            }
        }
    }
}

impl std::error::Error for AssetsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const fn managed_windows_custom_flags() -> u32 {
    FILE_FLAG_OPEN_REPARSE_POINT
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const fn windows_metadata_is_non_reparse_regular_file(
    is_file: bool,
    file_attributes: u32,
) -> bool {
    is_file && (file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) == 0
}

fn normalized_ext_for_error(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default()
}

fn image_ext_and_mime(path: &Path) -> Option<(&'static str, &'static str)> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("png") {
        Some((".png", "image/png"))
    } else if ext.eq_ignore_ascii_case("jpg") {
        Some((".jpg", "image/jpeg"))
    } else if ext.eq_ignore_ascii_case("jpeg") {
        Some((".jpeg", "image/jpeg"))
    } else if ext.eq_ignore_ascii_case("webp") {
        Some((".webp", "image/webp"))
    } else if ext.eq_ignore_ascii_case("gif") {
        Some((".gif", "image/gif"))
    } else {
        None
    }
}

fn validate_image_ext(path: &Path) -> Result<&'static str, AssetsError> {
    image_ext_and_mime(path)
        .map(|(ext, _)| ext)
        .ok_or_else(|| AssetsError::UnsupportedImageExt(normalized_ext_for_error(path)))
}

fn validate_doc_ext(path: &Path) -> Result<&'static str, AssetsError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if ext.eq_ignore_ascii_case("pdf") {
        Ok(".pdf")
    } else if ext.eq_ignore_ascii_case("doc") {
        Ok(".doc")
    } else if ext.eq_ignore_ascii_case("docx") {
        Ok(".docx")
    } else if ext.eq_ignore_ascii_case("ppt") {
        Ok(".ppt")
    } else if ext.eq_ignore_ascii_case("pptx") {
        Ok(".pptx")
    } else {
        Err(AssetsError::UnsupportedDocExt(normalized_ext_for_error(
            path,
        )))
    }
}

fn content_addressed_name(data: &[u8], ext: &str) -> String {
    let digest = Sha256::digest(data);
    let mut name = String::with_capacity(12 + ext.len());
    for byte in &digest[..6] {
        use std::fmt::Write as _;
        let _ = write!(name, "{byte:02x}");
    }
    name.push_str(ext);
    name
}

enum OpenPolicy<'a> {
    Managed { asset_name: &'a str },
    ExplicitSource,
}

fn is_managed_regular_file_metadata(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        windows_metadata_is_non_reparse_regular_file(meta.is_file(), meta.file_attributes())
    }
    #[cfg(not(windows))]
    {
        meta.is_file()
    }
}

fn open_regular_file(path: &Path, policy: OpenPolicy<'_>) -> Result<File, AssetsError> {
    match policy {
        OpenPolicy::Managed { asset_name } => {
            let pre_meta = match std::fs::symlink_metadata(path) {
                Ok(meta) => meta,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    return Err(AssetsError::NotFound {
                        name: asset_name.to_string(),
                        path: path.to_path_buf(),
                    });
                }
                Err(source) => {
                    return Err(AssetsError::Io {
                        path: path.to_path_buf(),
                        source,
                    });
                }
            };
            if !is_managed_regular_file_metadata(&pre_meta) {
                return Err(AssetsError::NotRegularFile {
                    path: path.to_path_buf(),
                });
            }
            #[cfg(test)]
            tests::run_before_managed_open_hook(path);
        }
        OpenPolicy::ExplicitSource => {
            let pre_meta = std::fs::metadata(path).map_err(|source| AssetsError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            if !pre_meta.is_file() {
                return Err(AssetsError::NotRegularFile {
                    path: path.to_path_buf(),
                });
            }
        }
    }

    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        let flags = match policy {
            OpenPolicy::Managed { .. } => libc::O_NONBLOCK | libc::O_NOFOLLOW,
            OpenPolicy::ExplicitSource => libc::O_NONBLOCK,
        };
        opts.custom_flags(flags);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        if matches!(policy, OpenPolicy::Managed { .. }) {
            opts.custom_flags(managed_windows_custom_flags());
        }
    }

    let file = match opts.open(path) {
        Ok(file) => file,
        Err(err) => {
            if let OpenPolicy::Managed { asset_name } = policy
                && err.kind() == io::ErrorKind::NotFound
            {
                return Err(AssetsError::NotFound {
                    name: asset_name.to_string(),
                    path: path.to_path_buf(),
                });
            }
            #[cfg(unix)]
            if matches!(policy, OpenPolicy::Managed { .. })
                && err.raw_os_error() == Some(libc::ELOOP)
            {
                return Err(AssetsError::NotRegularFile {
                    path: path.to_path_buf(),
                });
            }
            return Err(AssetsError::Io {
                path: path.to_path_buf(),
                source: err,
            });
        }
    };

    let open_meta = file.metadata().map_err(|source| AssetsError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let valid_handle = match policy {
        OpenPolicy::Managed { .. } => is_managed_regular_file_metadata(&open_meta),
        OpenPolicy::ExplicitSource => open_meta.is_file(),
    };
    if !valid_handle {
        return Err(AssetsError::NotRegularFile {
            path: path.to_path_buf(),
        });
    }

    Ok(file)
}

fn open_managed_regular_file(path: &Path, asset_name: &str) -> Result<File, AssetsError> {
    open_regular_file(path, OpenPolicy::Managed { asset_name })
}

fn open_explicit_source_regular_file(path: &Path) -> Result<File, AssetsError> {
    open_regular_file(path, OpenPolicy::ExplicitSource)
}

pub(crate) fn read_bounded_from_reader<R: Read>(
    reader: R,
    kind: &'static str,
    max_bytes: usize,
) -> Result<Vec<u8>, AssetsError> {
    let limit = (max_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();
    reader
        .take(limit)
        .read_to_end(&mut buf)
        .map_err(|source| AssetsError::Io {
            path: PathBuf::new(),
            source,
        })?;
    if buf.len() > max_bytes {
        return Err(AssetsError::Oversize {
            kind,
            size: buf.len(),
            max: max_bytes,
        });
    }
    Ok(buf)
}

fn read_bounded_asset(
    file: File,
    path: &Path,
    kind: &'static str,
    max_bytes: usize,
) -> Result<Vec<u8>, AssetsError> {
    let meta = file.metadata().map_err(|source| AssetsError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if meta.len() > max_bytes as u64 {
        return Err(AssetsError::Oversize {
            kind,
            size: usize::try_from(meta.len()).unwrap_or(usize::MAX),
            max: max_bytes,
        });
    }
    read_bounded_from_reader(file, kind, max_bytes).map_err(|err| match err {
        AssetsError::Io { source, .. } => AssetsError::Io {
            path: path.to_path_buf(),
            source,
        },
        other => other,
    })
}

fn store_bytes(
    dir: &Path,
    ext: &str,
    data: &[u8],
    kind: &'static str,
    max_bytes: usize,
) -> Result<String, AssetsError> {
    if data.len() > max_bytes {
        return Err(AssetsError::Oversize {
            kind,
            size: data.len(),
            max: max_bytes,
        });
    }
    let name = content_addressed_name(data, ext);
    let dst = resolve_path(dir, &name)?;
    match open_managed_regular_file(&dst, &name) {
        Ok(_existing) => return Ok(name),
        Err(AssetsError::NotFound { .. }) => {}
        Err(err) => return Err(err),
    }

    atomic::ensure_dir_0700(dir).map_err(|source| AssetsError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    #[cfg(test)]
    tests::run_before_atomic_write_hook(&dst);
    atomic::write_atomic_0600(&dst, data)
        .map_err(|source| AssetsError::Io { path: dst, source })?;
    Ok(name)
}

fn store_from_source_file<F>(
    dir: &Path,
    src: &Path,
    kind: &'static str,
    max_bytes: usize,
    validate_ext: F,
) -> Result<String, AssetsError>
where
    F: FnOnce(&Path) -> Result<&'static str, AssetsError>,
{
    let file = open_explicit_source_regular_file(src)?;
    let ext = validate_ext(src)?;
    let bytes = read_bounded_asset(file, src, kind, max_bytes)?;
    store_bytes(dir, ext, &bytes, kind, max_bytes)
}

fn load_managed_asset(
    dir: &Path,
    asset: &str,
    kind: &'static str,
    max_bytes: usize,
) -> Result<Vec<u8>, AssetsError> {
    let path = resolve_path(dir, asset)?;
    let file = open_managed_regular_file(&path, asset)?;
    read_bounded_asset(file, &path, kind, max_bytes)
}

/// Validates a flat managed asset filename and resolves it inside `dir`.
pub fn resolve_path(dir: &Path, asset: &str) -> Result<PathBuf, AssetsError> {
    if asset.is_empty()
        || asset == "."
        || asset == ".."
        || asset.contains("..")
        || asset.contains('/')
        || asset.contains('\\')
        || asset.contains('\0')
        || asset.contains(':')
    {
        return Err(AssetsError::InvalidName(asset.to_string()));
    }
    let mut comps = Path::new(asset).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(name)), None) if name == asset => {}
        _ => return Err(AssetsError::InvalidName(asset.to_string())),
    }
    Ok(dir.join(asset))
}

/// Stores an image payload into `dir` using `DEFAULT_MAX_IMAGE_BYTES`.
pub fn store_image(dir: &Path, orig_name: &str, data: &[u8]) -> Result<String, AssetsError> {
    store_image_with_max(dir, orig_name, data, DEFAULT_MAX_IMAGE_BYTES)
}

/// Stores an image payload into `dir` enforcing `max_bytes`.
pub fn store_image_with_max(
    dir: &Path,
    orig_name: &str,
    data: &[u8],
    max_bytes: usize,
) -> Result<String, AssetsError> {
    let ext = validate_image_ext(Path::new(orig_name))?;
    store_bytes(dir, ext, data, "image", max_bytes)
}

/// Reads an image file from `src` and stores it into `dir` using `DEFAULT_MAX_IMAGE_BYTES`.
pub fn store_file(dir: &Path, src: &Path) -> Result<String, AssetsError> {
    store_file_with_max(dir, src, DEFAULT_MAX_IMAGE_BYTES)
}

/// Reads an image file from `src` and stores it into `dir` enforcing `max_bytes`.
pub fn store_file_with_max(
    dir: &Path,
    src: &Path,
    max_bytes: usize,
) -> Result<String, AssetsError> {
    store_from_source_file(dir, src, "image", max_bytes, validate_image_ext)
}

/// Stores a document payload into `dir` using `DEFAULT_MAX_DOC_BYTES`.
pub fn store_doc(dir: &Path, orig_name: &str, data: &[u8]) -> Result<String, AssetsError> {
    store_doc_with_max(dir, orig_name, data, DEFAULT_MAX_DOC_BYTES)
}

/// Stores a document payload into `dir` enforcing `max_bytes`.
pub fn store_doc_with_max(
    dir: &Path,
    orig_name: &str,
    data: &[u8],
    max_bytes: usize,
) -> Result<String, AssetsError> {
    let ext = validate_doc_ext(Path::new(orig_name))?;
    store_bytes(dir, ext, data, "document", max_bytes)
}

/// Read a referenced image once, using the same MIME, file and length gates
/// whether the caller persists it or embeds its bytes for a single request.
pub fn read_image_source(path: &Path) -> Result<(&'static str, Vec<u8>), AssetsError> {
    let (_, mime) = image_ext_and_mime(path)
        .ok_or_else(|| AssetsError::UnsupportedImageExt(normalized_ext_for_error(path)))?;
    let file = open_explicit_source_regular_file(path)?;
    Ok((
        mime,
        read_bounded_asset(file, path, "image", DEFAULT_MAX_IMAGE_BYTES)?,
    ))
}

/// Reads an explicitly selected document using the regular-file and size gates of the asset store.
pub fn read_doc_source(path: &Path) -> Result<Vec<u8>, AssetsError> {
    validate_doc_ext(path)?;
    let file = open_explicit_source_regular_file(path)?;
    read_bounded_asset(file, path, "document", DEFAULT_MAX_DOC_BYTES)
}

/// Reads a document file from `src` and stores it into `dir` using `DEFAULT_MAX_DOC_BYTES`.
pub fn store_doc_file(dir: &Path, src: &Path) -> Result<String, AssetsError> {
    store_doc_file_with_max(dir, src, DEFAULT_MAX_DOC_BYTES)
}

/// Reads a document file from `src` and stores it into `dir` enforcing `max_bytes`.
pub fn store_doc_file_with_max(
    dir: &Path,
    src: &Path,
    max_bytes: usize,
) -> Result<String, AssetsError> {
    store_from_source_file(dir, src, "document", max_bytes, validate_doc_ext)
}

/// Loads an image asset as a base64 `data:` URL using `DEFAULT_MAX_IMAGE_BYTES`.
pub fn load_image_data_url(dir: &Path, asset: &str) -> Result<String, AssetsError> {
    load_image_data_url_with_max(dir, asset, DEFAULT_MAX_IMAGE_BYTES)
}

/// Loads an image asset as a base64 `data:` URL enforcing `max_bytes`.
pub fn load_image_data_url_with_max(
    dir: &Path,
    asset: &str,
    max_bytes: usize,
) -> Result<String, AssetsError> {
    let bytes = load_managed_asset(dir, asset, "image", max_bytes)?;
    let mime =
        image_ext_and_mime(Path::new(asset)).map_or("application/octet-stream", |(_, mime)| mime);
    Ok(format!("data:{mime};base64,{}", STANDARD.encode(&bytes)))
}

/// Loads raw document asset bytes using `DEFAULT_MAX_DOC_BYTES`.
pub fn load_doc_bytes(dir: &Path, asset: &str) -> Result<Vec<u8>, AssetsError> {
    load_doc_bytes_with_max(dir, asset, DEFAULT_MAX_DOC_BYTES)
}

/// Loads raw document asset bytes enforcing `max_bytes`.
pub fn load_doc_bytes_with_max(
    dir: &Path,
    asset: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, AssetsError> {
    load_managed_asset(dir, asset, "document", max_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io::Write;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

    type PathHook = RefCell<Option<Box<dyn FnMut(&Path)>>>;

    thread_local! {
        static BEFORE_MANAGED_OPEN_HOOK: PathHook = const { RefCell::new(None) };
        static BEFORE_ATOMIC_WRITE_HOOK: PathHook = const { RefCell::new(None) };
    }

    pub(super) fn run_before_managed_open_hook(path: &Path) {
        BEFORE_MANAGED_OPEN_HOOK.with(|slot| {
            if let Some(hook) = slot.borrow_mut().as_mut() {
                hook(path);
            }
        });
    }

    pub(super) fn run_before_atomic_write_hook(path: &Path) {
        BEFORE_ATOMIC_WRITE_HOOK.with(|slot| {
            if let Some(hook) = slot.borrow_mut().as_mut() {
                hook(path);
            }
        });
    }

    struct ManagedOpenHookGuard;

    impl ManagedOpenHookGuard {
        fn set<F>(hook: F) -> Self
        where
            F: FnMut(&Path) + 'static,
        {
            BEFORE_MANAGED_OPEN_HOOK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(hook));
            });
            Self
        }
    }

    impl Drop for ManagedOpenHookGuard {
        fn drop(&mut self) {
            BEFORE_MANAGED_OPEN_HOOK.with(|slot| {
                *slot.borrow_mut() = None;
            });
        }
    }

    struct AtomicWriteHookGuard;

    impl AtomicWriteHookGuard {
        fn set<F>(hook: F) -> Self
        where
            F: FnMut(&Path) + 'static,
        {
            BEFORE_ATOMIC_WRITE_HOOK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(hook));
            });
            Self
        }
    }

    impl Drop for AtomicWriteHookGuard {
        fn drop(&mut self) {
            BEFORE_ATOMIC_WRITE_HOOK.with(|slot| {
                *slot.borrow_mut() = None;
            });
        }
    }

    struct TestTempDir {
        path: PathBuf,
    }

    impl TestTempDir {
        fn new(label: &str) -> Self {
            let n = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "arbitrate-state-assets-unit-{label}-{}-{n}",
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

    struct CountingReader<R> {
        inner: R,
        bytes_read: usize,
    }

    impl<R: Read> CountingReader<R> {
        fn new(inner: R) -> Self {
            Self {
                inner,
                bytes_read: 0,
            }
        }
    }

    impl<R: Read> Read for CountingReader<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.bytes_read = self.bytes_read.saturating_add(n);
            Ok(n)
        }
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
    fn bounded_reader_enforces_small_and_default_caps() {
        let mut small = CountingReader::new(io::repeat(b'A'));
        let err = read_bounded_from_reader(&mut small, "image", 64).expect_err("64-byte cap");
        assert!(matches!(
            err,
            AssetsError::Oversize {
                kind: "image",
                size: 65,
                max: 64
            }
        ));
        assert_eq!(small.bytes_read, 65);

        let mut img_default = CountingReader::new(io::repeat(b'A'));
        let err = read_bounded_from_reader(&mut img_default, "image", DEFAULT_MAX_IMAGE_BYTES)
            .expect_err("default image cap");
        assert!(matches!(
            err,
            AssetsError::Oversize {
                kind: "image",
                size,
                max
            } if size == DEFAULT_MAX_IMAGE_BYTES + 1 && max == DEFAULT_MAX_IMAGE_BYTES
        ));
        assert_eq!(img_default.bytes_read, DEFAULT_MAX_IMAGE_BYTES + 1);

        let mut doc_default = CountingReader::new(io::repeat(b'A'));
        let err = read_bounded_from_reader(&mut doc_default, "document", DEFAULT_MAX_DOC_BYTES)
            .expect_err("default doc cap");
        assert!(matches!(
            err,
            AssetsError::Oversize {
                kind: "document",
                size,
                max
            } if size == DEFAULT_MAX_DOC_BYTES + 1 && max == DEFAULT_MAX_DOC_BYTES
        ));
        assert_eq!(doc_default.bytes_read, DEFAULT_MAX_DOC_BYTES + 1);
    }

    #[cfg(unix)]
    #[test]
    fn asset_open_uses_nonblocking_flag() {
        use std::os::unix::io::AsRawFd;

        let tmp = TestTempDir::new("nonblocking-open");
        let path = tmp.path().join("sample.png");
        std::fs::write(&path, b"png-bytes").expect("write regular file");

        let managed = open_managed_regular_file(&path, "sample.png").expect("open managed");
        // SAFETY: `managed` is an open file descriptor owned by this test.
        let managed_flags = unsafe { libc::fcntl(managed.as_raw_fd(), libc::F_GETFL) };
        assert!(managed_flags >= 0, "fcntl F_GETFL failed on managed fd");
        assert_ne!(
            managed_flags & libc::O_NONBLOCK,
            0,
            "managed open must set O_NONBLOCK"
        );

        let explicit = open_explicit_source_regular_file(&path).expect("open explicit");
        // SAFETY: `explicit` is an open file descriptor owned by this test.
        let explicit_flags = unsafe { libc::fcntl(explicit.as_raw_fd(), libc::F_GETFL) };
        assert!(explicit_flags >= 0, "fcntl F_GETFL failed on explicit fd");
        assert_ne!(
            explicit_flags & libc::O_NONBLOCK,
            0,
            "explicit source open must set O_NONBLOCK"
        );
    }

    #[test]
    fn managed_open_rejects_link_replaced_after_precheck() {
        let tmp = TestTempDir::new("link-race");
        let assets_dir = tmp.path().join("assets");
        let outside_img = tmp.path().join("outside.png");
        let outside_doc = tmp.path().join("outside.pdf");
        let img_payload = b"outside-image-payload";
        let doc_payload = b"outside-doc-payload";
        std::fs::write(&outside_img, img_payload).expect("write outside image");
        std::fs::write(&outside_doc, doc_payload).expect("write outside doc");

        let img_name = store_image(&assets_dir, "seed.png", img_payload).expect("seed image");
        let doc_name = store_doc(&assets_dir, "seed.pdf", doc_payload).expect("seed doc");
        let img_path = assets_dir.join(&img_name);
        let doc_path = assets_dir.join(&doc_name);

        let mut stderr = io::stderr();

        // Sub-case 1: load_image_data_url
        {
            let target = outside_img.clone();
            let hook_err: Rc<RefCell<Option<io::Error>>> = Rc::new(RefCell::new(None));
            let hook_err_clone = Rc::clone(&hook_err);
            let _guard = ManagedOpenHookGuard::set(move |p| {
                let _ = std::fs::remove_file(p);
                if let Err(e) = create_file_symlink(&target, p) {
                    *hook_err_clone.borrow_mut() = Some(e);
                }
            });
            let res = load_image_data_url(&assets_dir, &img_name);
            drop(_guard);
            if let Some(e) = hook_err.borrow_mut().take() {
                #[cfg(windows)]
                if e.raw_os_error() == Some(1314) {
                    let _ = writeln!(
                        stderr,
                        "managed_open_rejects_link_replaced_after_precheck: SKIPPED (windows privilege 1314: {e})"
                    );
                    return;
                }
                panic!("unexpected symlink creation error: {e}");
            }
            assert!(
                matches!(res, Err(AssetsError::NotRegularFile { .. })),
                "load_image_data_url must reject swapped symlink, got: {res:?}"
            );
            assert!(
                std::fs::symlink_metadata(&img_path)
                    .expect("link meta")
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(std::fs::read(&outside_img).expect("outside"), img_payload);
        }

        // Sub-case 2: store_image dedup
        std::fs::remove_file(&img_path).expect("remove symlink");
        assert_eq!(
            store_image(&assets_dir, "seed.png", img_payload).expect("re-seed image"),
            img_name
        );
        {
            let target = outside_img.clone();
            let _guard = ManagedOpenHookGuard::set(move |p| {
                std::fs::remove_file(p).expect("remove regular");
                create_file_symlink(&target, p).expect("swap symlink");
            });
            let res = store_image(&assets_dir, "dup.png", img_payload);
            assert!(
                matches!(res, Err(AssetsError::NotRegularFile { .. })),
                "store_image dedup must reject swapped symlink, got: {res:?}"
            );
            assert!(
                std::fs::symlink_metadata(&img_path)
                    .expect("link meta")
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(std::fs::read(&outside_img).expect("outside"), img_payload);
        }

        // Sub-case 3: load_doc_bytes
        {
            let target = outside_doc.clone();
            let _guard = ManagedOpenHookGuard::set(move |p| {
                std::fs::remove_file(p).expect("remove regular");
                create_file_symlink(&target, p).expect("swap symlink");
            });
            let res = load_doc_bytes(&assets_dir, &doc_name);
            assert!(
                matches!(res, Err(AssetsError::NotRegularFile { .. })),
                "load_doc_bytes must reject swapped symlink, got: {res:?}"
            );
            assert!(
                std::fs::symlink_metadata(&doc_path)
                    .expect("link meta")
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(std::fs::read(&outside_doc).expect("outside"), doc_payload);
        }

        // Sub-case 4: store_doc dedup
        std::fs::remove_file(&doc_path).expect("remove symlink");
        assert_eq!(
            store_doc(&assets_dir, "seed.pdf", doc_payload).expect("re-seed doc"),
            doc_name
        );
        {
            let target = outside_doc.clone();
            let _guard = ManagedOpenHookGuard::set(move |p| {
                std::fs::remove_file(p).expect("remove regular");
                create_file_symlink(&target, p).expect("swap symlink");
            });
            let res = store_doc(&assets_dir, "dup.pdf", doc_payload);
            assert!(
                matches!(res, Err(AssetsError::NotRegularFile { .. })),
                "store_doc dedup must reject swapped symlink, got: {res:?}"
            );
            assert!(
                std::fs::symlink_metadata(&doc_path)
                    .expect("link meta")
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(std::fs::read(&outside_doc).expect("outside"), doc_payload);
        }

        let _ = writeln!(
            stderr,
            "managed_open_rejects_link_replaced_after_precheck: PASSED (rejected swapped symlinks across load and dedup)"
        );
    }

    #[test]
    fn atomic_write_failure_preserves_dir_and_cleans_tmp() {
        let tmp = TestTempDir::new("atomic-write-fail");
        let assets_dir = tmp.path().join("assets");
        let existing_payload = b"existing-asset-bytes";
        let existing_name =
            store_image(&assets_dir, "existing.png", existing_payload).expect("seed existing");

        let new_payload = b"new-asset-bytes";
        let blocker_sentinel = b"keep-blocker-dir-entry";

        let _guard = AtomicWriteHookGuard::set(move |dst| {
            std::fs::create_dir_all(dst).expect("inject non-empty directory");
            std::fs::write(dst.join("blocker.txt"), blocker_sentinel).expect("write blocker");
        });

        let err = store_image(&assets_dir, "new.png", new_payload)
            .expect_err("rename over non-empty dir");
        assert!(
            matches!(err, AssetsError::Io { .. }),
            "expected AssetsError::Io, got: {err:?}"
        );

        assert_eq!(
            std::fs::read(assets_dir.join(&existing_name)).expect("existing preserved"),
            existing_payload
        );
        let failed_target = resolve_path(&assets_dir, &content_addressed_name(new_payload, ".png"))
            .expect("resolve new target");
        assert!(failed_target.is_dir());
        assert_eq!(
            std::fs::read(failed_target.join("blocker.txt")).expect("blocker preserved"),
            blocker_sentinel
        );
        assert!(
            list_tmp_files(&assets_dir).is_empty(),
            "no .tmp files may remain after atomic write failure"
        );
    }

    #[test]
    fn managed_windows_open_uses_reparse_point_flag_and_rejects_reparse_metadata() {
        assert_eq!(managed_windows_custom_flags(), FILE_FLAG_OPEN_REPARSE_POINT);
        assert_eq!(FILE_FLAG_OPEN_REPARSE_POINT, 0x0020_0000);
        assert_eq!(FILE_ATTRIBUTE_REPARSE_POINT, 0x0000_0400);

        assert!(windows_metadata_is_non_reparse_regular_file(true, 0));
        assert!(windows_metadata_is_non_reparse_regular_file(
            true,
            0x0000_0080
        ));
        assert!(!windows_metadata_is_non_reparse_regular_file(
            true,
            FILE_ATTRIBUTE_REPARSE_POINT
        ));
        assert!(!windows_metadata_is_non_reparse_regular_file(
            true,
            FILE_ATTRIBUTE_REPARSE_POINT | 0x0000_0020
        ));
        assert!(!windows_metadata_is_non_reparse_regular_file(false, 0));

        #[cfg(windows)]
        {
            use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

            let tmp = TestTempDir::new("win-reparse-check");
            let file_path = tmp.path().join("regular.png");
            std::fs::write(&file_path, b"win-bytes").expect("write regular file");

            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(managed_windows_custom_flags())
                .open(&file_path)
                .expect("open with FILE_FLAG_OPEN_REPARSE_POINT");
            let meta = file.metadata().expect("metadata");
            assert!(windows_metadata_is_non_reparse_regular_file(
                meta.is_file(),
                meta.file_attributes()
            ));
            assert!(!windows_metadata_is_non_reparse_regular_file(
                meta.is_file(),
                meta.file_attributes() | FILE_ATTRIBUTE_REPARSE_POINT
            ));
        }
    }
}
