use super::*;
use arbitrate_tools::cancel::CancelSource;
use std::io::Write;

#[test]
fn commits_at_target_and_cleans_candidate() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("renamed.exe");
    fs::write(&target, b"original").unwrap();
    let mut candidate = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    candidate.write_all(b"replacement").unwrap();
    let candidate_path = candidate.path().to_owned();
    let (_, cancel) = CancelSource::new();
    install(candidate, &target, &cancel).unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"replacement");
    assert!(!candidate_path.exists());
    #[cfg(windows)]
    assert_eq!(
        fs::read(dir.path().join("renamed.exe.old")).unwrap(),
        b"original"
    );
}

#[test]
fn cancellation_keeps_target_and_backup() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("renamed.exe");
    let backup = dir.path().join("renamed.exe.old");
    fs::write(&target, b"original").unwrap();
    fs::write(&backup, b"older").unwrap();
    let candidate = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    let candidate_path = candidate.path().to_owned();
    let (source, cancel) = CancelSource::new();
    source.cancel();
    assert_eq!(
        install(candidate, &target, &cancel),
        Err(UpgradeError::Cancelled)
    );
    assert_eq!(fs::read(target).unwrap(), b"original");
    assert_eq!(fs::read(backup).unwrap(), b"older");
    assert!(!candidate_path.exists());
}

#[cfg(unix)]
#[test]
fn resolves_symlink_to_install_target() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("binary");
    let alias = dir.path().join("alias");
    fs::write(&target, b"original").unwrap();
    std::os::unix::fs::symlink("binary", &alias).unwrap();
    assert_eq!(
        canonical_or_original(alias.clone()),
        target.canonicalize().unwrap()
    );
    fs::remove_file(target).unwrap();
    assert_eq!(canonical_or_original(alias.clone()), alias);
}

#[test]
fn windows_rename_failure_preserves_recoverable_original() {
    for (failure, rollback_fails) in [(1, false), (2, false), (2, true)] {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("renamed.exe");
        let backup = dir.path().join("renamed.exe.old");
        let candidate = dir.path().join("candidate");
        fs::write(&target, b"original").unwrap();
        fs::write(&backup, b"stale").unwrap();
        fs::write(&candidate, b"replacement").unwrap();
        let mut count = 0;
        let err = replace_with_backup(
            &candidate,
            &target,
            |from, to| {
                count += 1;
                if count == failure {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "rename denied",
                    ));
                }
                if count == 3 && rollback_fails {
                    return Err(io::Error::other("rollback failed"));
                }
                fs::rename(from, to)
            },
            |path| fs::remove_file(path),
        )
        .unwrap_err();
        assert!(matches!(err, UpgradeError::PermissionDenied(_)));
        assert_eq!(fs::read(&candidate).unwrap(), b"replacement");
        if rollback_fails {
            assert!(!target.exists());
            assert_eq!(fs::read(&backup).unwrap(), b"original");
            let error = err.to_string();
            assert!(error.contains("rename denied"));
            assert!(error.contains("rollback failed"));
            assert!(error.contains(&*backup.to_string_lossy()));
        } else {
            assert_eq!(fs::read(&target).unwrap(), b"original");
            assert!(!backup.exists());
        }
    }
}

#[test]
fn windows_preserves_backup_on_cleanup_failure_or_missing_target() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("renamed.exe");
    let backup = dir.path().join("renamed.exe.old");
    let candidate = dir.path().join("candidate");
    fs::write(&target, b"original").unwrap();
    fs::write(&backup, b"backup").unwrap();
    fs::write(&candidate, b"replacement").unwrap();

    let error = replace_with_backup(
        &candidate,
        &target,
        |_, _| panic!("rename must wait for cleanup"),
        |_| Err(io::Error::other("cleanup interrupted")),
    )
    .unwrap_err();
    assert!(
        matches!(error, UpgradeError::Other(ref detail) if detail.contains("cleanup interrupted"))
    );
    assert_eq!(fs::read(&target).unwrap(), b"original");
    assert_eq!(fs::read(&backup).unwrap(), b"backup");

    fs::remove_file(&target).unwrap();
    let error = replace_with_backup(
        &candidate,
        &target,
        |_, _| panic!("no original to rename"),
        |path| fs::remove_file(path),
    )
    .unwrap_err();
    assert!(matches!(error, UpgradeError::Other(_)));
    assert_eq!(fs::read(&backup).unwrap(), b"backup");
    assert_eq!(fs::read(&candidate).unwrap(), b"replacement");
}

#[test]
fn backup_cleanup_only_removes_the_exact_sibling() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("renamed.exe");
    let other = dir.path().join("arbitrate.exe.old");
    let backup = dir.path().join("renamed.exe.old");
    fs::write(&target, b"current").unwrap();
    fs::write(&other, b"other").unwrap();
    fs::write(&backup, b"old").unwrap();
    remove_backup_if_target_exists(&target, &backup_path(&target), |path| fs::remove_file(path))
        .unwrap();
    assert!(!backup.exists());
    assert_eq!(fs::read(&other).unwrap(), b"other");
    assert_eq!(fs::read(&target).unwrap(), b"current");
}
