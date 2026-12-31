use arbitrate_core::{imgrefs, types::ImagePart};
use arbitrate_state::assets::{self, AssetsError};
use arbitrate_tools::cancel::CancelSignal;
use arbitrate_tui::ports::{Prepared, Submission};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{fmt::Write, path::Path};

pub fn route(
    cwd: &Path,
    assets_dir: Option<&Path>,
    model: &str,
    text: &str,
) -> (String, Vec<ImagePart>) {
    let mut routed = text.to_owned();
    let mut parts = Vec::new();
    for (index, literal) in imgrefs::detect_with(text, |name| cwd.join(name).is_file())
        .into_iter()
        .enumerate()
    {
        let source = cwd.join(literal);
        let name = source
            .file_name()
            .expect("regular image file")
            .to_string_lossy();
        let note = match attach(&source, &name, assets_dir, model) {
            Ok((note, part)) => {
                parts.push(part);
                note
            }
            Err(note) => note,
        };
        if index == 0 {
            routed.push('\n');
        }
        let _ = write!(routed, "\n[image: {name} — {note}]");
    }
    (routed, parts)
}

fn supported_image_mime(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("png") {
        Some("image/png")
    } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
        Some("image/jpeg")
    } else if ext.eq_ignore_ascii_case("webp") {
        Some("image/webp")
    } else if ext.eq_ignore_ascii_case("gif") {
        Some("image/gif")
    } else {
        None
    }
}

/// Routes in-memory image bytes (ACP `ContentBlock` paste path) using the same
/// vision-model capability check, 5-extension whitelist, size cap, and marker
/// format as file-path routing. Never fails with an error.
pub(super) fn route_bytes(
    assets_dir: Option<&Path>,
    model: &str,
    display: &str,
    data: &[u8],
    ext: &str,
) -> (String, Option<ImagePart>) {
    if !arbitrate_deepseek::is_vision_model(model) {
        return (
            format!("[image: {display} — 当前模型不支持图片输入，/model deepseek-flash 切换]"),
            None,
        );
    }
    if data.len() > assets::DEFAULT_MAX_IMAGE_BYTES {
        return (
            format!(
                "[image: {display} — 超过单图 {} MiB 上限]",
                assets::DEFAULT_MAX_IMAGE_BYTES >> 20
            ),
            None,
        );
    }
    let store_name = if Path::new(display).extension().is_none() && !ext.is_empty() {
        format!("{display}{ext}")
    } else {
        display.to_owned()
    };
    let Some(mime) = supported_image_mime(Path::new(&store_name)) else {
        let bad_ext = Path::new(&store_name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()))
            .unwrap_or_default();
        return (
            format!("[image: {display} — 入库失败: unsupported image extension: {bad_ext:?}]"),
            None,
        );
    };
    let part = if let Some(dir) = assets_dir {
        match assets::store_image(dir, &store_name, data) {
            Ok(asset) => ImagePart {
                asset,
                url: String::new(),
            },
            Err(err) => {
                return (format!("[image: {display} — 入库失败: {err}]"), None);
            }
        }
    } else {
        ImagePart {
            asset: String::new(),
            url: format!("data:{mime};base64,{}", STANDARD.encode(data)),
        }
    };
    let dims = dimensions(data)
        .filter(|(w, h)| *w > 0 && *h > 0)
        .map(|(w, h)| format!(" · {w}x{h}"))
        .unwrap_or_default();
    let size = human_bytes(data.len());
    (
        format!("[image: {display} — attached natively{dims} · {size}]"),
        Some(part),
    )
}

fn attach(
    source: &Path,
    name: &str,
    dir: Option<&Path>,
    model: &str,
) -> Result<(String, ImagePart), String> {
    if !arbitrate_deepseek::is_vision_model(model) {
        return Err("当前模型不支持图片输入，/model deepseek-flash 切换".into());
    }
    let (mime, data) = assets::read_image_source(source).map_err(|e| match e {
        AssetsError::Oversize { max, .. } => format!("超过单图 {} MiB 上限", max >> 20),
        AssetsError::UnsupportedImageExt(_) => format!("入库失败: {e}"),
        _ => format!("读取失败: {e}"),
    })?;
    let part = if let Some(dir) = dir {
        ImagePart {
            asset: assets::store_image(dir, name, &data).map_err(|e| format!("入库失败: {e}"))?,
            url: String::new(),
        }
    } else {
        ImagePart {
            asset: String::new(),
            url: format!("data:{mime};base64,{}", STANDARD.encode(&data)),
        }
    };
    let dims = dimensions(&data)
        .filter(|(w, h)| *w > 0 && *h > 0)
        .map(|(w, h)| format!(" · {w}x{h}"))
        .unwrap_or_default();
    let size = human_bytes(data.len());
    Ok((format!("attached natively{dims} · {size}"), part))
}

fn human_bytes(n: usize) -> String {
    match n {
        n if n >= 1 << 20 => format!("{:.1} MiB", n as f64 / (1 << 20) as f64),
        n if n >= 1024 => format!("{} KiB", n >> 10),
        n => format!("{n} B"),
    }
}

fn dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR") {
        return Some((
            u32::from_be_bytes(data.get(16..20)?.try_into().ok()?),
            u32::from_be_bytes(data.get(20..24)?.try_into().ok()?),
        ));
    }
    if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        let size = data.get(6..10)?;
        return Some((
            u16::from_le_bytes([size[0], size[1]]).into(),
            u16::from_le_bytes([size[2], size[3]]).into(),
        ));
    }
    // Only inspect JPEG marker segments before the compressed scan.
    let mut rest = data.strip_prefix(&[0xff, 0xd8])?;
    loop {
        rest = rest.strip_prefix(&[0xff])?;
        while rest.first() == Some(&0xff) {
            rest = &rest[1..];
        }
        let (&marker, segment) = rest.split_first()?;
        match marker {
            0xd9 | 0xda | 0 => return None,
            0x01 | 0xd0..=0xd8 => {
                rest = segment;
                continue;
            }
            _ => {}
        }
        let n = u16::from_be_bytes([*segment.first()?, *segment.get(1)?]) as usize;
        let payload = segment.get(2..n)?;
        if matches!(marker,0xc0..=0xc3|0xc5..=0xc7|0xc9..=0xcb|0xcd..=0xcf) {
            let frame = payload.get(1..5)?;
            return Some((
                u16::from_be_bytes([frame[2], frame[3]]).into(),
                u16::from_be_bytes([frame[0], frame[1]]).into(),
            ));
        }
        rest = &segment[n..];
    }
}
#[test]
fn dimensions_skip_metadata_and_tolerate_truncation() {
    for bytes in [
        &b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x21\0\0\0\x16"[..],
        b"GIF89a\x21\0\x16\0",
        b"\xff\xd8\xff\xe1\0\x04ab\xff\xc2\0\x07\x08\0\x16\0\x21",
    ] {
        assert_eq!(dimensions(bytes), Some((33, 22)));
        for n in 0..bytes.len() {
            assert_eq!(dimensions(&bytes[..n]), None);
        }
    }
    assert_eq!(dimensions(b"\xff\xd8\xff\xe0\0\0"), None);
    assert_eq!(dimensions(b"RIFF....WEBP"), None);
}

#[test]
fn route_markers_degradations_and_no_save_inline() {
    let dir = std::env::temp_dir().join(format!("arbitrate-vision-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let png = dir.join("shot.png");
    std::fs::write(&png, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x03\0\0\0\x02").unwrap();
    let bmp = dir.join("raw.bmp");
    std::fs::write(&bmp, b"BM1234").unwrap();

    // Non-vision model degrades with switch note and zero parts.
    let (text, parts) = route(&dir, None, "deepseek-v4-pro", "look shot.png");
    assert!(parts.is_empty());
    assert!(text.contains("[image: shot.png — 当前模型不支持图片输入"));

    // Vision model in no-save mode attaches inline data URL and degrades unsupported ext in-band.
    let (text, parts) = route(&dir, None, "deepseek-flash", "look shot.png and raw.bmp");
    assert_eq!(parts.len(), 1);
    assert!(parts[0].asset.is_empty());
    assert!(parts[0].url.starts_with("data:image/png;base64,"));
    assert!(text.contains("\n\n[image: shot.png — attached natively · 3x2 · "));
    assert!(text.contains("\n[image: raw.bmp — "));

    // Human-byte formatting across B / KiB / MiB.
    assert_eq!(human_bytes(512), "512 B");
    assert_eq!(human_bytes(2048), "2 KiB");
    assert_eq!(human_bytes(3 << 20), "3.0 MiB");
    std::fs::remove_dir_all(dir).unwrap();
}

pub(super) fn expand(
    cwd: &Path,
    assets: Option<&Path>,
    model: &str,
    input: Submission,
    cancel: &CancelSignal,
) -> Result<Prepared, String> {
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    let mut typed = input.text.clone();
    let mut end = typed.len();
    for (range, _) in input.images.iter().rev() {
        if range.is_empty() || range.end > end || typed.get(range.clone()).is_none() {
            return Err("invalid image range".into());
        }
        end = range.start;
        typed.replace_range(range.clone(), " ");
    }
    let (routed, mut images) = route(cwd, assets, model, &typed);
    let mut text = input.text;
    text.push_str(&routed[typed.len()..]);
    for (_, path) in input.images {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let note = match attach(&path, &name, assets, model) {
            Ok((note, part)) => {
                images.push(part);
                note
            }
            Err(e) => e,
        };
        text.push_str(&format!("\n[image: {name} — {note}]"));
    }
    Ok(Prepared {
        document_source: (typed != text).then_some(typed),
        text,
        images,
        files: vec![],
    })
}

#[test]
fn pasted_image_ranges_preserve_multibyte_text_and_do_not_duplicate_typed_paths() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("粘贴 1.png");
    std::fs::write(&path, b"pasted").unwrap();
    std::fs::write(dir.path().join("typed.png"), b"typed").unwrap();
    let text = "请看 @typed.png 和 @typed.png 结束";
    let at = text.rfind("@typed.png").unwrap();
    let range = at..at + "@typed.png".len();
    let mut input = Submission {
        text: text.into(),
        images: vec![(range.clone(), path.clone())],
    };
    let (stop, signal) = arbitrate_tools::cancel::CancelSource::new();
    let route = |s| expand(dir.path(), None, "deepseek-flash", s, &signal);
    let out = route(input.clone()).unwrap();
    assert!(out.text.starts_with(text));
    assert_eq!(out.images.len(), 2, "{}", out.text);
    assert!(
        out.images
            .iter()
            .all(|image| image.asset.is_empty() && image.url.starts_with("data:image/png;base64,"))
    );
    assert!(out.text.contains("粘贴 1.png"));
    input.images.push((range, path));
    assert!(route(input).is_err());
    stop.cancel();
    assert!(route(Default::default()).is_err());
}

#[test]
fn route_bytes_covers_store_inline_non_vision_unsupported_ext_and_oversize() {
    let dir = tempfile::tempdir().unwrap();
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x04\0\0\0\x03";

    // Vision model + assets_dir stores to disk.
    let (marker, part) = route_bytes(
        Some(dir.path()),
        "deepseek-flash",
        "pasted-image.png",
        png,
        ".png",
    );
    let part = part.expect("stored part");
    assert!(part.asset.ends_with(".png"));
    assert!(part.url.is_empty());
    assert!(dir.path().join(&part.asset).is_file());
    assert!(marker.contains("[image: pasted-image.png — attached natively · 4x3 · "));

    // Extensionless display appends ext.
    let (marker, part) = route_bytes(Some(dir.path()), "deepseek-flash", "clip", png, ".png");
    assert!(part.expect("ext appended").asset.ends_with(".png"));
    assert!(marker.contains("[image: clip — attached natively"));

    // No-save (assets_dir = None) inlines supported image as data URL without touching disk.
    let (marker, part) = route_bytes(None, "deepseek-flash", "pasted-image.png", png, ".png");
    let part = part.expect("inline part");
    assert!(part.asset.is_empty());
    assert!(part.url.starts_with("data:image/png;base64,"));
    assert!(marker.contains("attached natively"));

    // Non-vision model degrades to switch note without storing.
    let (marker, part) = route_bytes(
        Some(dir.path()),
        "deepseek-v4-pro",
        "pasted-image.png",
        png,
        ".png",
    );
    assert!(part.is_none());
    assert!(marker.contains("当前模型不支持图片输入"));

    // Unsupported extension (.bmp) degrades to in-band note in both save and no-save modes.
    for assets_dir in [Some(dir.path()), None] {
        let (marker, part) = route_bytes(
            assets_dir,
            "deepseek-flash",
            "pasted-image.bmp",
            b"BM12",
            ".bmp",
        );
        assert!(part.is_none());
        assert!(marker.contains("入库失败"));
    }

    // Oversize image degrades to in-band note without storing.
    let huge = vec![0u8; assets::DEFAULT_MAX_IMAGE_BYTES + 1];
    let (marker, part) = route_bytes(
        Some(dir.path()),
        "deepseek-flash",
        "pasted-image.png",
        &huge,
        ".png",
    );
    assert!(part.is_none());
    assert!(marker.contains("超过单图 32 MiB 上限"));
}
