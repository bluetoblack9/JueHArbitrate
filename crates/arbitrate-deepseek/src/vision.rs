//! Send-time image preparation using a caller-provided asset loader.

use std::fmt::Write as _;

use arbitrate_core::types::Message;

use crate::wire::MODEL_V41_FLASH;

/// A caller-provided loader that maps a local asset name to a sendable URL.
pub type ImageLoader<'a> = dyn Fn(&str) -> Result<String, String> + 'a;

/// Reports whether this exact model ID accepts native image parts.
pub fn is_vision_model(model: &str) -> bool {
    model == MODEL_V41_FLASH
}

/// Copies messages and resolves their image assets, appending a note for each failure.
pub fn resolve_images(messages: &[Message], load: Option<&ImageLoader<'_>>) -> Vec<Message> {
    let mut prepared = messages.to_vec();
    for message in &mut prepared {
        message.images.retain_mut(|image| {
            if !image.url.is_empty() || image.asset.is_empty() {
                return true;
            }
            let result = match load {
                Some(load) => load(&image.asset),
                None => Err("no image loader wired".into()),
            };
            let result = result.and_then(|url| {
                if url.is_empty() {
                    Err("image loader returned an empty URL".into())
                } else {
                    Ok(url)
                }
            });
            match result {
                Ok(url) => {
                    image.url = url;
                    true
                }
                Err(reason) => {
                    let _ = write!(
                        message.content,
                        "\n\n[image: {} — 本地资产缺失: {reason}]",
                        image.asset
                    );
                    false
                }
            }
        });
    }
    prepared
}

/// Copies messages with their image parts removed and their text preserved.
pub fn without_images(messages: &[Message]) -> Vec<Message> {
    let mut prepared = messages.to_vec();
    for message in &mut prepared {
        message.images.clear();
    }
    prepared
}
