use arbitrate_core::{
    config::{self, Config, EnvLookup},
    types::Message,
};
use arbitrate_deepseek::{
    Client,
    wire::{ChatRequest, MODEL_V41_FLASH},
};
use arbitrate_tools::cancel::CancelSignal;
use std::{io::Write, path::Path, time::Duration};

const MENU: [(&str, &str, &str); 6] = [
    ("deepseek", "DeepSeek", "sk-"),
    ("anthropic", "Anthropic Claude", "sk-ant-"),
    ("openai", "OpenAI GPT", "sk-"),
    ("gemini", "Google Gemini", "AIza"),
    (
        "opencode",
        "OpenCode Go (subscription — open-weight models)",
        "",
    ),
    ("glm", "Zhipu GLM", "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx."),
];

pub fn needed(cfg: &Config, env: EnvLookup<'_>) -> bool {
    MENU.iter()
        .all(|(id, _, _)| config::key_for_with(cfg, id, env).is_empty())
}

pub async fn ping(
    key: String,
    cancel: CancelSignal,
    endpoint: Option<reqwest::Url>,
) -> Result<(), String> {
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    let client = match endpoint {
        Some(url) => Client::with_options(
            key,
            url,
            Duration::from_secs(10),
            reqwest::Client::builder().no_proxy(),
        ),
        None => Client::new(key),
    }
    .map_err(|e| e.to_string())?;
    let request = ChatRequest {
        model: MODEL_V41_FLASH.into(),
        messages: vec![Message {
            role: "user".into(),
            content: "ping".into(),
            ..Default::default()
        }],
        max_tokens: 1,
        ..Default::default()
    };
    let (tx, mut rx) = tokio::sync::watch::channel(false);
    let forward = tokio::spawn(async move {
        cancel.cancelled().await;
        tx.send_replace(true);
    });
    let result =
        tokio::time::timeout(Duration::from_secs(10), client.chat(&request, &mut rx)).await;
    forward.abort();
    result
        .map_err(|_| "verification timed out")?
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub async fn wizard<F: Future<Output = Result<(), String>>>(
    path: &Path,
    mut read: impl FnMut() -> Option<String>,
    out: &mut impl Write,
    ping: impl FnOnce(String) -> F,
) -> Result<(), String> {
    writeln!(out, "arbitrate setup\n  Step 1/2 — choose a provider:").map_err(io_error)?;
    for (i, (_, label, _)) in MENU.iter().enumerate() {
        writeln!(out, "    {}) {label}", i + 1).map_err(io_error)?;
    }
    let &(id, label, hint) = loop {
        write!(out, "  > ")
            .and_then(|_| out.flush())
            .map_err(io_error)?;
        let line = read().ok_or("setup: aborted at provider selection")?;
        let choice = line.trim();
        if let Some((_, provider)) = MENU.iter().enumerate().find(|(i, (id, _, _))| {
            choice.eq_ignore_ascii_case(id) || choice.parse::<usize>() == Ok(i + 1)
        }) {
            break provider;
        }
        writeln!(out, "  Enter a number 1–{} or a provider name.", MENU.len()).map_err(io_error)?;
    };
    writeln!(out, "  Step 2/2 — {label} API key").map_err(io_error)?;
    if !hint.is_empty() {
        writeln!(out, "  Key format: {hint}…").map_err(io_error)?;
    }
    let key = loop {
        write!(out, "  > ")
            .and_then(|_| out.flush())
            .map_err(io_error)?;
        let value = read().ok_or("setup: aborted at API key")?;
        if !value.trim().is_empty() {
            break value.trim().to_owned();
        }
        writeln!(out, "  API key cannot be empty.").map_err(io_error)?;
    };
    if id == "deepseek" {
        writeln!(out, "  Verifying with a 1-token ping...").map_err(io_error)?;
        match ping(key.clone()).await {
            Ok(()) => writeln!(out, "  ok.").map_err(io_error)?,
            Err(e) => {
                writeln!(
                    out,
                    "  Verification failed: {e}\n  Press Enter to save anyway, Ctrl+C to abort."
                )
                .map_err(io_error)?;
                read().ok_or("setup: aborted at verification")?;
            }
        }
    }
    let mut cfg =
        config::load_from(path).map_err(|e| format!("setup: load existing config: {e}"))?;
    config::set_key(&mut cfg, id, &key);
    if cfg.default_provider.is_empty() {
        cfg.default_provider = id.into();
    }
    config::save_to(path, &cfg).map_err(|e| format!("setup: save config: {e}"))?;
    writeln!(
        out,
        "  Saved to {}.\n  Tip: {}=... arbitrate",
        path.display(),
        config::env_var_for(id).unwrap()
    )
    .map_err(io_error)?;
    if id == "glm" {
        writeln!(out,"  For a Coding Plan set GLM_BASE_URL or providers.glm.base_url to the Coding Plan chat completions endpoint.").map_err(io_error)?
    }
    Ok(())
}
fn io_error(e: std::io::Error) -> String {
    e.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn wizard_retries_input_and_preserves_default() {
        let root = std::env::temp_dir().join(format!("arbitrate-wizard-{}", std::process::id()));
        let path = root.join("config.json");
        let cfg = Config {
            default_provider: "glm".into(),
            ..Default::default()
        };
        config::save_to(&path, &cfg).unwrap();
        let mut data = "bad\n1\n\n key \n".lines();
        let result = wizard(
            &path,
            || data.next().map(str::to_owned),
            &mut Vec::new(),
            |_| async { Err("invalid".into()) },
        )
        .await;
        assert!(result.is_err());
        assert_eq!(config::load_from(&path).unwrap(), cfg);
        let mut data = "bad\n1\n\n key \n\n".lines();
        wizard(
            &path,
            || data.next().map(str::to_owned),
            &mut Vec::new(),
            |_| async { Err("invalid".into()) },
        )
        .await
        .unwrap();
        let saved = config::load_from(&path).unwrap();
        assert_eq!(saved.default_provider, "glm");
        assert_eq!(saved.providers["deepseek"].api_key, "key");
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[tokio::test]
async fn successful_probe_saves_configuration_and_invalid_files_are_never_overwritten() {
    let root = std::env::temp_dir().join(format!("arbitrate-setup-success-{}", std::process::id()));
    let path = root.join(config::FILENAME);
    let mut input = ["dEePsEeK", "token"].into_iter();
    wizard(
        &path,
        || input.next().map(str::to_owned),
        &mut Vec::new(),
        |key| async move {
            assert_eq!(key, "token");
            Ok(())
        },
    )
    .await
    .unwrap();
    let cfg = config::load_from(&path).unwrap();
    assert_eq!(cfg.default_provider, "deepseek");
    assert!(!needed(&cfg, &|_| None));
    std::fs::write(&path, b"{").unwrap();
    let mut input = ["6", "another"].into_iter();
    let err = wizard(
        &path,
        || input.next().map(str::to_owned),
        &mut Vec::new(),
        |_| async { panic!("GLM must not probe") },
    )
    .await
    .unwrap_err();
    assert!(err.contains("load existing config"));
    assert_eq!(std::fs::read(&path).unwrap(), b"{");
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn wizard_propagates_save_error_and_ping_respects_cancel() {
    let root = std::env::temp_dir().join(format!("arbitrate-setup-err-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let blocker = root.join("not-a-dir");
    std::fs::write(&blocker, b"file").unwrap();
    let unwritable = blocker.join("config.json");
    let mut input = ["6", "glm-key"].into_iter();
    let err = wizard(
        &unwritable,
        || input.next().map(str::to_owned),
        &mut Vec::new(),
        |_| async { panic!("GLM must not probe") },
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("setup: save config") || err.contains("setup: load existing config"),
        "unexpected error: {err}"
    );
    std::fs::remove_dir_all(root).unwrap();

    let (source, signal) = arbitrate_tools::cancel::CancelSource::new();
    source.cancel();
    let err = ping("sk-test".into(), signal, None).await.unwrap_err();
    assert_eq!(err, "cancelled");
}
