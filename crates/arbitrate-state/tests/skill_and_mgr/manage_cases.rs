use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use arbitrate_state::skill::InstallRecord;
use arbitrate_state::skillmgr as mgr;
use arbitrate_state::skillmgr::{FetchError, SkillMgrError, TarballFetcher, UpdateOptions, update};

use super::TestDir;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const ARCHIVE_URL: &str = "https://example.test/skill.tgz";

fn skill_md(name: &str, description: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\nbody\n")
}

fn package(parent: &Path, dir: &str, name: &str, description: &str) -> PathBuf {
    let path = parent.join(dir);
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("SKILL.md"), skill_md(name, description)).unwrap();
    path
}

fn install_record(name: &str, source_type: &str, source: &str) -> InstallRecord {
    InstallRecord {
        schema_version: 1,
        name: name.to_owned(),
        source_type: source_type.to_owned(),
        source: source.to_owned(),
        subpath: None,
        resolved_commit: None,
        sha256: None,
        installed_at: 10,
        updated_at: 10,
    }
}

fn write_record(target: &Path, record: &InstallRecord) {
    fs::write(
        target.join(".install.json"),
        serde_json::to_vec(record).unwrap(),
    )
    .unwrap();
}

struct CountingFetch(AtomicU32);

impl TarballFetcher for CountingFetch {
    fn fetch(&self, _url: &str) -> Result<Vec<u8>, FetchError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Err(FetchError::new("unexpected fixture fetch"))
    }
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn visit(root: &Path, path: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        let rel = path.strip_prefix(root).unwrap().to_path_buf();
        if path.is_dir() {
            out.insert(rel, None);
            for entry in fs::read_dir(path).unwrap() {
                visit(root, &entry.unwrap().path(), out);
            }
        } else {
            out.insert(rel, Some(fs::read(path).unwrap()));
        }
    }
    let mut out = BTreeMap::new();
    visit(root, root, &mut out);
    out
}

#[test]
fn install_intent_rejects_invalid_raw_json_without_fetching_or_mutating() {
    let cases = [
        r#"{"schema_version":1,"schema_version":1,"name":"alpha","token":"TOKEN"}"#,
        r#"{"schema_version":1,"name":"alpha","name":"alpha","token":"TOKEN"}"#,
        r#"{"schema_version":1,"name":"alpha","token":"TOKEN","token":"TOKEN"}"#,
        r#"{"name":"alpha","token":"TOKEN"}"#,
        r#"{"schema_version":1,"token":"TOKEN"}"#,
        r#"{"schema_version":1,"name":"alpha"}"#,
        r#"{"schema_version":1,"name":"alpha","token":"TOKEN","extra":false}"#,
        r#"{"schema_version":"1","name":"alpha","token":"TOKEN"}"#,
        r#"{"schema_version":1,"name":null,"token":"TOKEN"}"#,
        r#"{"schema_version":1,"name":"alpha","token":null}"#,
        r#"{"schema_version":null,"name":"alpha","token":"TOKEN"}"#,
        r#"{"schema_version":1,"name":1,"token":"TOKEN"}"#,
        r#"{"schema_version":1,"name":"alpha","token":42}"#,
        r#"{"schema_version":2,"name":"alpha","token":"TOKEN"}"#,
        r#"{"schema_version":1,"name":"other","token":"TOKEN"}"#,
        r#"{"schema_version":1,"name":"../alpha","token":"TOKEN"}"#,
        r#"{"schema_version":1,"name":"","token":"TOKEN"}"#,
        r#"{"schema_version":1,"name":"alpha","token":"0123456789abcdef0123456789abcdeF"}"#,
        r#"{"schema_version":1,"name":"alpha","token":"0123456789abcdef0123456789abcde"}"#,
        r#"{"schema_version":1,"name":"alpha","token":"0123456789abcdef0123456789abcdef0"}"#,
        r#"{"schema_version":1,"name":"alpha","token":"../escape"}"#,
        r#"{"schema_version":1,"name":"alpha","token":"０123456789abcdef0123456789abcdef"}"#,
        r#"[1,"alpha","TOKEN"]"#,
        "null",
        "{",
        r#"{"schema_version":1,"name":"alpha","token":"TOKEN"} {}"#,
    ];

    for raw in cases {
        let dir = TestDir::new();
        let target = package(&dir.0, "alpha", "alpha", "live");
        write_record(&target, &install_record("alpha", "https", ARCHIVE_URL));
        package(&dir.0, &format!(".alpha.bak.{TOKEN}"), "alpha", "backup");
        package(
            &dir.0,
            &format!(".alpha.new.{TOKEN}"),
            "alpha",
            "unpublished",
        );
        fs::write(dir.0.join(".alpha.install.lock"), b"stable lock").unwrap();
        let intent = dir.0.join(".alpha.install-pending.json");
        fs::write(&intent, raw.replace("TOKEN", TOKEN)).unwrap();
        let canonical_intent = fs::canonicalize(&intent).unwrap();
        let before = snapshot(&dir.0);
        let fetcher = Arc::new(CountingFetch(AtomicU32::new(0)));
        let result = update(&UpdateOptions {
            name: "alpha".into(),
            user_dir: Some(dir.0.clone()),
            tarball_fetcher: Some(fetcher.clone()),
            git_fetcher: None,
            now: Some(20),
        });
        assert_eq!(snapshot(&dir.0), before, "changed state for {raw}");
        assert_eq!(fetcher.0.load(Ordering::Relaxed), 0, "fetched for {raw}");
        assert!(
            matches!(&result, Err(SkillMgrError::RecoveryRequired(path)) if fs::canonicalize(path).unwrap() == canonical_intent),
            "{raw}: {result:?}",
        );
    }
}

#[test]
fn update_preserves_conflicting_target_backup_and_unpublished_install_evidence() {
    let dir = TestDir::new();
    let target = package(&dir.0, "alpha", "alpha", "live");
    write_record(&target, &install_record("alpha", "https", ARCHIVE_URL));
    package(&dir.0, &format!(".alpha.bak.{TOKEN}"), "alpha", "backup");
    package(
        &dir.0,
        &format!(".alpha.new.{TOKEN}"),
        "alpha",
        "unpublished",
    );
    let intent = write_intent(&dir.0, "alpha");
    fs::write(dir.0.join(".alpha.install.lock"), b"stable lock").unwrap();
    let before = snapshot(&dir.0);
    let fetcher = Arc::new(CountingFetch(AtomicU32::new(0)));

    let result = update(&UpdateOptions {
        name: "alpha".into(),
        user_dir: Some(dir.0.clone()),
        tarball_fetcher: Some(fetcher.clone()),
        git_fetcher: None,
        now: Some(20),
    });

    assert!(
        matches!(&result, Err(SkillMgrError::RecoveryRequired(path)) if path == &intent),
        "{result:?}"
    );
    assert_eq!(snapshot(&dir.0), before);
    assert_eq!(fetcher.0.load(Ordering::Relaxed), 0);
}

fn update_options(dir: &Path, name: &str) -> UpdateOptions {
    UpdateOptions {
        name: name.into(),
        user_dir: Some(dir.to_owned()),
        tarball_fetcher: None,
        git_fetcher: None,
        now: Some(20),
    }
}

fn local_install(user_dir: &Path, source: &Path) -> mgr::InstallOptions {
    mgr::InstallOptions {
        stage: mgr::StageOptions {
            source: source.to_str().unwrap().into(),
            source_type: mgr::SourceType::Local,
            name: None,
            subpath: None,
            sha256: None,
            tarball_fetcher: None,
            git_fetcher: None,
        },
        project: false,
        project_dir: None,
        user_dir: Some(user_dir.to_owned()),
        force: false,
        now: Some(10),
        preserve_installed_at: None,
    }
}

fn uninstall_options<'a>(dir: &Path, name: &str) -> mgr::UninstallOptions<'a> {
    mgr::UninstallOptions {
        name: name.into(),
        user_dir: Some(dir.to_owned()),
        builtins: None,
    }
}

fn read_record(target: &Path) -> InstallRecord {
    arbitrate_state::skill::read_install_record_strict(&target.join(".install.json")).unwrap()
}

fn write_intent(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(format!(".{name}.install-pending.json"));
    let body = format!(r#"{{"schema_version":1,"name":"{name}","token":"{TOKEN}"}}"#);
    fs::write(&path, body).unwrap();
    path
}

fn assert_description(target: &Path, description: &str) {
    let data = fs::read_to_string(target.join("SKILL.md")).unwrap();
    assert!(
        data.contains(&format!("description: {description}\n")),
        "{data}"
    );
}

#[test]
fn invalid_names_and_missing_update_uninstall_parent_leave_disk_unchanged() {
    let dir = TestDir::new();
    let users = dir.0.join("missing");
    for name in ["", "UPPER", "../escape"] {
        assert!(matches!(
            mgr::resolve_install_target(name, false, None, Some(&users)),
            Err(SkillMgrError::InvalidName(_))
        ));
        assert!(matches!(
            update(&update_options(&users, name)),
            Err(SkillMgrError::InvalidName(_))
        ));
        assert!(matches!(
            mgr::uninstall(&uninstall_options(&users, name)),
            Err(SkillMgrError::InvalidName(_))
        ));
        let mut install = local_install(&users, &dir.0);
        install.stage.name = Some(name.into());
        assert!(matches!(
            mgr::install(&install),
            Err(SkillMgrError::InvalidName(_))
        ));
    }

    assert!(matches!(
        update(&update_options(&users, "alpha")),
        Err(SkillMgrError::NotFound(_))
    ));
    assert!(matches!(
        mgr::uninstall(&uninstall_options(&users, "alpha")),
        Err(SkillMgrError::NotFound(_))
    ));
    assert!(
        mgr::update_all(&mgr::UpdateAllOptions {
            user_dir: Some(users),
            tarball_fetcher: None,
            git_fetcher: None,
            now: None
        })
        .unwrap()
        .is_empty()
    );
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
}

#[test]
fn local_install_updates_absolute_source_and_preserves_install_time() {
    let dir = TestDir::new();
    let source = package(&dir.0, "source", "original", "version one");
    let users = dir.0.join("users");
    let mut options = local_install(&users, &source);
    options.stage.name = Some("override".into());

    let expected = mgr::resolve_install_target("override", false, None, Some(&users)).unwrap();
    assert_eq!(expected, users.join("override"));
    assert!(!users.exists());
    let installed = mgr::install(&options).unwrap();
    assert_eq!(installed.name, "override");
    assert_eq!(installed.source_type, mgr::SourceType::Local);
    assert_description(&installed.dir, "version one");
    let first = read_record(&installed.dir);
    assert_eq!(first.name, "override");
    assert!(Path::new(&first.source).is_absolute());
    assert_eq!(
        fs::canonicalize(&first.source).unwrap(),
        fs::canonicalize(&source).unwrap()
    );

    fs::write(source.join("SKILL.md"), skill_md("original", "version two")).unwrap();
    assert!(matches!(
        mgr::install(&options),
        Err(SkillMgrError::AlreadyExists(_))
    ));
    assert_description(&installed.dir, "version one");
    let refreshed = update(&update_options(&users, "override")).unwrap();
    assert_eq!(refreshed.path, Some(installed.dir.clone()));
    assert!(refreshed.error.is_none());
    assert_eq!((first.installed_at, first.updated_at), (10, 10));
    let second = read_record(&installed.dir);
    assert_eq!((second.installed_at, second.updated_at), (10, 20));
    assert_description(&installed.dir, "version two");

    options.force = true;
    fs::write(source.join("SKILL.md"), skill_md("original", "forced")).unwrap();
    mgr::install(&options).unwrap();
    assert_description(&installed.dir, "forced");
}

#[test]
fn local_install_rejects_incomplete_sources_and_project_omits_sidecar() {
    let dir = TestDir::new();
    let empty = dir.0.join("empty");
    fs::create_dir(&empty).unwrap();
    let source = package(&dir.0, "source", "alpha", "project copy");
    let users = dir.0.join("unused");
    for source in [dir.0.join("absent"), empty, source.join("SKILL.md")] {
        assert!(mgr::install(&local_install(&users, &source)).is_err());
        assert!(!users.exists());
    }

    let project = dir.0.join("project");
    fs::create_dir(&project).unwrap();
    let target = mgr::resolve_install_target("alpha", true, Some(&project), Some(&users)).unwrap();
    assert_eq!(target, project.join(".arbitrate/skills/alpha"));
    let mut opts = local_install(&users, &source);
    opts.project = true;
    opts.project_dir = Some(project);
    let res = mgr::install(&opts).unwrap();
    assert_eq!(
        fs::canonicalize(&target).unwrap(),
        fs::canonicalize(&res.dir).unwrap()
    );
    assert_description(&res.dir, "project copy");
    assert!(!res.dir.join(".install.json").exists());
    assert!(!users.exists());
}

#[cfg(unix)]
#[test]
fn local_install_only_replaces_a_dangling_target_when_forced() {
    use std::os::unix::fs::symlink;

    let dir = TestDir::new();
    let source = package(&dir.0, "source", "alpha", "fresh package");
    let users = dir.0.join("users");
    fs::create_dir(&users).unwrap();
    let target = users.join("alpha");
    let absent = dir.0.join("outside");
    symlink(&absent, &target).unwrap();

    let mut options = local_install(&users, &source);
    assert!(matches!(
        mgr::install(&options),
        Err(SkillMgrError::AlreadyExists(path)) if path == target
    ));
    assert_eq!(fs::read_link(&target).unwrap(), absent);
    options.force = true;
    assert_eq!(mgr::install(&options).unwrap().dir, target);
    assert_description(&target, "fresh package");
    assert!(!absent.exists());
}

#[test]
fn update_rejects_sidecar_name_mismatch_before_fetch_and_keeps_both_skills() {
    let dir = TestDir::new();
    let target = package(&dir.0, "alpha", "alpha", "live");
    let other = package(&dir.0, "beta", "beta", "other skill");
    write_record(&target, &install_record("beta", "https", ARCHIVE_URL));
    write_record(&other, &install_record("beta", "https", ARCHIVE_URL));
    let target_before = snapshot(&target);
    let other_before = snapshot(&other);
    let fetcher = Arc::new(CountingFetch(AtomicU32::new(0)));
    let mut options = update_options(&dir.0, "alpha");
    options.tarball_fetcher = Some(fetcher.clone());

    assert!(matches!(
        update(&options),
        Err(SkillMgrError::InvalidSidecar { .. })
    ));
    assert_eq!(fetcher.0.load(Ordering::Relaxed), 0);
    assert_eq!(snapshot(&target), target_before);
    assert_eq!(snapshot(&other), other_before);
}

#[test]
fn update_without_sidecar_refuses_and_uninstall_supports_package_file_and_builtin() {
    let dir = TestDir::new();
    let package = package(&dir.0, "manual", "manual", "untouched");
    let single = dir.0.join("single.md");
    fs::write(&single, skill_md("single", "single file")).unwrap();
    let builtins = arbitrate_state::skill::load_builtins();
    let builtin = &builtins.list()[0].name;
    let builtin_copy = dir.0.join(format!("{builtin}.md"));
    fs::write(&builtin_copy, skill_md(builtin, "copy")).unwrap();

    assert!(matches!(
        update(&update_options(&dir.0, "manual")),
        Err(SkillMgrError::MissingSidecar(_))
    ));
    assert!(matches!(
        update(&update_options(&dir.0, "missing")),
        Err(SkillMgrError::NotFound(_))
    ));
    assert!(matches!(
        mgr::uninstall(&uninstall_options(&dir.0, builtin)),
        Err(SkillMgrError::BuiltinProtected(_))
    ));
    let mut explicit = uninstall_options(&dir.0, builtin);
    explicit.builtins = Some(&builtins);
    assert!(matches!(
        mgr::uninstall(&explicit),
        Err(SkillMgrError::BuiltinProtected(_))
    ));
    assert!(builtin_copy.is_file());

    for (name, path) in [("manual", package), ("single", single)] {
        let original = fs::canonicalize(&path).unwrap();
        let removed = mgr::uninstall(&uninstall_options(&dir.0, name)).unwrap();
        assert_eq!(removed.name, name);
        assert_eq!(removed.path.file_name(), original.file_name());
        assert!(!path.exists());
        assert!(matches!(
            mgr::uninstall(&uninstall_options(&dir.0, name)),
            Err(SkillMgrError::NotFound(_))
        ));
    }
}

#[cfg(unix)]
#[test]
fn uninstall_removes_live_and_dangling_aliases_without_touching_targets() {
    use std::os::unix::fs::symlink;

    let dir = TestDir::new();
    let outside = package(&dir.0, "outside", "outside", "keep me");
    let users = dir.0.join("users");
    fs::create_dir(&users).unwrap();
    symlink(&outside, users.join("link")).unwrap();
    symlink(dir.0.join("absent"), users.join("dangling.md")).unwrap();
    let before = snapshot(&outside);

    for (name, target) in [("link", "link"), ("dangling", "dangling.md")] {
        assert_eq!(
            mgr::uninstall(&uninstall_options(&users, name))
                .unwrap()
                .path
                .file_name()
                .unwrap(),
            target
        );
        assert!(fs::symlink_metadata(users.join(target)).is_err());
    }
    assert_eq!(snapshot(&outside), before);
}

#[test]
fn uninstall_recovers_backup_before_removing_skill() {
    let dir = TestDir::new();
    let backup = package(&dir.0, &format!(".alpha.bak.{TOKEN}"), "alpha", "old");
    let unpublished = package(&dir.0, &format!(".alpha.new.{TOKEN}"), "alpha", "new");
    let intent = write_intent(&dir.0, "alpha");

    let removed = mgr::uninstall(&uninstall_options(&dir.0, "alpha")).unwrap();
    assert_eq!(removed.path.file_name().unwrap(), "alpha");
    for path in [backup, unpublished, intent, removed.path] {
        assert!(!path.exists(), "{}", path.display());
    }
}

#[test]
fn update_all_recovers_backup_and_pending_names_and_keeps_going_after_failures() {
    let dir = TestDir::new();
    let users = dir.0.join("users");
    fs::create_dir(&users).unwrap();
    let source = package(&dir.0, "source", "original", "refetched");
    let manual = package(&users, "manual", "manual", "untouched");
    let broken = package(&users, "broken", "broken", "old");
    write_record(
        &broken,
        &install_record(
            "broken",
            "local",
            dir.0.join("missing-source").to_str().unwrap(),
        ),
    );

    let backup = package(&users, &format!(".alpha.bak.{TOKEN}"), "alpha", "backed up");
    let unpublished = package(
        &users,
        &format!(".alpha.new.{TOKEN}"),
        "alpha",
        "unpublished",
    );
    write_record(
        &backup,
        &install_record("alpha", "local", source.to_str().unwrap()),
    );
    let intent = write_intent(&users, "alpha");

    let bad_intent = users.join(".bad.install-pending.json");
    fs::write(&bad_intent, b"{").unwrap();
    fs::write(users.join(".Not-a-skill.install-pending.json"), b"{").unwrap();
    let healthy = package(&users, "zeta", "zeta", "old healthy");
    write_record(
        &healthy,
        &install_record("zeta", "local", source.to_str().unwrap()),
    );
    // Both a target directory and an intent candidate for zeta still produce one result.
    let healthy_intent = write_intent(&users, "zeta");

    let results = mgr::update_all(&mgr::UpdateAllOptions {
        user_dir: Some(users.clone()),
        tarball_fetcher: None,
        git_fetcher: None,
        now: Some(20),
    })
    .unwrap();
    let names: Vec<_> = results.iter().map(|result| result.name.as_str()).collect();
    assert_eq!(names, ["alpha", "bad", "broken", "zeta"]);
    assert!(results[0].error.is_none());
    assert!(matches!(
        results[1].error,
        Some(SkillMgrError::RecoveryRequired(_))
    ));
    assert!(results[2].error.is_some());
    assert!(results[3].error.is_none());
    assert_description(&users.join("alpha"), "refetched");
    assert_description(&healthy, "refetched");
    assert_description(&broken, "old");
    assert_description(&manual, "untouched");
    assert_eq!(fs::read(&bad_intent).unwrap(), b"{");
    for path in [backup, unpublished, intent, healthy_intent] {
        assert!(!path.exists());
    }
}

const GIT_URL: &str = "https://example.test/skills.git#release";

struct GitRelease {
    description: &'static str,
    commit: &'static str,
}

impl mgr::GitFetcher for GitRelease {
    fn fetch_repo(
        &self,
        request: &mgr::GitFetchRequest,
    ) -> Result<mgr::GitFetchResult, FetchError> {
        assert_eq!(request.url, GIT_URL);
        package(&request.dest_dir, "pkg", "upstream", self.description);
        Ok(mgr::GitFetchResult {
            checkout_dir: request.dest_dir.clone(),
            resolved_commit: self.commit.to_owned(),
        })
    }
}

#[test]
fn git_update_refetches_subpath_and_preserves_ref_name_and_install_time() {
    let dir = TestDir::new();
    let users = dir.0.join("users");
    let mut options = local_install(&users, &dir.0);
    options.stage = mgr::StageOptions {
        source: GIT_URL.to_owned(),
        source_type: mgr::SourceType::Auto,
        name: Some("selected".into()),
        subpath: Some("pkg".into()),
        sha256: None,
        tarball_fetcher: None,
        git_fetcher: Some(Arc::new(GitRelease {
            description: "release one",
            commit: "0123456789abcdef0123456789abcdef01234567",
        })),
    };
    let installed = mgr::install(&options).unwrap();
    assert_description(&installed.dir, "release one");
    let first = read_record(&installed.dir);
    assert_eq!(first.source, GIT_URL);
    assert_eq!(first.subpath.as_deref(), Some("pkg"));
    assert_eq!(
        first.resolved_commit.as_deref(),
        Some("0123456789abcdef0123456789abcdef01234567")
    );

    let mut options = update_options(&users, "selected");
    options.git_fetcher = Some(Arc::new(GitRelease {
        description: "release two",
        commit: "abcdef0123456789abcdef0123456789abcdef01",
    }));
    let updated = update(&options).unwrap();
    assert_eq!(updated.name, "selected");
    assert_eq!(updated.path.as_deref(), Some(installed.dir.as_path()));
    assert_description(&installed.dir, "release two");
    let second = read_record(&installed.dir);
    assert_eq!(second.source, GIT_URL);
    assert_eq!(second.subpath.as_deref(), Some("pkg"));
    assert_eq!(second.name, "selected");
    assert_eq!(
        second.resolved_commit.as_deref(),
        Some("abcdef0123456789abcdef0123456789abcdef01")
    );
    assert_eq!((second.installed_at, second.updated_at), (10, 20));
    assert!(!users.join("upstream").exists());
}

fn archive(description: &str) -> Vec<u8> {
    use flate2::{Compression, write::GzEncoder};

    let data = skill_md("alpha", description);
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o644);
    header.set_size(data.len() as u64);
    let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    archive
        .append_data(&mut header, "SKILL.md", data.as_bytes())
        .unwrap();
    archive.into_inner().unwrap().finish().unwrap()
}

struct ArchiveRelease(&'static str);

impl TarballFetcher for ArchiveRelease {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        assert_eq!(url, ARCHIVE_URL);
        Ok(archive(self.0))
    }
}

#[test]
fn https_update_refetches_an_unpinned_archive_and_enforces_a_fixed_hash() {
    use sha2::{Digest, Sha256};

    let root = TestDir::new();
    let digest = format!("{:x}", Sha256::digest(archive("first")));
    for (dirname, pin) in [("unpinned", None), ("pinned", Some(digest.clone()))] {
        let users = root.0.join(dirname);
        let mut options = local_install(&users, &root.0);
        options.stage = mgr::StageOptions {
            source: ARCHIVE_URL.to_owned(),
            source_type: mgr::SourceType::Https,
            name: None,
            subpath: None,
            sha256: pin.clone(),
            tarball_fetcher: Some(Arc::new(ArchiveRelease("first"))),
            git_fetcher: None,
        };
        let installed = mgr::install(&options).unwrap();
        let first = read_record(&installed.dir);
        assert_eq!(first.sha256, pin);
        assert_eq!(first.source, ARCHIVE_URL);
        let before = snapshot(&installed.dir);

        let mut options = update_options(&users, "alpha");
        options.tarball_fetcher = Some(Arc::new(ArchiveRelease("second")));
        let result = update(&options);
        if pin.is_some() {
            assert!(matches!(
                result,
                Err(SkillMgrError::ChecksumMismatch { .. })
            ));
            assert_eq!(snapshot(&installed.dir), before);
            options.tarball_fetcher = Some(Arc::new(ArchiveRelease("first")));
            assert!(update(&options).unwrap().error.is_none());
            assert_description(&installed.dir, "first");
        } else {
            assert!(result.unwrap().error.is_none());
            assert_description(&installed.dir, "second");
        }
        let after = read_record(&installed.dir);
        assert_eq!(after.sha256, pin);
        assert_eq!((after.installed_at, after.updated_at), (10, 20));
    }
}

#[cfg(unix)]
#[test]
fn update_rejects_an_install_record_that_is_a_symbolic_link() {
    use std::os::unix::fs::symlink;

    let dir = TestDir::new();
    let target = package(&dir.0, "alpha", "alpha", "live");
    let outside = package(&dir.0, "outside", "outside", "untouched");
    write_record(&outside, &install_record("alpha", "https", ARCHIVE_URL));
    let sidecar = target.join(".install.json");
    symlink(outside.join(".install.json"), &sidecar).unwrap();
    let before = snapshot(&outside);
    let fetcher = Arc::new(CountingFetch(AtomicU32::new(0)));
    let mut options = update_options(&dir.0, "alpha");
    options.tarball_fetcher = Some(fetcher.clone());

    assert!(matches!(
        update(&options),
        Err(SkillMgrError::InvalidSidecar { .. })
    ));
    assert_eq!(fetcher.0.load(Ordering::Relaxed), 0);
    assert!(fs::symlink_metadata(sidecar).unwrap().is_symlink());
    assert_description(&target, "live");
    assert_eq!(snapshot(&outside), before);
}

const MANAGE_CHILD_ROOT: &str = "ARBITRATE_SKILLMGR_TEST_CHILD_ROOT";
const MANAGE_CHILD_ACTION: &str = "ARBITRATE_SKILLMGR_TEST_CHILD_ACTION";

struct Child(std::process::Child);

impl Child {
    fn spawn(root: &Path, action: &str) -> Self {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "manage_cases::manage_child_operation",
                "--nocapture",
            ])
            .env(MANAGE_CHILD_ROOT, root)
            .env(MANAGE_CHILD_ACTION, action)
            .spawn()
            .unwrap();
        Self(child)
    }

    fn assert_success(&mut self) {
        wait_for(|| {
            if let Some(status) = self.0.try_wait().unwrap() {
                assert!(status.success(), "child failed with {status}");
                true
            } else {
                false
            }
        });
    }

    fn wait_for_marker(&mut self, marker: &Path) {
        wait_for(|| {
            assert!(
                self.0.try_wait().unwrap().is_none(),
                "child exited before {}",
                marker.display()
            );
            marker.exists()
        });
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if self.0.try_wait().is_ok_and(|status| status.is_none()) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn wait_for(mut condition: impl FnMut() -> bool) {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "skill manager subprocess timed out"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct GatedRelease(PathBuf);

impl TarballFetcher for GatedRelease {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        fs::write(self.0.join("fetching"), b"").unwrap();
        wait_for(|| self.0.join("release").exists());
        ArchiveRelease("first refresh").fetch(url)
    }
}

#[test]
fn manage_child_operation() {
    let Some(root) = std::env::var_os(MANAGE_CHILD_ROOT).map(PathBuf::from) else {
        return;
    };
    let action = std::env::var(MANAGE_CHILD_ACTION).unwrap();
    let users = if cfg!(unix) && action != "gated-update" {
        root.join("alias")
    } else {
        root.join("users")
    };
    if action != "gated-update" {
        fs::write(root.join("attempting"), b"").unwrap();
    }
    match action.as_str() {
        "gated-update" => {
            let mut opts = update_options(&users, "alpha");
            opts.tarball_fetcher = Some(Arc::new(GatedRelease(root)));
            update(&opts).unwrap();
        }
        "update" => {
            let mut opts = update_options(&users, "alpha");
            opts.tarball_fetcher = Some(Arc::new(ArchiveRelease("second refresh")));
            opts.now = Some(30);
            update(&opts).unwrap();
        }
        "install" => {
            let mut opts = local_install(&users, &root.join("source"));
            opts.force = true;
            mgr::install(&opts).unwrap();
        }
        "uninstall" => {
            mgr::uninstall(&uninstall_options(&users, "alpha")).unwrap();
        }
        _ => panic!("unrecognized child action {action}"),
    }
}

#[test]
fn same_target_install_update_and_uninstall_serialize_across_processes() {
    use std::fs::{OpenOptions, TryLockError};
    use std::time::{Duration, Instant};

    for (action, final_description) in [
        ("install", Some("forced install")),
        ("update", Some("second refresh")),
        ("uninstall", None),
    ] {
        let root = TestDir::new();
        let users = root.0.join("users");
        let target = package(&users, "alpha", "alpha", "original");
        write_record(&target, &install_record("alpha", "https", ARCHIVE_URL));
        package(&root.0, "source", "alpha", "forced install");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&users, root.0.join("alias")).unwrap();

        let mut updater = Child::spawn(&root.0, "gated-update");
        updater.wait_for_marker(&root.0.join("fetching"));
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(users.join(".alpha.install.lock"))
            .unwrap();
        assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock)));
        drop(lock);

        let mut contender = Child::spawn(&root.0, action);
        contender.wait_for_marker(&root.0.join("attempting"));
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            assert!(contender.0.try_wait().unwrap().is_none(), "early {action}");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_description(&target, "original");
        fs::write(root.0.join("release"), b"").unwrap();
        updater.assert_success();
        contender.assert_success();
        if let Some(description) = final_description {
            assert_description(&target, description);
        } else {
            assert!(!target.exists());
        }
        assert!(users.join(".alpha.install.lock").is_file());
    }
}

#[test]
fn fresh_https_install_with_sha256_mismatch_leaves_target_parent_untouched() {
    let dir = TestDir::new();
    let users = dir.0.join("fresh-users");
    let mut options = local_install(&users, &dir.0);
    options.stage = mgr::StageOptions {
        source: ARCHIVE_URL.to_owned(),
        source_type: mgr::SourceType::Https,
        name: None,
        subpath: None,
        sha256: Some("0".repeat(64)),
        tarball_fetcher: Some(Arc::new(ArchiveRelease("first"))),
        git_fetcher: None,
    };

    let result = mgr::install(&options);
    assert!(matches!(
        result,
        Err(SkillMgrError::ChecksumMismatch { .. })
    ));
    assert!(!users.exists());
}
