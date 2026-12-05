fn main() {
    const MANIFEST: &str = "agentdesk-host.manifest";
    println!("cargo:rerun-if-changed={MANIFEST}");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(MANIFEST);
        println!("cargo:rustc-link-arg-bin=agentdesk-host=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=agentdesk-host=/MANIFESTINPUT:{}",
            path.display()
        );
    }
}
