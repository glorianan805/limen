use std::path::PathBuf;

fn main() {
    let is_macos = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos");

    if is_macos {
        println!("cargo:rerun-if-changed=src/slirp_bridge.c");
        println!("cargo:rerun-if-changed=src/audio_queue_bridge.c");
        let slirp = pkg_config::Config::new()
            .atleast_version("4.0")
            .probe("slirp")
            .expect("macOS Limen builds require libslirp and its pkg-config metadata");
        let mut bridge = cc::Build::new();
        bridge.file("src/slirp_bridge.c");
        bridge.warnings(true);
        for include in &slirp.include_paths {
            bridge.include(include);
        }
        bridge.compile("limen_slirp_bridge");
        cc::Build::new()
            .file("src/audio_queue_bridge.c")
            .warnings(true)
            .compile("limen_audio_queue_bridge");
        println!("cargo:rustc-link-lib=framework=AudioToolbox");
    }

    if std::env::var_os("CARGO_FEATURE_VENUS").is_none() {
        return;
    }

    let directory = std::env::var("LIMEN_VIRGL_LIB_DIR").unwrap_or_else(|_| {
        panic!("the venus feature requires LIMEN_VIRGL_LIB_DIR to name the native virglrenderer library directory")
    });
    println!("cargo:rerun-if-env-changed=LIMEN_VIRGL_LIB_DIR");
    println!("cargo:rustc-link-search=native={directory}");
    println!("cargo:rustc-link-lib=dylib=virglrenderer");
    println!("cargo:rustc-link-arg=-Wl,-rpath,{directory}");

    if is_macos && std::env::var_os("CARGO_FEATURE_VIRGL_CGL").is_none() {
        let angle_directory = std::env::var("LIMEN_ANGLE_LIB_DIR").unwrap_or_else(|_| {
            PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set"))
                .join("../../build/runtime/angle/lib")
                .to_string_lossy()
                .into_owned()
        });
        println!("cargo:rerun-if-env-changed=LIMEN_ANGLE_LIB_DIR");
        println!("cargo:rustc-link-search=native={angle_directory}");
        println!("cargo:rustc-link-lib=dylib=EGL");
        println!("cargo:rustc-link-arg=-Wl,-rpath,{angle_directory}");
    }
}
