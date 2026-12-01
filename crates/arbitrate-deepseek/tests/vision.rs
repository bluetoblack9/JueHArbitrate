use arbitrate_core::types::{ImagePart, Message};
use arbitrate_deepseek::{is_vision_model, resolve_images, without_images};

#[test]
fn native_vision_is_an_exact_model_allow_list() {
    assert!(is_vision_model("deepseek-flash"));
    for model in [
        "",
        "deepseek-v4-pro",
        "deepseek-v4.1-flash",
        "DEEPSEEK-FLASH",
        "deepseek-vision-Exp",
    ] {
        assert!(!is_vision_model(model), "{model}");
    }
}

fn asset(name: &str) -> ImagePart {
    ImagePart {
        asset: name.into(),
        ..Default::default()
    }
}

#[test]
fn resolution_passes_urls_through_and_degrades_missing_assets_without_mutation() {
    let remote = ImagePart {
        url: "https://example.invalid/image".into(),
        ..Default::default()
    };
    let messages = [
        Message::default(),
        Message {
            content: "context".into(),
            images: vec![
                remote.clone(),
                asset("valid.png"),
                ImagePart::default(),
                asset("missing.png"),
                asset("empty.png"),
            ],
            ..Default::default()
        },
    ];
    let original = messages.clone();
    let seen = std::cell::RefCell::new(Vec::new());
    let load = |name: &str| {
        seen.borrow_mut().push(name.to_owned());
        match name {
            "valid.png" => Ok("data:image/png;base64,AA==".into()),
            "empty.png" => Ok(String::new()),
            _ => Err("fixture missing".into()),
        }
    };
    let resolved = resolve_images(&messages, Some(&load));
    assert_eq!(seen.into_inner(), ["valid.png", "missing.png", "empty.png"]);
    assert_eq!(resolved[0], messages[0]);
    assert_eq!(
        resolved[1].content,
        "context\n\n[image: missing.png — 本地资产缺失: fixture missing]\n\n[image: empty.png — 本地资产缺失: image loader returned an empty URL]"
    );
    assert_eq!(
        resolved[1].images,
        [
            remote,
            ImagePart {
                asset: "valid.png".into(),
                url: "data:image/png;base64,AA==".into(),
            },
            ImagePart::default()
        ]
    );
    assert_eq!(messages, original);

    let no_loader = resolve_images(
        &[Message {
            images: vec![asset("only.png")],
            ..Default::default()
        }],
        None,
    );
    assert!(no_loader[0].images.is_empty());
    assert_eq!(
        no_loader[0].content,
        "\n\n[image: only.png — 本地资产缺失: no image loader wired]"
    );

    let stripped = without_images(&resolved);
    assert!(stripped.iter().all(|message| message.images.is_empty()));
    assert_eq!(stripped[1].content, resolved[1].content);
    assert_eq!(resolved[1].images.len(), 3);
}

#[test]
fn an_empty_loaded_url_degrades_to_a_note() {
    let input = [Message {
        images: vec![asset("empty.png")],
        ..Message::default()
    }];
    let output = resolve_images(&input, Some(&|_| Ok(String::new())));
    assert!(output[0].images.is_empty());
    assert_eq!(
        output[0].content,
        "\n\n[image: empty.png — 本地资产缺失: image loader returned an empty URL]"
    );
    assert_eq!(input[0].images, vec![asset("empty.png")]);
}
