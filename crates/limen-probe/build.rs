use limen_core::{decode_manifest_public_key, encode_manifest_public_key};
use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=LIMEN_RUNTIME_MANIFEST_PUBLIC_KEY_PATH");
    println!("cargo:rerun-if-env-changed=LIMEN_RUNTIME_MANIFEST_KEY_ID");
    let public_key_path = env::var("LIMEN_RUNTIME_MANIFEST_PUBLIC_KEY_PATH").expect(
        "LIMEN_RUNTIME_MANIFEST_PUBLIC_KEY_PATH must name the trusted runtime-manifest public key; use scripts/build-guest-control",
    );
    println!("cargo:rerun-if-changed={public_key_path}");
    let public_key = fs::read_to_string(&public_key_path)
        .expect("could not read LIMEN_RUNTIME_MANIFEST_PUBLIC_KEY_PATH");
    // Fail the guest-control build rather than putting malformed or
    // non-canonical trust material into a probe that can only report the
    // problem after boot. The signing private key is never an input here.
    let public_key = encode_manifest_public_key(
        &decode_manifest_public_key(&public_key)
            .expect("runtime-manifest public key must be base64-encoded Ed25519 data"),
    );
    let key_id = env::var("LIMEN_RUNTIME_MANIFEST_KEY_ID")
        .expect("LIMEN_RUNTIME_MANIFEST_KEY_ID must identify the trusted runtime-manifest key");
    assert!(
        !key_id.trim().is_empty(),
        "runtime-manifest key ID cannot be empty"
    );
    let output = PathBuf::from(env::var("OUT_DIR").expect("Cargo did not set OUT_DIR"))
        .join("runtime_manifest_trust.rs");
    fs::write(
        output,
        format!(
            "pub const RUNTIME_MANIFEST_KEY_ID: &str = {key_id:?};\n\
             pub const RUNTIME_MANIFEST_PUBLIC_KEY: &str = {public_key:?};\n"
        ),
    )
    .expect("could not write runtime-manifest trust source");
}
