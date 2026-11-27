//! Correctness-only child of the native gfxstream import fixture.
fn main() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let args: Vec<_> = std::env::args().collect();
        #[cfg(feature = "venus")]
        if args.get(1).map(String::as_str) == Some("--scanout") {
            return limen_vmm::check_gfxstream_scanout();
        }
        anyhow::ensure!(
            args.len() == 3,
            "expected inherited FD and queried image layout path"
        );
        limen_vmm::check_gfxstream_presenter(args[1].parse()?, std::path::Path::new(&args[2]))
    }
    #[cfg(not(target_os = "macos"))]
    anyhow::bail!("native Metal presentation requires macOS")
}
