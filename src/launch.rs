//! Detach before initializing GUI libraries, terminals, or background threads.
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::{
    fs,
    process::{Command, Stdio},
};

const CHILD_FLAG: &str = "--focus-editor-detached";

fn should_detach(args: &[OsString]) -> bool {
    !args
        .iter()
        .any(|arg| arg == "--foreground" || arg == CHILD_FLAG)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn log_path() -> io::Result<PathBuf> {
    dirs::data_local_dir()
        .map(|root| root.join("focus-editor/logs/launch.log"))
        .ok_or_else(|| {
            io::Error::other(
                "Cannot find the local data directory for launch logs. Use --foreground.",
            )
        })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn detached_command(executable: &Path, args: &[OsString], log: &Path) -> io::Result<Command> {
    use std::os::unix::process::CommandExt;
    let parent = log
        .parent()
        .ok_or_else(|| io::Error::other("Invalid launch log path"))?;
    fs::create_dir_all(parent)?;
    let output = crate::logging::session::fresh_file(log)?;
    let mut command = Command::new(executable);
    command
        .args(args)
        .arg(CHILD_FLAG)
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output);
    // SAFETY: this runs before exec and only calls the async-signal-safe setsid.
    // Launch happens before the application starts any threads.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(command)
}

/// True in the short-lived launcher; false in the GUI or foreground process.
pub(crate) fn detach() -> io::Result<bool> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if !should_detach(&args) {
        return Ok(false);
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let log = log_path()?;
        detached_command(&std::env::current_exe()?, &args, &log)?
            .spawn()
            .map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!(
                        "Cannot launch Focus Editor: {error} (log: {})",
                        log.display()
                    ),
                )
            })?;
        return Ok(true);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    Ok(false)
}

/// Resolve display paths without changing workspace/session identity.
pub(crate) fn workspace_display_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) fn window_title(workspace: Option<&Path>) -> String {
    match workspace {
        Some(path) => {
            let path = workspace_display_path(path);
            let name = path.file_name().unwrap_or_else(|| path.as_os_str());
            format!("Focus Editor — {}", name.to_string_lossy())
        }
        None => "Focus Editor".into(),
    }
}

#[cfg(test)]
mod tests;
