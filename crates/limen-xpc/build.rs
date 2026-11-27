fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    println!("cargo:rerun-if-changed=src/xpc_bridge.c");
    println!("cargo:rerun-if-changed=src/mach_relay.c");
    let mut bridge = cc::Build::new();
    bridge.files(["src/xpc_bridge.c", "src/mach_relay.c"]);
    bridge.flag("-fblocks");
    bridge.warnings(true);
    bridge.compile("limen_xpc_bridge");
    println!("cargo:rustc-link-lib=framework=CoreFoundation");
    println!("cargo:rustc-link-lib=framework=IOSurface");
}
