use arbitrate_core::paths::{
    Paths, PathsError, ROOT_DIR_NAME, canonical_project_root, home_from, normalize_canonical_path,
    project_hooks_toml, project_id, project_mcp_json,
};
use std::path::{Path, PathBuf};

#[test]
fn worktree_roots_are_project_scoped_and_lazy() {
    let base = std::env::temp_dir().join(format!("wt-paths-{}", std::process::id()));
    let project = base.join("one/项目 name");
    let a = Paths::from_root(base.join("A"));
    let b = Paths::from_root(base.join("B"));
    let dir = a.project_worktrees(&project);
    assert_eq!(dir, a.project_dir(&project).join("worktrees"));
    assert_ne!(dir, a.project_worktrees(&base.join("two/项目 name")));
    assert_ne!(dir, b.project_worktrees(&project));
    assert!(!base.exists());
}

#[test]
fn home_resolution_precedence() {
    // 非空 SEEK_HOME 原样胜出（不规范化）
    assert_eq!(
        home_from(Some("/custom/root"), Some(Path::new("/home/u"))).unwrap(),
        PathBuf::from("/custom/root")
    );
    // 空字符串视为未设置
    assert_eq!(
        home_from(Some(""), Some(Path::new("/home/u"))).unwrap(),
        PathBuf::from("/home/u").join(ROOT_DIR_NAME)
    );
    // 未设置 → OS home + .arbitrate
    assert_eq!(
        home_from(None, Some(Path::new("/home/u"))).unwrap(),
        PathBuf::from("/home/u/.arbitrate")
    );
    // OS home 不可得 → 错误
    assert_eq!(home_from(None, None), Err(PathsError::HomeUnavailable));
    assert_eq!(home_from(Some(""), None), Err(PathsError::HomeUnavailable));
}

#[test]
fn root_dir_name_is_arbitrate_not_seek() {
    assert_eq!(ROOT_DIR_NAME, ".arbitrate");
    let p = home_from(None, Some(Path::new("/h"))).unwrap();
    assert!(!p.to_string_lossy().contains(".seek"));
}

#[test]
fn subdirs_compose_under_root() {
    let root = Path::new("/tmp/fake-root");
    let p = Paths::from_root(root);
    let cases: &[(&str, PathBuf)] = &[
        ("sessions", p.sessions()),
        ("mcp.json", p.mcp_config()),
        ("cache", p.cache()),
        ("skills", p.user_skills()),
        ("skills/.stats.jsonl", p.user_skill_stats()),
        ("agents", p.user_agents()),
        ("projects", p.projects()),
        ("soul.md", p.soul()),
        ("cron", p.cron_dir()),
        ("cron/jobs.jsonl", p.cron_jobs()),
        ("cron/tick.lock", p.cron_tick_lock()),
        ("cron/runs", p.cron_runs()),
        ("cron/env", p.cron_env()),
        ("cron/triggers", p.cron_triggers()),
        ("serve", p.serve_dir()),
        ("keybindings.toml", p.user_keybindings()),
        ("hooks.toml", p.user_hooks_toml()),
        ("trusted-projects.json", p.trusted_projects_json()),
        ("hooks-audit.jsonl", p.hooks_audit_log()),
    ];
    for (rel, got) in cases {
        assert_eq!(got, &root.join(rel), "case {rel}");
    }
}

#[test]
fn project_id_known_answer() {
    // KAT：sha256 标准算法的显式期望值（shasum -a 256 独立计算，非实现自证）
    assert_eq!(
        project_id(Path::new("/abs/path/to/project")),
        "aa8f97f559fb5e1e"
    );
    assert_eq!(
        project_id(Path::new("/Users/whyiyhw/code/github/seek")),
        "c4a152f964a6e6ac"
    );
}

#[test]
fn project_id_shape_and_determinism() {
    let a = project_id(Path::new("/Users/x/projectA"));
    let b = project_id(Path::new("/Users/x/projectA"));
    assert_eq!(a, b);
    assert_eq!(a.len(), 16);
    assert!(
        a.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
    assert_ne!(a, project_id(Path::new("/Users/x/projectB")));
}

#[test]
fn project_id_alias_spellings_differ() {
    // 契约：逐字节哈希路径字符串，别名拼写 = 不同标识（无文件系统规范化）
    assert_eq!(project_id(Path::new("/tmp/seek-smoke")), "6f0fefdbf0b47414");
    assert_eq!(
        project_id(Path::new("/private/tmp/seek-smoke")),
        "dc20026e7e8b257d"
    );
    assert_ne!(
        project_id(Path::new("/tmp/seek-smoke")),
        project_id(Path::new("/private/tmp/seek-smoke"))
    );
}

#[test]
fn project_dirs_compose() {
    let root = Path::new("/tmp/fake-root");
    let p = Paths::from_root(root);
    let abs = Path::new("/abs/path/to/project");
    let id = project_id(abs);
    let dir = root.join("projects").join(&id);
    assert_eq!(p.project_dir(abs), dir);
    assert_eq!(p.project_plans(abs), dir.join("plans"));
    assert_eq!(p.project_assets(abs), dir.join("assets"));
    assert_eq!(p.subagents_index(abs), dir.join("subagents.jsonl"));
    assert_eq!(
        p.project_session_dir(abs, "sid123").unwrap(),
        dir.join("sessions").join("sid123")
    );
    assert_eq!(
        p.session_checkpoint_dir(abs, "sid123").unwrap(),
        p.project_session_dir(abs, "sid123").unwrap()
    );
    assert_eq!(
        p.subagent_session_dir(abs, "sid123", "sub456").unwrap(),
        dir.join("sessions")
            .join("sid123")
            .join("subagents")
            .join("sub456")
    );
}

#[test]
fn session_dirs_reject_empty_ids() {
    let p = Paths::from_root("/tmp/fake-root");
    let abs = Path::new("/abs");
    assert_eq!(
        p.project_session_dir(abs, ""),
        Err(PathsError::EmptySessionId)
    );
    assert_eq!(
        p.session_checkpoint_dir(abs, ""),
        Err(PathsError::EmptySessionId)
    );
    assert_eq!(
        p.subagent_session_dir(abs, "", "sub"),
        Err(PathsError::EmptySessionId)
    );
    assert_eq!(
        p.subagent_session_dir(abs, "sid", ""),
        Err(PathsError::EmptySubagentId)
    );
}

#[test]
fn project_hooks_toml_lives_inside_project() {
    assert_eq!(
        project_hooks_toml(Path::new("/abs/path/to/project")),
        PathBuf::from("/abs/path/to/project/.arbitrate/hooks.toml")
    );
}

#[test]
fn project_mcp_json_lives_under_dot_arbitrate() {
    let project = Path::new("/abs/path/to/project");
    assert_eq!(
        project_mcp_json(project),
        project.join(ROOT_DIR_NAME).join("mcp.json")
    );
    assert_eq!(
        project_hooks_toml(project).parent(),
        project_mcp_json(project).parent()
    );
}

#[test]
fn normalize_canonical_path_strips_only_win32_equivalent_verbatim_prefixes() {
    assert_eq!(
        normalize_canonical_path(Path::new(r"\\?\C:\Users\dev\repo")),
        PathBuf::from(r"C:\Users\dev\repo")
    );
    assert_eq!(
        normalize_canonical_path(Path::new(r"\\?\C:\")),
        PathBuf::from(r"C:\")
    );
    assert_eq!(
        normalize_canonical_path(Path::new(r"\\?\UNC\server\share\repo")),
        PathBuf::from(r"\\server\share\repo")
    );
    assert_eq!(
        normalize_canonical_path(Path::new("/private/tmp/repo")),
        PathBuf::from("/private/tmp/repo")
    );

    // 尾随点或空格的合法 NTFS 目录在普通 Win32 路径下会被截尾指向同名普通目录，必须保留 verbatim 前缀
    for preserved in [
        r"\\?\C:\Users\dev\repo.",
        r"\\?\C:\Users\dev\repo ",
        r"\\?\C:\Users\dev.\repo",
        r"\\?\C:\Users\dev \repo",
        r"\\?\UNC\server\share\repo.",
        r"\\?\UNC\server\share\repo ",
        // Win32 保留设备名（含上标数字 COM¹/²/³、LPT¹/²/³ 与词干尾随空格）在去前缀后会路由至 DOS 设备，必须保留 verbatim 前缀
        r"\\?\C:\Users\dev\NUL\repo",
        r"\\?\C:\Users\dev\com1.dir",
        r"\\?\C:\Users\dev\lpt9",
        "\\\\?\\C:\\Users\\dev\\COM\u{00B9}",
        "\\\\?\\C:\\Users\\dev\\lpt\u{00B2}.dir",
        "\\\\?\\C:\\Users\\dev\\COM\u{00B3}\\repo",
        r"\\?\C:\Users\dev\NUL .txt",
        // 非盘符/非 UNC 的卷 GUID 路径去前缀后会变成非法相对路径，必须保留
        r"\\?\Volume{12345678-1234-1234-1234-1234567890ab}\repo",
    ] {
        assert_eq!(
            normalize_canonical_path(Path::new(preserved)),
            PathBuf::from(preserved),
            "must preserve verbatim prefix for {preserved}"
        );
    }

    // 超长路径（>= 248 UTF-16 单元，逼近 Win32 MAX_PATH）保留 verbatim 前缀避免后续拼接失效
    let long_verbatim = format!(r"\\?\C:\{}", "a".repeat(250));
    assert_eq!(
        normalize_canonical_path(Path::new(&long_verbatim)),
        PathBuf::from(&long_verbatim)
    );
}

#[cfg(windows)]
#[test]
fn canonical_project_root_preserves_verbatim_for_trailing_dot_and_space_dirs() {
    use std::ffi::OsStr;

    struct CleanupVerbatim {
        base: PathBuf,
        verbatim_dirs: Vec<PathBuf>,
    }
    impl Drop for CleanupVerbatim {
        fn drop(&mut self) {
            for dir in &self.verbatim_dirs {
                let _ = std::fs::remove_dir_all(dir);
                let _ = std::fs::remove_dir(dir);
            }
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    let base = std::env::temp_dir().join(format!(
        "arbitrate-paths-win-verbatim-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&base).unwrap();
    let base_canonical = std::fs::canonicalize(&base).unwrap();
    let base_text = base_canonical.to_str().unwrap();
    assert!(
        base_text.starts_with(r"\\?\"),
        "expected canonicalized Windows path to have verbatim prefix, got {base_text}"
    );

    let normal_dir = base_canonical.join("repo");
    let dot_dir = PathBuf::from(format!(r"{base_text}\repo."));
    let space_dir = PathBuf::from(format!(r"{base_text}\repo "));
    let _guard = CleanupVerbatim {
        base: base.clone(),
        verbatim_dirs: vec![dot_dir.clone(), space_dir.clone()],
    };

    std::fs::create_dir_all(&normal_dir).unwrap();
    std::fs::create_dir_all(&dot_dir).unwrap();
    std::fs::create_dir_all(&space_dir).unwrap();

    let normal_mcp = project_mcp_json(&normal_dir);
    let dot_mcp = project_mcp_json(&dot_dir);
    let space_mcp = project_mcp_json(&space_dir);
    std::fs::create_dir_all(normal_mcp.parent().unwrap()).unwrap();
    std::fs::create_dir_all(dot_mcp.parent().unwrap()).unwrap();
    std::fs::create_dir_all(space_mcp.parent().unwrap()).unwrap();
    std::fs::write(&normal_mcp, b"normal").unwrap();
    std::fs::write(&dot_mcp, b"trailing-dot").unwrap();
    std::fs::write(&space_mcp, b"trailing-space").unwrap();

    let resolved_normal = canonical_project_root(&normal_dir).unwrap();
    let resolved_dot = canonical_project_root(&dot_dir).unwrap();
    let resolved_space = canonical_project_root(&space_dir).unwrap();

    // 普通安全目录可安全剥离 \\?\
    assert!(!resolved_normal.to_str().unwrap().starts_with(r"\\?\"));
    // 尾随点与尾随空格目录必须保留 \\?\，且读取各自 .arbitrate/mcp.json 不串目录
    assert!(resolved_dot.to_str().unwrap().starts_with(r"\\?\"));
    assert!(resolved_space.to_str().unwrap().starts_with(r"\\?\"));
    assert_eq!(resolved_dot.file_name(), Some(OsStr::new("repo.")));
    assert_eq!(resolved_space.file_name(), Some(OsStr::new("repo ")));

    assert_eq!(
        std::fs::read(project_mcp_json(&resolved_normal)).unwrap(),
        b"normal"
    );
    assert_eq!(
        std::fs::read(project_mcp_json(&resolved_dot)).unwrap(),
        b"trailing-dot"
    );
    assert_eq!(
        std::fs::read(project_mcp_json(&resolved_space)).unwrap(),
        b"trailing-space"
    );

    assert_ne!(project_id(&resolved_normal), project_id(&resolved_dot));
    assert_ne!(project_id(&resolved_normal), project_id(&resolved_space));
    assert_ne!(project_id(&resolved_dot), project_id(&resolved_space));
}

#[test]
fn canonical_project_root_resolves_real_directory_and_symlinks() {
    struct CleanupDir(PathBuf);
    impl Drop for CleanupDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let base =
        std::env::temp_dir().join(format!("arbitrate-paths-canonical-{}", std::process::id()));
    let _guard = CleanupDir(base.clone());
    let nested = base.join("a").join("b");
    std::fs::create_dir_all(&nested).unwrap();
    let dotdot = nested.join("..").join("b");
    let first = canonical_project_root(&nested).unwrap();
    let second = canonical_project_root(&dotdot).unwrap();
    assert_eq!(first, second);
    assert_eq!(project_id(&first), project_id(&second));

    #[cfg(unix)]
    {
        let link = base.join("alias-b");
        std::os::unix::fs::symlink(&nested, &link).unwrap();
        let resolved_link = canonical_project_root(&link).unwrap();
        assert_eq!(resolved_link, first);
        assert_eq!(project_id(&resolved_link), project_id(&first));
    }
}

#[test]
fn serve_paths_anchor_under_serve_dir_and_stay_lazy() {
    let base =
        std::env::temp_dir().join(format!("arbitrate-serve-paths-lazy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let custom_root = home_from(
        Some(base.to_str().expect("utf8 temp dir")),
        Some(Path::new("/ignored/home")),
    )
    .unwrap();
    let paths = Paths::from_root(custom_root.clone());

    assert_eq!(paths.serve_dir(), custom_root.join("serve"));
    assert_eq!(
        paths.serve_bindings(),
        custom_root.join("serve").join("bindings.json")
    );
    assert_eq!(
        paths.serve_web_token(),
        custom_root.join("serve").join("web.token")
    );
    assert_eq!(
        paths.serve_voice_usage(),
        custom_root.join("serve").join("voice-usage.jsonl")
    );
    assert_eq!(
        paths.serve_voice_dir(),
        custom_root.join("serve").join("voice")
    );
    assert!(!base.exists());
    assert!(!paths.serve_dir().to_string_lossy().contains(".seek"));
}
