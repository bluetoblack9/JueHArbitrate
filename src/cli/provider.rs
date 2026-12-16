use super::args::Flags;
use arbitrate_agent::Lane;
use arbitrate_core::config::{self, Config, EnvLookup};
use arbitrate_llm::{
    AnthropicProvider, CompatibleProvider, GeminiProvider, OpenAiProvider,
    transport::{DEFAULT_REQUEST_TIMEOUT, TransportClient},
};
use reqwest::Url;
use std::sync::Arc;

pub struct BuiltProvider {
    pub lane: Lane,
    pub label: String,
    pub model: &'static str,
    pub catalog_key: Option<String>,
}

const AUTOMATIC: [&str; 5] = ["deepseek", "anthropic", "openai", "gemini", "glm"];
const GLM: &str = "https://open.bigmodel.cn/api/paas/v4/chat/completions";
const OPENCODE: &str = "https://opencode.ai/inference/go/openai/v1/chat/completions";

struct Route<'a> {
    name: &'a str,
    key: String,
    url: String,
    model: &'static str,
    label: &'a str,
}

fn resolve<'a>(flags: &'a Flags, cfg: &'a Config, env: EnvLookup<'_>) -> Result<Route<'a>, String> {
    let key_for = |name| config::key_for_with(cfg, name, env);
    let name = if !flags.provider.is_empty() {
        flags.provider.as_str()
    } else if let Some(name) = AUTOMATIC.into_iter().find(|name| !key_for(name).is_empty()) {
        name
    } else if !cfg.default_provider.is_empty() {
        &cfg.default_provider
    } else {
        "deepseek"
    };
    let (label, model, default) = match name {
        "deepseek" => ("", "deepseek-flash", arbitrate_deepseek::DEFAULT_BASE_URL),
        "anthropic" => (
            "Anthropic",
            "claude-sonnet-4-20250514",
            arbitrate_llm::DEFAULT_ANTHROPIC_BASE_URL,
        ),
        "openai" => (
            "OpenAI",
            "gpt-4o",
            "https://api.openai.com/v1/chat/completions",
        ),
        "gemini" => (
            "Gemini",
            "gemini-2.0-flash",
            arbitrate_llm::DEFAULT_GEMINI_BASE_URL,
        ),
        "glm" => ("GLM", "glm-5.3", GLM),
        "opencode" => ("OpenCode", "deepseek-v4.1-flash", OPENCODE),
        "compatible" => {
            if flags.base_url.is_empty() {
                return Err("--base-url is required for --provider=compatible".into());
            }
            (flags.provider_name.as_str(), "", flags.base_url.as_str())
        }
        _ => {
            return Err(format!(
                "unknown --provider {name:?}; valid: deepseek | anthropic | openai | gemini | glm | opencode | compatible"
            ));
        }
    };
    let key = if name == "compatible" {
        ["OPENAI_API_KEY", "DEEPSEEK_API_KEY"]
            .into_iter()
            .filter_map(env)
            .find(|k| !k.is_empty())
            .unwrap_or_else(|| key_for(label))
    } else {
        key_for(name)
    };
    if name != "compatible" && key.is_empty() {
        let brand = if label.is_empty() { "DeepSeek" } else { label };
        return Err(format!(
            "no {brand} API key — set {} or run arbitrate once to use the setup wizard",
            config::env_var_for(name).unwrap()
        ));
    }
    let url = if matches!(name, "glm" | "opencode") {
        let configured = config::base_url_for_with(cfg, name, env);
        [configured.as_str(), flags.base_url.as_str(), default]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap()
            .to_owned()
    } else {
        default.to_owned()
    };
    Ok(Route {
        name,
        key,
        url,
        model,
        label,
    })
}

pub fn build(
    flags: &Flags,
    cfg: &Config,
    env: EnvLookup<'_>,
    endpoint: Option<Url>,
) -> Result<BuiltProvider, String> {
    let Route {
        name,
        key,
        url,
        model,
        label,
    } = resolve(flags, cfg, env)?;
    let proxy = endpoint.is_none();
    let target = Url::parse(&url).map_err(|_| "invalid provider endpoint")?;
    if !matches!(target.scheme(), "http" | "https")
        || !target.has_host()
        || !target.username().is_empty()
        || target.password().is_some()
        || target.fragment().is_some()
    {
        return Err("invalid provider endpoint".into());
    }
    let url = endpoint.unwrap_or(target);
    let catalog_key = (name == "opencode").then(|| key.clone());
    let lane = match name {
        "deepseek" => Lane::DeepSeek(Arc::new(
            if proxy {
                arbitrate_deepseek::Client::new(key)
            } else {
                arbitrate_deepseek::Client::with_options(
                    key,
                    url,
                    DEFAULT_REQUEST_TIMEOUT,
                    reqwest::Client::builder().no_proxy(),
                )
            }
            .map_err(|e| e.to_string())?,
        )),
        "anthropic" => Lane::Provider(Arc::new(
            AnthropicProvider::new(url.as_str(), &key, proxy).map_err(|e| e.to_string())?,
        )),
        "gemini" => Lane::Provider(Arc::new(
            GeminiProvider::new(url.as_str(), &key, proxy).map_err(|e| e.to_string())?,
        )),
        _ => {
            let client =
                TransportClient::new(Default::default(), proxy).map_err(|e| e.to_string())?;
            let openai = OpenAiProvider::with_options(key, url, client, DEFAULT_REQUEST_TIMEOUT)
                .map_err(|e| e.to_string())?;
            if name == "openai" {
                Lane::Provider(Arc::new(openai))
            } else {
                Lane::Provider(Arc::new(CompatibleProvider::new(label.to_owned(), openai)))
            }
        }
    };
    Ok(BuiltProvider {
        lane,
        label: label.into(),
        model,
        catalog_key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn key_priority_and_endpoint_ownership() {
        let mut flags = Flags::parse(&[]).unwrap();
        let mut cfg = Config {
            default_provider: "opencode".into(),
            ..Default::default()
        };
        let env = |k: &str| match k {
            "OPENAI_API_KEY" => Some("ai".into()),
            "OPENCODE_API_KEY" => Some("code".into()),
            _ => None,
        };
        flags.base_url = "http://fixture".into();
        let r = resolve(&flags, &cfg, &env).unwrap();
        assert_eq!(
            (r.name, r.model, r.url.as_str()),
            (
                "openai",
                "gpt-4o",
                "https://api.openai.com/v1/chat/completions"
            )
        );
        config::set_key(&mut cfg, "deepseek", "disk");
        assert_eq!(resolve(&flags, &cfg, &env).unwrap().key, "disk");
        flags.provider = "compatible".into();
        assert_eq!(resolve(&flags, &cfg, &env).unwrap().key, "ai");
        assert!(resolve(&flags, &cfg, &|_| None).unwrap().key.is_empty());
        for (name, base) in [("glm", GLM), ("opencode", OPENCODE)] {
            flags.provider = name.into();
            config::set_key(&mut cfg, name, "secret");
            flags.base_url.clear();
            assert_eq!(resolve(&flags, &cfg, &env).unwrap().url, base);
            flags.base_url = "http://cli".into();
            assert_eq!(resolve(&flags, &cfg, &env).unwrap().url, "http://cli");
            cfg.providers.get_mut(name).unwrap().base_url = "http://cfg".into();
            assert_eq!(resolve(&flags, &cfg, &env).unwrap().url, "http://cfg");
            let route = resolve(&flags, &cfg, &|k| {
                k.ends_with("_BASE_URL").then(|| "http://env".into())
            })
            .unwrap();
            assert_eq!(route.url, "http://env");
        }
    }

    #[test]
    fn endpoint_validation_rejects_bad_schemes_credentials_and_fragments_without_leaking_secrets() {
        let secret = "super-secret-pass";
        let cred_url = format!("https://user:{secret}@example.com/v1/chat");
        let cfg = Config::default();
        for bad in [
            "ftp://example.com/chat",
            "https://",
            &cred_url,
            "https://example.com/v1/chat#frag",
        ] {
            let mut flags = Flags::parse(&[]).unwrap();
            flags.provider = "compatible".into();
            flags.base_url = bad.into();
            let err = match build(&flags, &cfg, &|_| None, None) {
                Ok(_) => panic!("expected invalid endpoint error for {bad}"),
                Err(err) => err,
            };
            assert!(!err.contains(secret), "secret leaked in error: {err}");
        }
    }
}
