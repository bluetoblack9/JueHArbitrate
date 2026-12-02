use arbitrate_llm::opencatalog::{CatalogError, Snapshot, parse};
use serde_json::{Value, json};

fn model(id: &str, name: &str) -> Value {
    json!({"id": id, "name": name, "type": "chat", "api": {"chat-completions": null}})
}

fn parse_models(rows: &[Value]) -> Result<Snapshot, CatalogError> {
    parse(&serde_json::to_vec(&json!({ "data": rows })).unwrap(), 42)
}

#[test]
fn filters_scales_prices_and_merges_in_stable_order() {
    let mut paid = model("deepseek-v4.1-flash", "Paid");
    paid["cost"] = json!({
        "text": {"input": {"price": 2, "cache": {"read": 0.25}}, "output": {"price": 8}},
        "multipliers": [null, {"factor": 0.5}, {"factor": 3}, {"factor": 2}]
    });
    paid["limit"] = json!({"context": 256999});
    paid["modalities"] = json!({"input": ["text/plain", null, "video/mp4", "image/png"]});
    let mut free = model("new-first", "New");
    free["cost"] = json!({
        "text": {"input": {"cache": {"read": 0.25}}, "output": null},
        "multipliers": [{"factor": 0.5}, {"factor": -4}]
    });
    free["limit"] = json!({"context": 2000000});
    free["modalities"] = json!({"input": ["image/png"]});
    let snapshot = parse_models(&[
        free,
        model("glm-5.3", "Embedded later"),
        model("deepseek-v4.1-flash", "Old duplicate"),
        Value::Null,
        model("", "Missing id"),
        json!({"id": "image", "type": "image", "api": {"chat-completions": {}}}),
        json!({"id": "wrong-api", "type": "chat", "api": {"responses": {}}}),
        json!({"id": "missing-api", "type": "chat"}),
        model("new-second", "Next"),
        model("new-first", "Ignored duplicate"),
        paid,
    ])
    .unwrap();

    assert_eq!(snapshot.fetched_at, Some(42));
    let ids: Vec<_> = snapshot.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        ["deepseek-v4.1-flash", "glm-5.3", "new-first", "new-second"]
    );
    let paid = &snapshot.models[0];
    assert_eq!(paid.label, "256K ctx · vision · Paid");
    assert_eq!(paid.context, 256999);
    assert_eq!(
        (paid.input_per_mtok, paid.hit_per_mtok, paid.output_per_mtok),
        (6.0, 0.75, 24.0)
    );
    assert!(!paid.free);
    let free = &snapshot.models[2];
    assert_eq!(free.label, "free · 1M ctx · vision · New");
    assert_eq!(
        (free.input_per_mtok, free.hit_per_mtok, free.output_per_mtok),
        (0.0, 0.25, 0.0)
    );
    assert!(free.free);
}

#[test]
fn labels_handle_context_and_unicode_scalar_boundaries() {
    for (context, prefix) in [
        (-1, "free · "),
        (999, "free · "),
        (1000, "free · 1K ctx · "),
        (999999, "free · 999K ctx · "),
        (1000000, "free · 1M ctx · "),
    ] {
        for length in [54, 55, 56] {
            let name = "界".repeat(length - prefix.chars().count());
            let mut row = model("label", &name);
            row["limit"] = json!({"context": context});
            row["modalities"] = json!({"input": ["image", "video", "application/image/png"]});
            let snapshot = parse_models(&[row]).unwrap();
            let full = format!("{prefix}{name}");
            let expected = if length > 55 {
                format!("{}…", full.chars().take(54).collect::<String>())
            } else {
                full
            };
            assert_eq!(snapshot.models[0].label, expected);
        }
    }
}

#[test]
fn decode_and_no_usable_models_are_distinct() {
    for bad in [
        &b"not-json"[..],
        &b"[]"[..],
        &b"[null]"[..],
        &br#"{"data":[["id","name","chat",{"chat-completions":{}},null,null,null]]}"#[..],
        &br#"{"data":[{"cost":[null,null]}]}"#[..],
        &b"{\"data\":{}}"[..],
        &b"{\"data\":[{\"id\":42}]}"[..],
        &b"{\"data\":[{\"cost\":{\"multipliers\":[{\"factor\":1e999}]}}]}"[..],
        &b"{\"data\":[{\"id\":\"ok\",\"type\":\"chat\",\"api\":{\"chat-completions\":\"\xff\"}}]}"[..],
        &b"{\"unknown\":\"\xff\",\"data\":[{\"id\":\"ok\",\"type\":\"chat\",\"api\":{\"chat-completions\":{}}}]}"[..],
    ] {
        assert!(matches!(parse(bad, 42), Err(CatalogError::Decode { .. })));
    }
    for empty in [
        b"{}".as_slice(),
        b"null",
        b"{\"data\":null}",
        b"{\"data\":[]}",
    ] {
        assert!(matches!(
            parse(empty, 42),
            Err(CatalogError::NoUsableModels)
        ));
    }
}

#[test]
fn overflowing_rates_cannot_enter_a_snapshot() {
    for cost in [
        json!({"text": {"input": {"price": 1e308}}, "multipliers": [{"factor": 2}]}),
        json!({"text": {"input": {"cache": {"read": 1e308}}}, "multipliers": [{"factor": 2}]}),
        json!({"text": {"output": {"price": 1e308}}, "multipliers": [{"factor": 2}]}),
    ] {
        let mut invalid = model("invalid-price", "");
        invalid["cost"] = cost;
        assert!(matches!(
            parse_models(&[invalid.clone()]),
            Err(CatalogError::NoUsableModels)
        ));
        let mixed = parse_models(&[invalid, model("usable", "")]).unwrap();
        assert_eq!(mixed.models.len(), 1);
        assert_eq!(mixed.models[0].id, "usable");
    }
}
