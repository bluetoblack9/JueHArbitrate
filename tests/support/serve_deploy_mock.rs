use std::{env, fs, io::Write, os::unix::fs::PermissionsExt, path::Path, process};

fn main() {
    let argv: Vec<_> = env::args().collect();
    let events = env::var_os("FIXTURE_EVENTS").unwrap();
    let mut events = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(events)
        .unwrap();
    if Path::new(&argv[0]).file_name().unwrap() != "launchctl" {
        assert_eq!(&argv[1..], ["-version"]);
        writeln!(events, "version").unwrap();
        if env::var_os("FIXTURE_BAD_VERSION").is_some() {
            process::exit(42);
        }
        println!("arbitrate fixture");
        return;
    }

    let state = env::var_os("FIXTURE_STATE").unwrap();
    let label = "com.bluetoblack9.arbitrate-serve";
    match &argv[1..] {
        [operation, path] if operation == "load" => {
            assert_eq!(
                Path::new(path).file_name().unwrap(),
                format!("{label}.plist").as_str()
            );
            assert!(!Path::new(&state).exists());
            let log = env::var_os("FIXTURE_LOG").unwrap();
            let metadata = fs::symlink_metadata(log).unwrap();
            assert!(metadata.is_file());
            writeln!(events, "load {:o}", metadata.permissions().mode() & 0o777).unwrap();
            assert!(Path::new(path).is_file());
            if env::var_os("FIXTURE_LOAD_FAILURE").is_some() {
                process::exit(37);
            }
            if env::var_os("FIXTURE_LOAD_NOOP").is_none() {
                fs::write(state, "").unwrap();
            }
        }
        [operation, path] if operation == "unload" => {
            assert_eq!(
                Path::new(path).file_name().unwrap(),
                format!("{label}.plist").as_str()
            );
            writeln!(events, "unload").unwrap();
            if env::var_os("FIXTURE_UNLOAD_NOOP").is_some() {
                return;
            }
            if fs::remove_file(state).is_err() {
                process::exit(1);
            }
        }
        [operation, target] if operation == "remove" => {
            assert_eq!(target, label);
            writeln!(events, "remove").unwrap();
            if env::var_os("FIXTURE_REMOVE_NOOP").is_some() {
                return;
            }
            if fs::remove_file(state).is_err() {
                process::exit(1);
            }
        }
        [operation, target] if operation == "list" => {
            assert_eq!(target, label);
            writeln!(events, "list").unwrap();
            if !Path::new(&state).exists() {
                process::exit(1);
            }
            println!("{{\n\t\"Label\" = \"{label}\";\n\t\"PID\" = 123;\n}}");
        }
        _ => panic!("unexpected mock invocation {argv:?}"),
    }
}
