fn main() {
    if std::env::args_os()
        .skip(1)
        .eq([std::ffi::OsString::from("-version")])
    {
        println!("arbitrate 1.2.3");
    } else {
        std::process::exit(2);
    }
}
