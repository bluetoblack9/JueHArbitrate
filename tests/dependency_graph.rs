use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::process::Command;

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Violation {
    from: String,
    to: String,
    kind: &'static str,
}

fn allow_table() -> BTreeMap<String, Vec<String>> {
    let rows: &[(&str, &[&str])] = &[
        ("arbitrate-core", &[]),
        ("arbitrate-deepseek", &["arbitrate-core"]),
        ("arbitrate-llm", &["arbitrate-core"]),
        ("arbitrate-state", &["arbitrate-core"]),
        (
            "arbitrate-tools",
            &["arbitrate-core", "arbitrate-state", "arbitrate-deepseek"],
        ),
        (
            "arbitrate-agent",
            &[
                "arbitrate-core",
                "arbitrate-state",
                "arbitrate-tools",
                "arbitrate-deepseek",
                "arbitrate-llm",
            ],
        ),
        (
            "arbitrate-tui",
            &[
                "arbitrate-core",
                "arbitrate-state",
                "arbitrate-tools",
                "arbitrate-deepseek",
                "arbitrate-llm",
                "arbitrate-agent",
            ],
        ),
        (
            "arbitrate-surfaces",
            &[
                "arbitrate-core",
                "arbitrate-state",
                "arbitrate-tools",
                "arbitrate-deepseek",
                "arbitrate-llm",
                "arbitrate-agent",
            ],
        ),
        (
            "arbitrate",
            &[
                "arbitrate-core",
                "arbitrate-state",
                "arbitrate-deepseek",
                "arbitrate-llm",
                "arbitrate-tools",
                "arbitrate-agent",
                "arbitrate-tui",
                "arbitrate-surfaces",
            ],
        ),
    ];
    rows.iter()
        .map(|(k, v)| (k.to_string(), v.iter().map(|s| s.to_string()).collect()))
        .collect()
}

/// 直接边违规 + BFS 传递闭包违规（去重：direct 优先）。
fn check_edges(
    edges: &[(String, String)],
    allow: &BTreeMap<String, Vec<String>>,
) -> Vec<Violation> {
    let mut out: BTreeSet<Violation> = BTreeSet::new();
    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (f, t) in edges {
        adj.entry(f.clone()).or_default().push(t.clone());
        let ok = allow.get(f).map(|a| a.contains(t)).unwrap_or(false);
        if !ok {
            out.insert(Violation {
                from: f.clone(),
                to: t.clone(),
                kind: "direct",
            });
        }
    }
    for src in allow.keys() {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut q: VecDeque<String> = VecDeque::new();
        q.push_back(src.clone());
        while let Some(n) = q.pop_front() {
            for t in adj.get(&n).cloned().unwrap_or_default() {
                if seen.insert(t.clone()) {
                    q.push_back(t.clone());
                }
            }
        }
        for t in seen {
            if &t == src {
                continue;
            }
            let ok = allow.get(src).map(|a| a.contains(&t)).unwrap_or(false);
            if !ok
                && !out
                    .iter()
                    .any(|v| v.from == *src && v.to == t && v.kind == "direct")
            {
                out.insert(Violation {
                    from: src.clone(),
                    to: t,
                    kind: "transitive",
                });
            }
        }
    }
    out.into_iter().collect()
}

/// workspace_members 的 package ID 定义内部成员；packages 还含第三方包，不能全部当成本地包。
/// 按成员声明的 name + path 定位目标成员，兼容 dependency rename，排除同名外部包。
/// 遍历全部依赖声明，不按 kind/target/optional 过滤，保留三平台和未启用 feature 的边。
fn local_edges(meta: &serde_json::Value) -> Vec<(String, String)> {
    let member_ids: BTreeSet<&str> = meta["workspace_members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect();
    let members: Vec<&serde_json::Value> = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| member_ids.contains(p["id"].as_str().unwrap()))
        .collect();
    let mut edges = Vec::new();
    for p in &members {
        let from = p["name"].as_str().unwrap().to_string();
        for d in p["dependencies"].as_array().unwrap() {
            let Some(path) = d["path"].as_str() else {
                continue;
            };
            if let Some(target) = members.iter().find(|target| {
                target["name"] == d["name"]
                    && std::path::Path::new(target["manifest_path"].as_str().unwrap()).parent()
                        == Some(std::path::Path::new(path))
            }) {
                edges.push((from.clone(), target["name"].as_str().unwrap().to_string()));
            }
        }
    }
    edges.sort();
    edges.dedup();
    edges
}

fn s(x: &str) -> String {
    x.to_string()
}

#[test]
fn real_workspace_obey_allow_list() {
    let out = Command::new(env!("CARGO"))
        .args(["metadata", "--locked", "--format-version", "1"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let edges = local_edges(&meta);
    let v = check_edges(&edges, &allow_table());
    assert!(v.is_empty(), "依赖违规: {v:?}");
    for provider in ["arbitrate-deepseek", "arbitrate-llm"] {
        let targets: BTreeSet<_> = edges
            .iter()
            .filter(|(from, _)| from == provider)
            .map(|(_, to)| to.as_str())
            .collect();
        assert_eq!(targets, BTreeSet::from(["arbitrate-core"]), "{provider}");
    }
}

#[test]
fn synthetic_legal_chain_passes() {
    // 合法链的允许表必须传递闭合：a 允许 b 也允许 c，否则 a→c 传递可达即违规
    let allow: BTreeMap<String, Vec<String>> = [
        (s("a"), vec![s("b"), s("c")]),
        (s("b"), vec![s("c")]),
        (s("c"), vec![]),
    ]
    .into_iter()
    .collect();
    let edges = vec![(s("a"), s("b")), (s("b"), s("c"))];
    assert!(check_edges(&edges, &allow).is_empty());
}

#[test]
fn synthetic_direct_violations() {
    // 镜像真实禁令：core 反向、deepseek→llm、state→provider、tools→agent
    let allow = allow_table();
    for (f, t) in [
        ("arbitrate-core", "arbitrate-state"),
        ("arbitrate-deepseek", "arbitrate-llm"),
        ("arbitrate-state", "arbitrate-deepseek"),
        ("arbitrate-state", "arbitrate-llm"),
        ("arbitrate-tools", "arbitrate-agent"),
        ("arbitrate-surfaces", "arbitrate-tui"),
        ("arbitrate-tui", "arbitrate-surfaces"),
    ] {
        let v = check_edges(&[(s(f), s(t))], &allow);
        assert!(
            v.iter()
                .any(|v| v.from == f && v.to == t && v.kind == "direct"),
            "{f}->{t} 应判 direct"
        );
    }
}

#[test]
fn synthetic_indirect_only_violation() {
    // 构造图：a→b、b→c 直接边各自合法，但 a 的允许表不含 c（闭包被打破）→ 仅 transitive
    let allow: BTreeMap<String, Vec<String>> = [
        (s("a"), vec![s("b")]),
        (s("b"), vec![s("c")]),
        (s("c"), vec![]),
    ]
    .into_iter()
    .collect();
    let edges = vec![(s("a"), s("b")), (s("b"), s("c"))];
    let v = check_edges(&edges, &allow);
    assert_eq!(
        v,
        vec![Violation {
            from: s("a"),
            to: s("c"),
            kind: "transitive"
        }]
    );
}

#[test]
fn metadata_filters_external_packages_and_same_name_dependencies() {
    let meta = serde_json::json!({
        "workspace_members": ["root-id", "core-id"],
        "packages": [
            {"id":"root-id", "name":"arbitrate", "manifest_path":"/w/Cargo.toml",
             "dependencies":[
                 {"name":"serde_json", "path":null},
                 {"name":"arbitrate-core", "path":"/w/core", "rename":"core_alias"},
                 {"name":"arbitrate-core", "path":"/external/core"}
             ]},
            {"id":"core-id", "name":"arbitrate-core", "manifest_path":"/w/core/Cargo.toml", "dependencies":[]},
            {"id":"json-id", "name":"serde_json", "manifest_path":"/external/json/Cargo.toml",
             "dependencies":[{"name":"arbitrate-core", "path":"/w/core"}]},
            {"id":"external-core-id", "name":"arbitrate-core", "manifest_path":"/external/core/Cargo.toml", "dependencies":[]}
        ]
    });
    let edges = local_edges(&meta);
    assert_eq!(edges, vec![(s("arbitrate"), s("arbitrate-core"))]);
    assert!(check_edges(&edges, &allow_table()).is_empty());
}

#[test]
fn metadata_keeps_dev_build_optional_and_other_target_declarations() {
    let meta = serde_json::json!({
        "workspace_members": ["core-id", "state-id", "deepseek-id", "llm-id"],
        "packages": [
            {"id":"core-id", "name":"arbitrate-core", "manifest_path":"/w/core/Cargo.toml",
             "dependencies":[
                 {"name":"arbitrate-state", "path":"/w/state", "kind":null, "target":null},
                 {"name":"arbitrate-deepseek", "path":"/w/deepseek", "kind":"dev", "target":"cfg(windows)"},
                 {"name":"arbitrate-llm", "path":"/w/llm", "kind":"build", "optional":true, "target":"cfg(target_os = \"linux\")"}
             ]},
            {"id":"state-id", "name":"arbitrate-state", "manifest_path":"/w/state/Cargo.toml", "dependencies":[]},
            {"id":"deepseek-id", "name":"arbitrate-deepseek", "manifest_path":"/w/deepseek/Cargo.toml", "dependencies":[]},
            {"id":"llm-id", "name":"arbitrate-llm", "manifest_path":"/w/llm/Cargo.toml", "dependencies":[]}
        ]
    });
    let edges = local_edges(&meta);
    assert_eq!(edges.len(), 3);
    let violations = check_edges(&edges, &allow_table());
    assert_eq!(violations.len(), 3);
    assert!(violations.iter().all(|v| v.kind == "direct"));
}

const FORBIDDEN_EXTERNAL_FOR_PURE_LAYERS: &[&str] = &[
    "reqwest",
    "hyper",
    "hyper-util",
    "h2",
    "rustls",
    "tokio-rustls",
    "native-tls",
    "ratatui",
    "crossterm",
    "unicode-width",
    "unicode-segmentation",
    "pulldown-cmark",
    "syntect",
    "tokio",
    "landlock",
];

const FORBIDDEN_WORKSPACE_C_SYS: &[&str] = &[
    "onig_sys",
    "libz-sys",
    "bzip2-sys",
    "zstd-sys",
    "openssl-sys",
    "x11",
    "x11-dl",
    "wayland-sys",
];

fn resolved_external_closures(meta: &serde_json::Value) -> BTreeMap<String, BTreeSet<String>> {
    let id_to_name: BTreeMap<&str, &str> = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["id"].as_str().unwrap(), p["name"].as_str().unwrap()))
        .collect();
    let member_ids: BTreeSet<&str> = meta["workspace_members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect();
    let nodes: BTreeMap<&str, Vec<&str>> = meta["resolve"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            let id = n["id"].as_str().unwrap();
            let deps = n["deps"]
                .as_array()
                .unwrap()
                .iter()
                .map(|d| d["pkg"].as_str().unwrap())
                .collect();
            (id, deps)
        })
        .collect();

    let mut closures = BTreeMap::new();
    for member_id in &member_ids {
        let member_name = id_to_name[member_id].to_string();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut queue: VecDeque<&str> = VecDeque::new();
        queue.push_back(member_id);
        while let Some(cur) = queue.pop_front() {
            for next in nodes.get(cur).cloned().unwrap_or_default() {
                if seen.insert(next) {
                    queue.push_back(next);
                }
            }
        }
        let external: BTreeSet<String> = seen
            .into_iter()
            .filter(|id| !member_ids.contains(id))
            .map(|id| id_to_name[id].to_string())
            .collect();
        closures.insert(member_name, external);
    }
    closures
}

fn check_forbidden_external(
    closures: &BTreeMap<String, BTreeSet<String>>,
    pure_members: &[&str],
    forbidden: &[&str],
) -> Vec<(String, String)> {
    let mut hits = Vec::new();
    for member in pure_members {
        let deps = closures
            .get(*member)
            .unwrap_or_else(|| panic!("missing workspace member in resolve graph: {member}"));
        for bad in forbidden {
            if deps.contains(*bad) {
                hits.push(((*member).to_string(), (*bad).to_string()));
            }
        }
    }
    hits
}

fn resolved_c_sys_hits(meta: &serde_json::Value, forbidden: &[&str]) -> Vec<String> {
    let id_to_name: BTreeMap<&str, &str> = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["id"].as_str().unwrap(), p["name"].as_str().unwrap()))
        .collect();
    let mut hits: BTreeSet<String> = BTreeSet::new();
    for node in meta["resolve"]["nodes"].as_array().unwrap() {
        if let Some(&name) = id_to_name.get(node["id"].as_str().unwrap())
            && forbidden.contains(&name)
        {
            hits.insert(name.to_string());
        }
    }
    hits.into_iter().collect()
}

fn serde_json_has_preserve_order(meta: &serde_json::Value) -> bool {
    let id_to_name: BTreeMap<&str, &str> = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["id"].as_str().unwrap(), p["name"].as_str().unwrap()))
        .collect();
    meta["resolve"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| id_to_name.get(n["id"].as_str().unwrap()) == Some(&"serde_json"))
        .any(|n| {
            n["features"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f.as_str() == Some("preserve_order"))
        })
}

#[test]
fn real_workspace_core_and_state_have_no_forbidden_external_deps_or_preserve_order() {
    for extra in [&[][..], &["--all-features"][..]] {
        let mut cmd = Command::new(env!("CARGO"));
        cmd.args(["metadata", "--locked", "--format-version", "1"])
            .args(extra);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "cargo metadata {extra:?} failed");
        let meta: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();

        let edges = local_edges(&meta);
        let state_targets: BTreeSet<_> = edges
            .iter()
            .filter(|(from, _)| from == "arbitrate-state")
            .map(|(_, to)| to.as_str())
            .collect();
        assert_eq!(state_targets, BTreeSet::from(["arbitrate-core"]));

        let tools_targets: BTreeSet<_> = edges
            .iter()
            .filter(|(from, _)| from == "arbitrate-tools")
            .map(|(_, to)| to.as_str())
            .collect();
        assert_eq!(
            tools_targets,
            BTreeSet::from(["arbitrate-core", "arbitrate-state", "arbitrate-deepseek"])
        );

        let closures = resolved_external_closures(&meta);
        let hits = check_forbidden_external(
            &closures,
            &["arbitrate-core", "arbitrate-state"],
            FORBIDDEN_EXTERNAL_FOR_PURE_LAYERS,
        );
        assert!(hits.is_empty(), "禁止的外部传递依赖 ({extra:?}): {hits:?}");
        let c_sys_hits = resolved_c_sys_hits(&meta, FORBIDDEN_WORKSPACE_C_SYS);
        assert!(
            c_sys_hits.is_empty(),
            "workspace 禁止引入破坏 musl 静态二进制的 C-sys 依赖 ({extra:?}): {c_sys_hits:?}"
        );
        assert!(
            !serde_json_has_preserve_order(&meta),
            "workspace 禁止启用 serde_json/preserve_order ({extra:?})"
        );
    }
}

fn resolved_features(meta: &serde_json::Value, pkg_name: &str) -> BTreeSet<String> {
    let id_to_name: BTreeMap<&str, &str> = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["id"].as_str().unwrap(), p["name"].as_str().unwrap()))
        .collect();
    meta["resolve"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| id_to_name.get(n["id"].as_str().unwrap()) == Some(&pkg_name))
        .flat_map(|n| n["features"].as_array().unwrap().iter())
        .map(|f| f.as_str().unwrap().to_string())
        .collect()
}

fn declared_features(meta: &serde_json::Value, pkg_name: &str) -> BTreeSet<String> {
    meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"].as_str() == Some(pkg_name))
        .and_then(|p| p["features"].as_object())
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

fn is_reachable(edges: &[(String, String)], src: &str, dst: &str) -> bool {
    let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (f, t) in edges {
        adj.entry(f.as_str()).or_default().push(t.as_str());
    }
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut q: VecDeque<&str> = VecDeque::new();
    q.push_back(src);
    while let Some(cur) = q.pop_front() {
        for &next in adj.get(cur).into_iter().flatten() {
            if next == dst {
                return true;
            }
            if seen.insert(next) {
                q.push_back(next);
            }
        }
    }
    false
}

#[test]
fn real_workspace_surfaces_isolation_feishu_default_off_and_no_h2() {
    for extra in [&[][..], &["--all-features"][..]] {
        let mut cmd = Command::new(env!("CARGO"));
        cmd.args(["metadata", "--locked", "--format-version", "1"])
            .args(extra);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "cargo metadata {extra:?} failed");
        let meta: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();

        let declared = declared_features(&meta, "arbitrate-surfaces");
        assert!(
            declared.contains("feishu"),
            "arbitrate-surfaces must declare optional feature `feishu`"
        );
        if extra.is_empty() {
            for pkg in ["arbitrate-surfaces", "arbitrate"] {
                let active = resolved_features(&meta, pkg);
                assert!(
                    !active.contains("feishu"),
                    "{pkg} must NOT enable `feishu` in default build: {active:?}"
                );
            }
        } else {
            assert!(resolved_features(&meta, "arbitrate-surfaces").contains("feishu"));
        }
        let im = resolved_c_sys_hits(
            &meta,
            &[
                "feishu",
                "feishu-sdk",
                "lark-sdk",
                "lark",
                "open-lark",
                "lark-openapi",
            ],
        );
        assert!(im.is_empty(), "unexpected IM SDKs: {im:?}");

        let h2_hits = resolved_c_sys_hits(&meta, &["h2"]);
        assert!(
            h2_hits.is_empty(),
            "workspace must not pull `h2` ({extra:?}): {h2_hits:?}"
        );

        let edges = local_edges(&meta);
        assert!(
            !is_reachable(&edges, "arbitrate-surfaces", "arbitrate-tui"),
            "arbitrate-surfaces must not reach arbitrate-tui"
        );
        assert!(
            !is_reachable(&edges, "arbitrate-tui", "arbitrate-surfaces"),
            "arbitrate-tui must not reach arbitrate-surfaces"
        );
    }
}

#[test]
fn synthetic_forbidden_external_optional_dep_and_preserve_order_are_detected() {
    let clean_meta = serde_json::json!({
        "workspace_members": ["core-id", "state-id"],
        "packages": [
            {"id": "core-id", "name": "arbitrate-core", "manifest_path": "/w/core/Cargo.toml", "dependencies": []},
            {"id": "state-id", "name": "arbitrate-state", "manifest_path": "/w/state/Cargo.toml", "dependencies": []},
            {"id": "sj-id", "name": "serde_json", "manifest_path": "/ext/sj/Cargo.toml", "dependencies": []}
        ],
        "resolve": {
            "nodes": [
                {"id": "core-id", "features": [], "deps": [{"pkg": "sj-id"}]},
                {"id": "state-id", "features": [], "deps": [{"pkg": "core-id"}]},
                {"id": "sj-id", "features": ["std"], "deps": []}
            ]
        }
    });
    assert!(
        check_forbidden_external(
            &resolved_external_closures(&clean_meta),
            &["arbitrate-core", "arbitrate-state"],
            FORBIDDEN_EXTERNAL_FOR_PURE_LAYERS,
        )
        .is_empty()
    );
    assert!(!serde_json_has_preserve_order(&clean_meta));

    // 反例：模拟通过非默认/可选 feature（`--all-features` 解析结果）在 state 引入间接 reqwest，并启用 preserve_order
    let meta = serde_json::json!({
        "workspace_members": ["core-id", "state-id"],
        "packages": [
            {"id": "core-id", "name": "arbitrate-core", "manifest_path": "/w/core/Cargo.toml", "dependencies": []},
            {"id": "state-id", "name": "arbitrate-state", "manifest_path": "/w/state/Cargo.toml",
             "dependencies": [{"name": "helper-crate", "optional": true}]},
            {"id": "mid-id", "name": "helper-crate", "manifest_path": "/ext/mid/Cargo.toml", "dependencies": []},
            {"id": "req-id", "name": "reqwest", "manifest_path": "/ext/req/Cargo.toml", "dependencies": []},
            {"id": "sj-id", "name": "serde_json", "manifest_path": "/ext/sj/Cargo.toml", "dependencies": []}
        ],
        "resolve": {
            "nodes": [
                {"id": "core-id", "features": [], "deps": [{"pkg": "sj-id"}]},
                {"id": "state-id", "features": ["opt-net"], "deps": [{"pkg": "core-id"}, {"pkg": "mid-id"}]},
                {"id": "mid-id", "features": [], "deps": [{"pkg": "req-id"}]},
                {"id": "req-id", "features": [], "deps": []},
                {"id": "sj-id", "features": ["std", "preserve_order"], "deps": []}
            ]
        }
    });
    let closures = resolved_external_closures(&meta);
    let hits = check_forbidden_external(
        &closures,
        &["arbitrate-core", "arbitrate-state"],
        FORBIDDEN_EXTERNAL_FOR_PURE_LAYERS,
    );
    assert_eq!(hits, vec![(s("arbitrate-state"), s("reqwest"))]);
    assert!(serde_json_has_preserve_order(&meta));
}

#[test]
fn synthetic_forbidden_workspace_c_sys_is_detected() {
    let meta = serde_json::json!({
        "workspace_members": ["tui-id"],
        "packages": [
            {"id": "tui-id", "name": "arbitrate-tui", "manifest_path": "/w/tui/Cargo.toml", "dependencies": []},
            {"id": "onig-id", "name": "onig_sys", "manifest_path": "/ext/onig/Cargo.toml", "dependencies": []},
            {"id": "x11-id", "name": "x11", "manifest_path": "/ext/x11/Cargo.toml", "dependencies": []}
        ],
        "resolve": {
            "nodes": [
                {"id": "tui-id", "features": [], "deps": [{"pkg": "onig-id"}, {"pkg": "x11-id"}]},
                {"id": "onig-id", "features": [], "deps": []},
                {"id": "x11-id", "features": [], "deps": []}
            ]
        }
    });
    assert_eq!(
        resolved_c_sys_hits(&meta, FORBIDDEN_WORKSPACE_C_SYS),
        vec![s("onig_sys"), s("x11")]
    );
}
