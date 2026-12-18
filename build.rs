fn main() {
    println!("cargo::rerun-if-env-changed=ARBITRATE_RELEASE_BUILD");
    println!("cargo::rerun-if-changed=RELEASE-CHANNEL.json");
    println!("cargo::rustc-check-cfg=cfg(arbitrate_release)");
    if std::env::var("ARBITRATE_RELEASE_BUILD").as_deref() == Ok("1") {
        println!("cargo::rustc-cfg=arbitrate_release");
    }
}
