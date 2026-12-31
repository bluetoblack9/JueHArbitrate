use super::args::Flags;
use arbitrate_agent::Lane;
use arbitrate_agent::subagent::Routes;
use arbitrate_core::config::{self, Config, EnvLookup};
use arbitrate_core::pricing::{MODEL_GLM_53, MODEL_OPENCODE_V41_FLASH, MODEL_V41_FLASH};
use arbitrate_llm::{
    AnthropicProvider, CompatibleProvider, GeminiProvider, OpenAiProvider,
    transport::{DEFAULT_REQUEST_TIMEOUT, TransportClient},
};
use reqwest::Url;
use std::sync::Arc;

pub struct BuiltProvider {
    pub name: &'static str,
    pub lane: Lane,
    pub label: String,
    pub model: &'static str,
    pub catalog_key: Option<String>,
}

const AUTOMATIC: [&str; 5] = ["deepseek", "anthropic", "openai", "gemini", "glm"];
const GLM: &str = "https://open.bigmodel.cn/api/paas/v4/chat/completions";
const OPENCODE: &str = "https://opencode.ai/inference/go/openai/v1/chat/completions";

struct Route<'a> {
    name: &'static str,
    key: String,
    url: String,
    model: &'static str,
    label: &'a str,
}

fn resolve<'a>(flags: &'a Flags, cfg: &'a Config, env: EnvLookup<'_>) -> Result<Route<'a>, String> {
    let name = if !flags.provider.is_empty() {
        flags.provider.as_str()
    } else if let Some(name) = AUTOMATIC
        .into_iter()
        .find(|name| !config::key_for_with(cfg, name, env).is_empty())
    {
        name
    } else if !cfg.default_provider.is_empty() {
        &cfg.default_provider
    } else {
        "deepseek"
    };
    resolve_named(name, flags, cfg, env)
}

fn resolve_named<'a>(
    name: &'a str,
    flags: &'a Flags,
    cfg: &Config,
    env: EnvLookup<'_>,
) -> Result<Route<'a>, String> {
    let key_for = |name| config::key_for_with(cfg, name, env);
    let (canonical, label, model, default) = match name {
        "deepseek" => (
            "deepseek",
            "",
            MODEL_V41_FLASH,
            arbitrate_deepseek::DEFAULT_BASE_URL,
        ),
        "anthropic" => (
            "anthropic",
            "Anthropic",
            "claude-sonnet-4-20250514",
            arbitrate_llm::DEFAULT_ANTHROPIC_BASE_URL,
        ),
        "openai" => (
            "openai",
            "OpenAI",
            "gpt-4o",
            "https://api.openai.com/v1/chat/completions",
        ),
        "gemini" => (
            "gemini",
            "Gemini",
            "gemini-2.0-flash",
            arbitrate_llm::DEFAULT_GEMINI_BASE_URL,
        ),
        "glm" => ("glm", "GLM", MODEL_GLM_53, GLM),
        "opencode" => ("opencode", "OpenCode", MODEL_OPENCODE_V41_FLASH, OPENCODE),
        "compatible" => {
            if flags.base_url.is_empty() {
                return Err("--base-url is required for --provider=compatible".into());
            }
            (
                "compatible",
                flags.provider_name.as_str(),
                "",
                flags.base_url.as_str(),
            )
        }
        _ => {
            return Err(format!(
                "unknown --provider {name:?}; valid: deepseek | anthropic | openai | gemini | glm | opencode | compatible"
            ));
        }
    };
    let key = if canonical == "compatible" {
        ["OPENAI_API_KEY", "DEEPSEEK_API_KEY"]
            .into_iter()
            .filter_map(env)
            .find(|k| !k.is_empty())
            .unwrap_or_else(|| key_for(label))
    } else {
        key_for(canonical)
    };
    if canonical != "compatible" && key.is_empty() {
        let brand = if label.is_empty() { "DeepSeek" } else { label };
        return Err(format!(
            "no {brand} API key — set {} or run arbitrate once to use the setup wizard",
            config::env_var_for(canonical).unwrap()
        ));
    }
    let url = if matches!(canonical, "glm" | "opencode") {
        let configured = config::base_url_for_with(cfg, canonical, env);
        [configured.as_str(), flags.base_url.as_str(), default]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap()
            .to_owned()
    } else {
        default.to_owned()
    };
    Ok(Route {
        name: canonical,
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
    build_route(resolve(flags, cfg, env)?, endpoint)
}

/// Builds the available child lanes from their own named configurations.
pub fn subagent_routes(
    flags: &Flags,
    cfg: &Config,
    env: EnvLookup<'_>,
    parent: &Lane,
    endpoint: Option<Url>,
) -> Routes {
    let named = |name| {
        let route = resolve_named(name, flags, cfg, env).ok()?;
        let has_endpoint = matches!(name, "glm" | "opencode")
            && (!flags.base_url.is_empty()
                || !config::base_url_for_with(cfg, name, env).is_empty());
        let endpoint = if has_endpoint { None } else { endpoint.clone() };
        build_route(route, endpoint).ok().map(|built| built.lane)
    };
    Routes {
        deepseek: match parent {
            Lane::DeepSeek(_) => Some(parent.clone()),
            Lane::Provider(_) => named("deepseek"),
        },
        glm: named("glm"),
        opencode: named("opencode"),
    }
}

fn build_route(route: Route<'_>, endpoint: Option<Url>) -> Result<BuiltProvider, String> {
    let Route {
        name,
        key,
        url,
        model,
        label,
    } = route;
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
        name,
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

    #[test]
    fn named_children_reuse_the_direct_client_and_omit_an_invalid_lane() {
        let flags = Flags::parse(&[]).unwrap();
        let cfg = Config::default();
        let configured = |key: &str| match key {
            "GLM_API_KEY" => Some("glm-fixture".into()),
            "GLM_BASE_URL" => Some("https://user:fixture-password@example.invalid/chat".into()),
            "OPENAI_API_KEY" => Some("unrelated-fixture".into()),
            _ => None,
        };
        let direct = Arc::new(arbitrate_deepseek::Client::new("deepseek-fixture".into()).unwrap());
        let routes = subagent_routes(
            &flags,
            &cfg,
            &configured,
            &Lane::DeepSeek(direct.clone()),
            None,
        );
        let Some(Lane::DeepSeek(reused)) = routes.deepseek else {
            panic!("missing inherited DeepSeek route");
        };
        assert!(Arc::ptr_eq(&direct, &reused));
        assert!(routes.glm.is_none());
        assert!(routes.opencode.is_none());
    }

    #[test]
    fn a_configured_parent_endpoint_does_not_become_the_child_fallback() {
        let mut flags = Flags::parse(&[]).unwrap();
        let mut cfg = Config::default();
        for (parent, child, child_default) in
            [("glm", "opencode", OPENCODE), ("opencode", "glm", GLM)]
        {
            cfg.providers.clear();
            flags.provider = parent.into();
            config::set_key(&mut cfg, parent, "parent-fixture");
            config::set_key(&mut cfg, child, "child-fixture");
            cfg.providers.get_mut(parent).unwrap().base_url =
                "http://fixture.invalid/parent".into();
            assert_eq!(
                resolve(&flags, &cfg, &|_| None).unwrap().url,
                "http://fixture.invalid/parent"
            );
            assert_eq!(
                resolve_named(child, &flags, &cfg, &|_| None).unwrap().url,
                child_default
            );
        }
    }

    #[test]
    fn provider_parent_builds_deepseek_child_with_injected_endpoint_only_with_deepseek_key() {
        let mut parent_flags = Flags::parse(&[]).unwrap();
        parent_flags.provider = "openai".into();
        let cfg = Config {
            default_provider: "openai".into(),
            ..Default::default()
        };
        let without_deepseek = |key: &str| match key {
            "OPENAI_API_KEY" => Some("openai-fixture".into()),
            "GLM_API_KEY" => Some("glm-fixture".into()),
            _ => None,
        };
        let parent = build(&parent_flags, &cfg, &without_deepseek, None)
            .unwrap()
            .lane;
        assert!(matches!(parent, Lane::Provider(_)));

        let flags = Flags::parse(&[]).unwrap();
        let injected = Url::parse("http://127.0.0.1:18080").unwrap();
        let routes_without_ds = subagent_routes(
            &flags,
            &cfg,
            &without_deepseek,
            &parent,
            Some(injected.clone()),
        );
        assert!(routes_without_ds.deepseek.is_none());
        assert!(routes_without_ds.glm.is_some());
        assert!(routes_without_ds.opencode.is_none());

        let with_deepseek = |key: &str| match key {
            "DEEPSEEK_API_KEY" => Some("deepseek-fixture".into()),
            "OPENAI_API_KEY" => Some("openai-fixture".into()),
            _ => None,
        };
        let routes_with_ds = subagent_routes(&flags, &cfg, &with_deepseek, &parent, Some(injected));
        assert!(matches!(routes_with_ds.deepseek, Some(Lane::DeepSeek(_))));
        assert!(routes_with_ds.glm.is_none());
        assert!(routes_with_ds.opencode.is_none());

        // An injected endpoint rejected by DeepSeek client construction drops the child lane,
        // confirming the injected endpoint is passed through rather than falling back to default.
        let rejected_endpoint = Url::parse("http://user:pass@127.0.0.1:18080").unwrap();
        let routes_rejected = subagent_routes(
            &flags,
            &cfg,
            &with_deepseek,
            &parent,
            Some(rejected_endpoint),
        );
        assert!(routes_rejected.deepseek.is_none());
    }
}
