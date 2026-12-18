use std::{
    env, fs,
    io::{self, Write},
    thread,
    time::Duration,
};

fn main() {
    let mut args = env::args_os().skip(1);
    let mode = args.next().unwrap();
    match mode.to_str().unwrap() {
        "text" => {
            io::stderr().write_all(&[b'e'; 128 * 1024]).unwrap();
            print!("中文\n第二行 \n");
        }
        "empty-text" => {}
        "fail-text" => {
            print!("partial");
            std::process::exit(1);
        }
        mode => {
            let process_lock = if mode == "locked-slow" {
                let lock = fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(args.next().unwrap())
                    .unwrap();
                lock.lock().unwrap();
                Some(lock)
            } else {
                None
            };
            let path = args.next().unwrap();
            assert!(args.next().is_none());
            fs::write(
                &path,
                if mode == "empty" {
                    &b""[..]
                } else {
                    &b"fake png"[..]
                },
            )
            .unwrap();
            if mode == "slow" || process_lock.is_some() {
                thread::sleep(Duration::from_secs(5));
                let _ = fs::write(path, b"late write");
                drop(process_lock);
            }
            if mode == "fail" {
                std::process::exit(1);
            }
        }
    }
}
