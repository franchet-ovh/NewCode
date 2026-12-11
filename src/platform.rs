//! Finder does not inherit the user's interactive shell PATH.
#[cfg(any(target_os = "macos", test))]
fn macos_path(
    original: Option<&std::ffi::OsStr>,
    home: Option<&std::path::Path>,
) -> Result<std::ffi::OsString, std::env::JoinPathsError> {
    let mut paths: Vec<_> = std::env::split_paths(
        original.unwrap_or_else(|| std::ffi::OsStr::new("/usr/bin:/bin:/usr/sbin:/sbin")),
    )
    .collect();
    let mut extra = Vec::new();
    if let Some(home) = home {
        extra.push(home.join(".local/bin"));
    }
    extra.extend(["/opt/homebrew/bin".into(), "/usr/local/bin".into()]);
    for path in extra {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    std::env::join_paths(paths)
}

pub(crate) fn prepare_environment() {
    #[cfg(target_os = "macos")]
    if let Ok(path) = macos_path(
        std::env::var_os("PATH").as_deref(),
        dirs::home_dir().as_deref(),
    ) {
        // SAFETY: called at main entry, before logging, GUI initialization, or workers.
        unsafe { std::env::set_var("PATH", path) };
    }
}

#[cfg(test)]
mod tests;
