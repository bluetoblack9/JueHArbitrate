use arbitrate_core::{imgrefs, types::ImagePart};
use arbitrate_state::assets::{self, AssetsError};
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
    let size = match data.len() {
        n if n >= 1 << 20 => format!("{:.1} MiB", n as f64 / (1 << 20) as f64),
        n if n >= 1024 => format!("{} KiB", n >> 10),
        n => format!("{n} B"),
    };
    Ok((format!("attached natively{dims} · {size}"), part))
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
