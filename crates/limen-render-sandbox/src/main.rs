//! `limen-render-sandbox`: apply the renderer Seatbelt profile, then exec the
//! real `virgl_render_server` with the arguments libvirglrenderer passed.
//!
//! `limen-render-sandbox --print-profile` prints the profile the current
//! environment would produce, without applying it.
//!
//! Every failure exits with status 70 before the server starts, so a
//! requested sandbox never silently becomes an unsandboxed renderer.

use std::{collections::BTreeMap, ffi::OsString, process::ExitCode};

use limen_render_sandbox::{Host, LOG_PREFIX, Policy, RENDER_SERVER_EXEC_PATH, check_not_launcher};

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "macos")]
use macos as platform;

#[cfg(not(target_os = "macos"))]
mod platform {
    use std::{ffi::OsString, path::Path};

    pub(crate) fn is_sandboxed() -> bool {
        false
    }

    pub(crate) fn apply(_profile: &str) -> Result<(), String> {
        Err("the renderer sandbox requires macOS Seatbelt".to_owned())
    }

    pub(crate) fn darwin_user_cache() -> Option<std::path::PathBuf> {
        None
    }

    pub(crate) fn exec(
        server: &Path,
        _arguments: &[OsString],
        _environment: &[OsString],
    ) -> String {
        format!("refusing to exec {} without a sandbox", server.display())
    }
}

const FAILURE: u8 = 70;

fn main() -> ExitCode {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    let environment: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    let host = Host {
        darwin_user_cache: platform::darwin_user_cache(),
    };
    let policy = match Policy::from_environment(&environment, &host) {
        Ok(policy) => policy,
        Err(error) => return fail(&error.to_string()),
    };
    if arguments == ["--print-profile"] {
        print!("{}", policy.profile());
        return ExitCode::SUCCESS;
    }
    if let Ok(launcher) = std::env::current_exe()
        && let Err(error) = check_not_launcher(&policy, &launcher)
    {
        return fail(&error.to_string());
    }
    if platform::is_sandboxed() {
        // A worker that re-executes the launcher inherits the profile already
        // applied to its parent; Seatbelt allows only one per process.
        eprintln!("{LOG_PREFIX}:inherited:{}", policy.summary());
    } else {
        if let Err(error) = platform::apply(&policy.profile()) {
            return fail(&format!("could not apply profile: {error}"));
        }
        if !platform::is_sandboxed() {
            return fail("profile was accepted but the process is not sandboxed");
        }
        eprintln!("{LOG_PREFIX}:applied:{}", policy.summary());
    }
    // Later self-respawns go straight to the server.
    let mut child_environment = environment;
    child_environment.insert(RENDER_SERVER_EXEC_PATH.into(), policy.server.clone().into());
    let entries: Vec<OsString> = child_environment
        .into_iter()
        .map(|(key, value)| {
            let mut entry = key;
            entry.push("=");
            entry.push(value);
            entry
        })
        .collect();
    let error = platform::exec(&policy.server, &arguments, &entries);
    fail(&error)
}

fn fail(message: &str) -> ExitCode {
    eprintln!("{LOG_PREFIX}:error:{message}");
    ExitCode::from(FAILURE)
}
