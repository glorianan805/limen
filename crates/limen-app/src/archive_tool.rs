//! Run the system tar with the app's signed decompressor on its search path.
//!
//! macOS bsdtar launches `zstd` as a child for `.tar.zst` archives. Finder does
//! not inherit a Homebrew PATH, so a build that works from Terminal can fail
//! before the first guest boot. Every build therefore searches only the
//! bundled `Contents/MacOS` tools, then the fixed system directories, with the
//! allowlisted helper environment (`limen_host_tools::env`). Only this crate's
//! own tests append the developer's PATH, for a Homebrew `zstd`.

use anyhow::{Context, Result};
use std::{env, iter, process::Command};

pub(crate) fn tar_command() -> Result<Command> {
    let mut command = tool_command("/usr/bin/tar")?;
    // macOS bsdtar ignores SIGPIPE in its decompressor child. Consume trailing
    // padding (libarchive #2512), and list concatenated archives so member
    // validation can reject hidden extras.
    #[cfg(target_os = "macos")]
    command.args(["--options", "read_concatenated_archives"]);
    Ok(command)
}

pub(crate) fn tool_command(program: &str) -> Result<Command> {
    let executable = env::current_exe().context("could not locate Limen's host tools")?;
    let executable_dir = executable
        .parent()
        .context("Limen executable has no containing directory")?;
    #[cfg(test)]
    let developer = env::var_os("PATH").unwrap_or_default();
    #[cfg(not(test))]
    let developer = std::ffi::OsString::new();
    let search_path = env::join_paths(
        iter::once(executable_dir.to_path_buf())
            .chain(env::split_paths(limen_host_tools::env::SYSTEM_PATH))
            .chain(env::split_paths(&developer)),
    )
    .context("could not form the runtime extractor search path")?;
    let mut command = limen_host_tools::env::command(program);
    command.env("PATH", search_path);
    Ok(command)
}

#[cfg(test)]
mod tests {
    #[test]
    fn tools_search_the_app_then_the_system_without_inherited_overrides() {
        let command = super::tool_command("/usr/bin/tar").unwrap();
        let path = command
            .get_envs()
            .find(|(key, _)| *key == "PATH")
            .and_then(|(_, value)| value)
            .unwrap()
            .to_owned();
        let mut parts = std::env::split_paths(&path);
        assert_eq!(
            parts.next().as_deref(),
            std::env::current_exe().unwrap().parent()
        );
        let system: Vec<_> = parts.take(4).collect();
        assert_eq!(
            system,
            std::env::split_paths(limen_host_tools::env::SYSTEM_PATH).collect::<Vec<_>>()
        );
        // Nothing but the allowlist, PATH and explicit settings is set.
        assert!(command.get_envs().all(|(key, _)| {
            key == "PATH"
                || limen_host_tools::env::INHERITED
                    .iter()
                    .any(|name| key == *name)
        }));
    }
}
