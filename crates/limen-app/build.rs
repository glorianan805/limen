// Compile the reviewed choices, retaining the evidence report's filename as
// its reference. Private repository paths must not enter distributed binaries.
fn main() {
    let input = "../../config/title-recommendations.toml";
    println!("cargo:rerun-if-changed={input}");
    let source = std::fs::read_to_string(input).expect("read reviewed title recommendations");
    let compiled = source
        .lines()
        .map(|line| {
            line.strip_prefix("evidence = \"").map_or_else(
                || line.to_owned(),
                |value| {
                    let path = std::path::Path::new(value.trim_end_matches('"'));
                    let name = path
                        .file_name()
                        .expect("evidence report filename")
                        .to_str()
                        .expect("UTF-8 report filename");
                    format!("evidence = \"{name}\"")
                },
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let output =
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo output directory"));
    std::fs::write(output.join("title-recommendations.toml"), compiled)
        .expect("compile title recommendations");
    println!("cargo:rerun-if-env-changed=LIMEN_KOSMICKRISP_OUTPUT_DIR");
    let identity = std::env::var_os("LIMEN_KOSMICKRISP_OUTPUT_DIR")
        .map(std::path::PathBuf::from)
        .map(|p| p.join("codegen-identity.json"));
    let bytes = identity.map_or_else(
        || b"{}".to_vec(),
        |path| {
            println!("cargo:rerun-if-changed={}", path.display());
            std::fs::read(path).expect("read packaged shader codegen identity")
        },
    );
    std::fs::write(output.join("shader-codegen.json"), bytes)
        .expect("compile shader codegen identity");
}
