use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use arbitrate_core::paths::Paths;

use super::Snapshot;

pub fn cache_path(paths: &Paths) -> PathBuf {
    paths.root().join("opencode-catalog.json")
}

fn is_valid_snapshot(snapshot: &Snapshot) -> bool {
    !snapshot.models.is_empty()
        && snapshot.models.iter().all(|model| {
            [
                model.input_per_mtok,
                model.hit_per_mtok,
                model.output_per_mtok,
            ]
            .into_iter()
            .all(f64::is_finite)
        })
}

pub fn load_cached(path: &Path) -> Option<Snapshot> {
    let bytes = fs::read(path).ok()?;
    let snapshot: Snapshot = serde_json::from_slice(&bytes).ok()?;
    if !is_valid_snapshot(&snapshot) {
        return None;
    }
    Some(snapshot)
}

pub fn save_cached(path: &Path, snapshot: &Snapshot) -> io::Result<()> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    if !is_valid_snapshot(snapshot) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cache snapshot must contain models with finite rates",
        ));
    }
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cache path has no filename"))?;
    let bytes = serde_json::to_vec(snapshot).map_err(io::Error::other)?;
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }

    let (temp, mut file) = loop {
        let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let mut candidate = name.to_os_string();
        candidate.push(format!(".{}.{n}.tmp", std::process::id()));
        let candidate = path.with_file_name(candidate);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    };

    let written = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| replace_file(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(not(windows))]
fn replace_file(temp: &Path, path: &Path) -> io::Result<()> {
    fs::rename(temp, path)
}

#[cfg(windows)]
fn replace_file(temp: &Path, path: &Path) -> io::Result<()> {
    const MAX_ATTEMPTS: usize = 16;
    for attempt in 0..MAX_ATTEMPTS {
        match fs::rename(temp, path) {
            Ok(()) => return Ok(()),
            Err(err)
                if attempt + 1 < MAX_ATTEMPTS
                    && !path.is_dir()
                    && (err.kind() == io::ErrorKind::PermissionDenied
                        || err.raw_os_error() == Some(32)) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!("loop returns on final attempt")
}

pub fn enabled() -> bool {
    enabled_from(std::env::var("SEEK_OPENCODE_CATALOG").ok().as_deref())
}

pub fn enabled_from(value: Option<&str>) -> bool {
    let value = value.unwrap_or_default().trim();
    !["off", "0", "false", "no"]
        .iter()
        .any(|disabled| value.eq_ignore_ascii_case(disabled))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencatalog::{Model, Snapshot, parse};
    use arbitrate_core::paths::Paths;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            loop {
                let n = NEXT.fetch_add(1, Ordering::Relaxed);
                let root = std::env::temp_dir().join(format!(
                    "arbitrate-opencatalog-test-{}-{n}",
                    std::process::id()
                ));
                match fs::create_dir(&root) {
                    Ok(()) => return Self(root),
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(err) => panic!("create temporary catalogue test root: {err}"),
                }
            }
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn snapshot(id: &str, fetched_at: Option<u64>) -> Snapshot {
        Snapshot {
            fetched_at,
            models: vec![Model {
                id: id.into(),
                label: format!("Label for {id}"),
                context: 200_000,
                input_per_mtok: 0.5,
                hit_per_mtok: 0.1,
                output_per_mtok: 1.25,
                free: false,
            }],
        }
    }

    #[test]
    fn cache_path_and_round_trip_replace() {
        let root = TempRoot::new();
        let home = root.0.join("injected-home");
        let path = cache_path(&Paths::from_root(&home));
        assert_eq!(path, home.join("opencode-catalog.json"));
        assert!(!home.exists());
        let first = snapshot("first", None);
        save_cached(&path, &first).unwrap();
        assert_eq!(load_cached(&path), Some(first));

        let second = snapshot("second", Some(1_700_000_000));
        save_cached(&path, &second).unwrap();
        assert_eq!(load_cached(&path), Some(second));
        assert_eq!(fs::read_dir(home).unwrap().count(), 1);
    }

    #[test]
    fn cache_preserves_normalized_rates_exactly() {
        let root = TempRoot::new();
        let path = cache_path(&Paths::from_root(&root.0));
        let parsed = parse(
            br#"{"data":[{"id":"priced-model","type":"chat","api":{"chat-completions":{}},
                "cost":{"text":{"input":{"price":0.0012}},"multipliers":[{"factor":1.2}]}}]}"#,
            20,
        )
        .unwrap();

        save_cached(&path, &parsed).unwrap();
        let cached = load_cached(&path).unwrap();
        assert_eq!(cached, parsed);
    }

    #[test]
    fn cache_misses_on_missing_damaged_empty_and_unreadable_data() {
        let root = TempRoot::new();
        let path = cache_path(&Paths::from_root(&root.0));
        assert_eq!(load_cached(&path), None);
        fs::write(&path, b"{").unwrap();
        assert_eq!(load_cached(&path), None);
        fs::write(&path, br#"{"fetched_at":20,"models":[]}"#).unwrap();
        assert_eq!(load_cached(&path), None);

        let blocked = path.join("opencode-catalog.json");
        assert_eq!(load_cached(&blocked), None);
        assert!(save_cached(&blocked, &snapshot("next", Some(21))).is_err());
    }

    #[test]
    fn cache_ignores_interrupted_write_and_cleans_up_failed_replace() {
        let root = TempRoot::new();
        let path = cache_path(&Paths::from_root(&root.0));
        let first = snapshot("first", Some(20));
        save_cached(&path, &first).unwrap();
        let stale = path.with_file_name("opencode-catalog.json.abandoned.tmp");
        fs::write(&stale, b"{").unwrap();
        assert_eq!(load_cached(&path), Some(first));

        let second = snapshot("second", Some(21));
        let blocked = root.0.join("blocked.json");
        fs::create_dir(&blocked).unwrap();
        fs::write(blocked.join("keep"), b"existing target").unwrap();
        assert!(save_cached(&blocked, &second).is_err());
        assert_eq!(fs::read(blocked.join("keep")).unwrap(), b"existing target");
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 3);

        save_cached(&path, &second).unwrap();
        assert_eq!(load_cached(&path), Some(second));
        assert_eq!(fs::read(stale).unwrap(), b"{");
    }

    #[test]
    fn cache_accepts_concurrent_replacements() {
        let root = TempRoot::new();
        let path = cache_path(&Paths::from_root(&root.0));
        save_cached(&path, &snapshot("initial", None)).unwrap();
        let first = snapshot("first", Some(20));
        let second = snapshot("second", Some(21));
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let one = scope.spawn(|| {
                start.wait();
                save_cached(&path, &first)
            });
            let two = scope.spawn(|| {
                start.wait();
                save_cached(&path, &second)
            });
            one.join().unwrap().unwrap();
            two.join().unwrap().unwrap();
        });
        let observed = load_cached(&path).unwrap();
        assert!(observed == first || observed == second);
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[test]
    fn cache_rejects_empty_and_non_finite_snapshots_without_touching_existing_file() {
        let root = TempRoot::new();
        let path = cache_path(&Paths::from_root(&root.0));
        let valid = snapshot("valid", Some(30));
        save_cached(&path, &valid).unwrap();
        let original = fs::read(&path).unwrap();

        let empty = Snapshot {
            fetched_at: Some(31),
            models: Vec::new(),
        };
        let mut nan_input = snapshot("nan", Some(31));
        nan_input.models[0].input_per_mtok = f64::NAN;
        let mut inf_hit = snapshot("inf", Some(31));
        inf_hit.models[0].hit_per_mtok = f64::INFINITY;
        let mut neg_inf_out = snapshot("neg-inf", Some(31));
        neg_inf_out.models[0].output_per_mtok = f64::NEG_INFINITY;

        for invalid in [empty, nan_input, inf_hit, neg_inf_out] {
            let err = save_cached(&path, &invalid).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
            assert_eq!(fs::read(&path).unwrap(), original);
            assert_eq!(load_cached(&path), Some(valid.clone()));
            assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
        }
    }

    #[test]
    fn enabled_from_matches_only_normalized_disable_values() {
        for value in ["off", "0", "false", "no", " OFF ", "\tFaLsE\n", "No"] {
            assert!(!enabled_from(Some(value)), "{value:?}");
        }
        for value in [
            None,
            Some(""),
            Some(" "),
            Some("on"),
            Some("00"),
            Some("yes"),
        ] {
            assert!(enabled_from(value), "{value:?}");
        }
    }
}
