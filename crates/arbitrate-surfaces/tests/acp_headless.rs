use arbitrate_surfaces::acp::headless::{
    MODEL_ENV_VAR, PROVIDER_ENV_VAR, YOLO_ENV_VAR, provider_model_from_env, yolo_from_env,
};
use arbitrate_tools::permission::{Action, Display, Kind, Policy, Preference};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "arbitrate-acp-headless-{prefix}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stub_env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    move |key: &str| map.get(key).cloned()
}

#[test]
fn yolo_from_env_parses_truthy_and_falsy_values() {
    assert_eq!(YOLO_ENV_VAR, "SEEK_ACP_YOLO");
    assert!(!yolo_from_env(|_| None));

    let cases = [
        ("unset", None, false),
        ("empty", Some(""), false),
        ("one", Some("1"), true),
        ("one padded", Some(" 1 "), true),
        ("true", Some("true"), true),
        ("TRUE", Some("TRUE"), true),
        ("yes", Some("yes"), true),
        ("on", Some("on"), true),
        ("zero", Some("0"), false),
        ("false", Some("false"), false),
        ("off", Some("off"), false),
        ("garbage", Some("maybe"), false),
    ];

    for (name, val, want) in cases {
        let got = match val {
            Some(v) => yolo_from_env(stub_env(&[(YOLO_ENV_VAR, v)])),
            None => yolo_from_env(stub_env(&[])),
        };
        assert_eq!(got, want, "case {name}");
    }
}

#[test]
fn provider_model_from_env_trims_and_preserves_plain_names() {
    assert_eq!(PROVIDER_ENV_VAR, "SEEK_ACP_PROVIDER");
    assert_eq!(MODEL_ENV_VAR, "SEEK_ACP_MODEL");
    assert_eq!(
        provider_model_from_env(|_| None),
        (String::new(), String::new())
    );

    let cases: &[(&str, &[(&str, &str)], &str, &str)] = &[
        ("unset", &[], "", ""),
        (
            "both set",
            &[(PROVIDER_ENV_VAR, "glm"), (MODEL_ENV_VAR, "glm-5.3")],
            "glm",
            "glm-5.3",
        ),
        ("provider only", &[(PROVIDER_ENV_VAR, "glm")], "glm", ""),
        (
            "model only",
            &[(MODEL_ENV_VAR, "deepseek-flash")],
            "",
            "deepseek-flash",
        ),
        (
            "whitespace-only counts as unset",
            &[(PROVIDER_ENV_VAR, "  "), (MODEL_ENV_VAR, "\t")],
            "",
            "",
        ),
        (
            "names are trimmed not truthiness-parsed",
            &[
                (PROVIDER_ENV_VAR, " deepseek "),
                (MODEL_ENV_VAR, " deepseek-v4-pro "),
            ],
            "deepseek",
            "deepseek-v4-pro",
        ),
    ];

    for &(name, env, want_provider, want_model) in cases {
        let (provider, model) = provider_model_from_env(stub_env(env));
        assert_eq!(
            (provider.as_str(), model.as_str()),
            (want_provider, want_model),
            "case {name}"
        );
    }
}

#[tokio::test]
async fn acp_headless_pref_bash_gate_respects_deny_default_and_yolo_opt_in() {
    const DANGEROUS: &str = "git commit -am 'card work'";

    for (name, env, want_denied) in [
        ("default deny (env unset)", &[][..], true),
        ("SEEK_ACP_YOLO=1 -> yolo", &[(YOLO_ENV_VAR, "1")][..], false),
    ] {
        let dir = TempDir::new("gate");
        let pref = if yolo_from_env(stub_env(env)) {
            Preference::Yolo
        } else {
            Preference::Deny
        };
        let policy = Policy::new(dir.path(), pref).expect("policy");

        let dangerous_action = Action {
            kind: Kind::Bash,
            path: None,
            command: Some(DANGEROUS.to_owned()),
            read_only: false,
            display: Display::default(),
        };
        let verdict = policy.check(&dangerous_action).await;
        if want_denied {
            let err = verdict.expect_err(name);
            assert!(err.is_denied(), "{name}: expected denied, got {err}");
            let ro_action = Action {
                kind: Kind::Bash,
                path: None,
                command: Some("cargo check --locked".to_owned()),
                read_only: true,
                display: Display::default(),
            };
            policy
                .check(&ro_action)
                .await
                .expect("read-only bash must pass under Deny");
        } else {
            verdict.expect("bash must pass under Yolo");
        }
    }
}
