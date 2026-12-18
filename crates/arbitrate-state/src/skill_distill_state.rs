//! Per-project cadence state for automatic skill distillation.

use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::fs_atomic::atomic_write_bytes;

const FILE_NAME: &str = "skill-distill-state.json";
const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDistillState {
    pub schema_version: u32,
    pub last_distill_at: i64,
    pub sessions_since_distill: u32,
}

impl Default for SkillDistillState {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            last_distill_at: 0,
            sessions_since_distill: 0,
        }
    }
}

impl SkillDistillState {
    pub fn load(project_dir: &Path) -> io::Result<Self> {
        let path = project_dir.join(FILE_NAME);
        let mut options = fs::OpenOptions::new();
        options.read(true);
        // Opening a FIFO must not block the foreground session before we
        // can check the type of the opened handle.
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(crate::assets::FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let file = match options.open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(at_path(&path, error)),
        };
        let state = Self::read_state(file).map_err(|error| at_path(&path, error))?;
        state.validate(&path)?;
        Ok(state)
    }

    fn read_state(file: fs::File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        let regular = metadata.is_file();
        #[cfg(windows)]
        let regular = {
            use std::os::windows::fs::MetadataExt;
            crate::assets::windows_metadata_is_non_reparse_regular_file(
                regular,
                metadata.file_attributes(),
            )
        };
        if !regular {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected a regular file",
            ));
        }
        let mut reader = BufReader::new(file);
        // Serde's derived struct parser also accepts positional arrays.
        loop {
            let buffer = reader.fill_buf()?;
            match buffer
                .iter()
                .find(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
            {
                Some(b'{') => break,
                None if !buffer.is_empty() => {
                    let len = buffer.len();
                    reader.consume(len);
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "expected a JSON object",
                    ));
                }
            }
        }
        serde_json::from_reader(reader)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    pub fn save(&self, project_dir: &Path) -> io::Result<()> {
        let path = project_dir.join(FILE_NAME);
        self.validate(&path)?;
        let mut bytes = serde_json::to_vec_pretty(self)
            .map_err(|error| at_path(&path, io::Error::new(io::ErrorKind::InvalidData, error)))?;
        bytes.push(b'\n');
        atomic_write_bytes(&path, &bytes, true).map_err(|error| at_path(&path, error))
    }

    fn validate(&self, path: &Path) -> io::Result<()> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(at_path(
                path,
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unsupported schema version {}", self.schema_version),
                ),
            ));
        }
        Ok(())
    }
}

fn at_path(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::path::PathBuf;

    use crate::fs_atomic::opaque_hex_token_32;

    use super::SkillDistillState;

    struct StateDir(PathBuf);

    impl StateDir {
        fn fresh() -> Self {
            Self(std::env::temp_dir().join(opaque_hex_token_32().unwrap()))
        }
    }

    impl Drop for StateDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn missing_state_has_zero_watermark_and_leaves_project_absent() {
        let dir = StateDir::fresh();
        let state = SkillDistillState::load(&dir.0).unwrap();
        assert_eq!(state.schema_version, 1);
        assert_eq!(state.last_distill_at, 0);
        assert_eq!(state.sessions_since_distill, 0);
        assert!(!dir.0.exists());
    }

    #[test]
    fn saved_state_round_trips_with_private_modes() {
        let dir = StateDir::fresh();
        let path = dir.0.join("skill-distill-state.json");
        let state = SkillDistillState {
            schema_version: 1,
            last_distill_at: 1_800_000_000,
            sessions_since_distill: 3,
        };
        state.save(&dir.0).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            serde_json::json!({
                "schema_version": 1,
                "last_distill_at": 1_800_000_000,
                "sessions_since_distill": 3
            })
        );
        assert_eq!(SkillDistillState::load(&dir.0).unwrap(), state);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            assert_eq!(
                fs::metadata(&dir.0).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn malformed_or_incompatible_state_is_preserved() {
        let dir = StateDir::fresh();
        fs::create_dir(&dir.0).unwrap();
        let path = dir.0.join("skill-distill-state.json");
        for payload in [
            "{",
            "[1,0,7]",
            r#"{"last_distill_at":0,"sessions_since_distill":0}"#,
            r#"{"schema_version":1,"sessions_since_distill":0}"#,
            r#"{"schema_version":1,"last_distill_at":0}"#,
            r#"{"schema_version":1,"last_distill_at":"2026-12-18T00:00:00Z","sessions_since_distill":0}"#,
            r#"{"schema_version":2,"last_distill_at":0,"sessions_since_distill":0}"#,
        ] {
            fs::write(&path, payload).unwrap();
            let error = SkillDistillState::load(&dir.0).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{payload}");
            assert!(error.to_string().contains(&path.display().to_string()));
            assert_eq!(fs::read_to_string(&path).unwrap(), payload);
        }
        let error = SkillDistillState {
            schema_version: 2,
            ..SkillDistillState::default()
        }
        .save(&dir.0)
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains(&path.display().to_string()));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            r#"{"schema_version":2,"last_distill_at":0,"sessions_since_distill":0}"#
        );
    }

    #[test]
    fn failed_publish_keeps_original_and_cleans_up_temporary_file() {
        let dir = StateDir::fresh();
        let path = dir.0.join("skill-distill-state.json");
        fs::create_dir_all(&path).unwrap();

        let error = SkillDistillState::load(&dir.0).unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::NotFound);
        assert!(error.to_string().contains(&path.display().to_string()));
        let error = SkillDistillState::default().save(&dir.0).unwrap_err();
        assert!(error.to_string().contains(&path.display().to_string()));
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn cadence_rejects_a_fifo_without_waiting_for_a_writer() {
        let dir = StateDir::fresh();
        fs::create_dir(&dir.0).unwrap();
        let path = dir.0.join("skill-distill-state.json");
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: The NUL-terminated path is valid for the duration of mkfifo.
        let result = unsafe { libc::mkfifo(name.as_ptr(), 0o600) };
        assert_eq!(result, 0, "{}", io::Error::last_os_error());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(SkillDistillState::load(&dir.0));
        });
        let error = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains(&path.display().to_string()));
    }

    #[cfg(unix)]
    #[test]
    fn cadence_does_not_treat_a_link_as_missing_or_read_its_target() {
        let dir = StateDir::fresh();
        fs::create_dir(&dir.0).unwrap();
        let path = dir.0.join("skill-distill-state.json");
        let other = dir.0.join("other");
        std::os::unix::fs::symlink(&other, &path).unwrap();
        for exists in [false, true] {
            if exists {
                fs::write(
                    &other,
                    serde_json::to_vec(&SkillDistillState::default()).unwrap(),
                )
                .unwrap();
            }
            let error = SkillDistillState::load(&dir.0).unwrap_err();
            assert!(error.to_string().contains(&path.display().to_string()));
            assert_eq!(fs::read_link(&path).unwrap(), other);
        }
    }

    #[cfg(unix)]
    #[test]
    fn save_refuses_to_follow_final_project_directory_symlink() {
        let dir = StateDir::fresh();
        let target = dir.0.join("other-project");
        let project = dir.0.join("project");
        fs::create_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(&target, &project).unwrap();
        let error = SkillDistillState::default().save(&project).unwrap_err();
        assert!(error.to_string().contains(&project.display().to_string()));
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    }
}
