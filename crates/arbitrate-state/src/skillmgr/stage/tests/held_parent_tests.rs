use super::*;
use crate::skillmgr::prepare_install_target;

struct ParentSwap {
    _fixture: Fixture,
    source: PathBuf,
    parent: PathBuf,
    moved: PathBuf,
}

impl ParentSwap {
    fn new() -> Self {
        let fixture = Fixture::new();
        let source = fixture.0.join("source");
        package(&source, "new");
        let parent = fixture.0.join("skills");
        let moved = fixture.0.join("skills-moved");
        package(&parent.join("alpha"), "old");
        fs::write(
            parent.join("alpha").join(INSTALL_SIDECAR_NAME),
            b"original sidecar",
        )
        .unwrap();
        Self {
            _fixture: fixture,
            source,
            parent,
            moved,
        }
    }

    fn replace(&self) -> io::Result<()> {
        fs::rename(&self.parent, &self.moved)?;
        fs::create_dir(&self.parent)?;
        fs::write(self.parent.join("unrelated"), b"replacement contents")
    }

    fn assert_replacement_intact(&self) {
        assert_eq!(fs::read_dir(&self.parent).unwrap().count(), 1);
        assert_eq!(
            fs::read(self.parent.join("unrelated")).unwrap(),
            b"replacement contents"
        );
    }

    fn assert_transaction_clean(&self) {
        let entries: Vec<_> = fs::read_dir(&self.moved)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 2, "{entries:?}");
        assert!(self.moved.join("alpha").is_dir());
        assert!(self.moved.join(".alpha.install.lock").is_file());
        self.assert_replacement_intact();
    }

    fn pending(&self) -> InstallIntent {
        let path = self.moved.join(".alpha.install-pending.json");
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }
}

#[test]
fn rollback_and_recovery_use_the_locked_parent_after_its_path_is_replaced() {
    for fail_rollback in [false, true] {
        let fixture = ParentSwap::new();
        let target = fixture.parent.join("alpha");
        let old = fs::read(target.join("SKILL.md")).unwrap();
        let store = StageStore::new();
        let preview = stage_local_package(&store, &fixture.source);
        let staged = package_dir(&store, &preview.stage_id);
        let opts = CommitOptions {
            force: true,
            ..CommitOptions::default()
        };
        let binding = prepare_install_target("alpha", false, &fixture.parent).unwrap();
        let lock = TargetLock::lock_prepared(&binding, "alpha", true).unwrap();
        let result = store.commit_using(&preview.stage_id, &opts, &lock, |step| {
            if step == PublishStep::Publish {
                assert!(staged.is_dir());
                return Err(io::Error::other("injected publish failure"));
            }
            if step == PublishStep::Rollback {
                fixture.replace()?;
                if fail_rollback {
                    return Err(io::Error::other("injected rollback failure"));
                }
            }
            Ok(())
        });

        if fail_rollback {
            assert!(matches!(result, Err(SkillMgrError::PublishRollback { .. })));
            let pending = fixture.pending();
            let backup = fixture.moved.join(format!(".alpha.bak.{}", pending.token));
            assert_eq!(fs::read(backup.join("SKILL.md")).unwrap(), old);
            assert!(!fixture.moved.join("alpha").exists());
            fixture.assert_replacement_intact();
            lock.recover().unwrap();
        } else {
            assert!(matches!(result, Err(SkillMgrError::Io { .. })));
        }
        fixture.assert_transaction_clean();
        assert_eq!(fs::read(fixture.moved.join("alpha/SKILL.md")).unwrap(), old);
        assert_eq!(
            fs::read(fixture.moved.join("alpha").join(INSTALL_SIDECAR_NAME)).unwrap(),
            b"original sidecar"
        );
        assert_eq!(store.peek(&preview.stage_id).unwrap(), preview);
        assert!(staged.is_dir());
    }
}

#[test]
fn published_cleanup_and_recovery_use_the_locked_parent_after_its_path_is_replaced() {
    for fail_cleanup in [false, true] {
        let fixture = ParentSwap::new();
        let old = fs::read(fixture.parent.join("alpha/SKILL.md")).unwrap();
        let new = fs::read(fixture.source.join("SKILL.md")).unwrap();
        let store = StageStore::new();
        let preview = stage_local_package(&store, &fixture.source);
        let staged = package_dir(&store, &preview.stage_id);
        let opts = CommitOptions {
            force: true,
            ..CommitOptions::default()
        };
        let binding = prepare_install_target("alpha", false, &fixture.parent).unwrap();
        let lock = TargetLock::lock_prepared(&binding, "alpha", true).unwrap();
        let result = store
            .commit_using(&preview.stage_id, &opts, &lock, |step| {
                if step == PublishStep::Publish {
                    assert!(staged.is_dir());
                    assert!(store.peek(&preview.stage_id).is_ok());
                }
                if step == PublishStep::CleanBackup {
                    assert!(matches!(
                        store.peek(&preview.stage_id),
                        Err(SkillMgrError::UnknownStageId(_))
                    ));
                    assert!(!staged.exists());
                    fixture.replace()?;
                    if fail_cleanup {
                        return Err(io::Error::other("injected cleanup failure"));
                    }
                }
                Ok(())
            })
            .unwrap();

        assert_eq!(result.warnings.len(), usize::from(fail_cleanup));
        if fail_cleanup {
            let pending = fixture.pending();
            let backup = fixture.moved.join(format!(".alpha.bak.{}", pending.token));
            assert_eq!(fs::read(backup.join("SKILL.md")).unwrap(), old);
            fixture.assert_replacement_intact();
            lock.recover().unwrap();
        }
        fixture.assert_transaction_clean();
        assert_eq!(fs::read(fixture.moved.join("alpha/SKILL.md")).unwrap(), new);
    }
}
