//! Workspace-owned assistant data, mounted independently of container lifetime.
use super::{Configuration, Runtime, compose};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::Path,
    process::Command,
};

fn same_file(a: &Path, b: &Path) -> Result<bool, String> {
    let mut a = BufReader::new(fs::File::open(a).map_err(|e| e.to_string())?);
    let mut b = BufReader::new(fs::File::open(b).map_err(|e| e.to_string())?);
    loop {
        let left = a.fill_buf().map_err(|e| e.to_string())?;
        let right = b.fill_buf().map_err(|e| e.to_string())?;
        if left != right {
            return Ok(false);
        }
        let length = left.len();
        if length == 0 {
            return Ok(true);
        }
        a.consume(length);
        b.consume(length);
    }
}

// Copy into a private staging directory before publishing each missing entry.
// Existing files must agree: silently merging different histories would lose data.
fn import_tree(source: &Path, destination: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(source).map_err(|e| e.to_string())?;
    match fs::symlink_metadata(destination) {
        Ok(metadata) if metadata.is_symlink() => {
            return Err(format!(
                "Cannot migrate into symlink {}",
                destination.display()
            ));
        }
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.to_string()),
        _ => {}
    }

    if metadata.is_symlink() {
        return Err(format!(
            "Cannot migrate symlink {}; retain the original data and resolve it manually",
            source.display()
        ));
    }
    if metadata.is_dir() {
        fs::create_dir_all(destination).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(destination, fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }
        for entry in fs::read_dir(source).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            import_tree(&entry.path(), &destination.join(entry.file_name()))?;
        }
    } else if metadata.is_file() {
        if destination.try_exists().map_err(|e| e.to_string())? {
            if !same_file(source, destination)? {
                return Err(format!(
                    "Conflicting assistant data at {}; original data retained",
                    destination.display()
                ));
            }
        } else {
            let mut staged = tempfile::NamedTempFile::new_in(
                destination.parent().ok_or("Missing migration parent")?,
            )
            .map_err(|e| e.to_string())?;
            std::io::copy(
                &mut fs::File::open(source).map_err(|e| e.to_string())?,
                &mut staged,
            )
            .map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                // Preserve executable tooling while keeping credentials private.
                staged
                    .as_file()
                    .set_permissions(fs::Permissions::from_mode(
                        0o600 | (metadata.permissions().mode() & 0o100),
                    ))
                    .map_err(|e| e.to_string())?;
            }
            staged
                .persist_noclobber(destination)
                .map_err(|e| format!("Cannot save migrated assistant data: {e}"))?;
        }
    } else {
        return Err(format!("Cannot migrate special file {}", source.display()));
    }
    Ok(())
}

fn import_legacy(configuration: &Configuration, root: &Path) -> Result<(), String> {
    let source = configuration.workspace.join(".devcontainer/mounted_files");
    let marker = root.join(".legacy-imported");
    if source.try_exists().map_err(|e| e.to_string())? && !marker.exists() {
        import_tree(&source, root)?;
        fs::write(
            marker,
            b"Imported project storage; original files retained.\n",
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(super) fn prepare(configuration: &Configuration) -> Result<(), String> {
    let root =
        crate::app_paths::dev_container(&configuration.workspace).map_err(|e| e.to_string())?;
    let mut directory = fs::DirBuilder::new();
    directory.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory
        .create(&root)
        .map_err(|error| format!("Cannot create assistant storage: {error}"))?;
    let ids = compose::compose(configuration, ["ps", "--all", "-q", &configuration.service])?;
    let id = String::from_utf8_lossy(&ids).trim().to_owned();
    if id.is_empty() {
        return import_legacy(configuration, &root);
    }
    migrate(configuration, &root, &id, checked)
}

fn migrate(
    configuration: &Configuration,
    root: &Path,
    id: &str,
    mut run: impl FnMut(&mut Command, &str) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    // New containers already store their data on the host, even if startup failed
    // before initialization created the assistant directories. Do not start them
    // just to migrate data that is already persisted.
    let mounts = run(
        Command::new("docker").args(["inspect", "--format", "{{json .Mounts}}", id]),
        "inspect previous container storage",
    )?;
    let mounts: Vec<serde_json::Value> = serde_json::from_slice(&mounts)
        .map_err(|_| "Cannot parse previous container storage mounts")?;
    let canonical_root = root
        .canonicalize()
        .map_err(|error| format!("Cannot resolve assistant storage: {error}"))?;
    if mounts.iter().any(|mount| {
        mount["Type"] == "bind"
            && mount["Destination"] == compose::persistence_target()
            && mount["Source"].as_str().is_some_and(|source| {
                Path::new(source)
                    .canonicalize()
                    .is_ok_and(|source| source == canonical_root)
            })
    }) {
        return Ok(());
    }
    let legacy = configuration.workspace.join(".devcontainer/mounted_files");
    if let Ok(legacy) = legacy.canonicalize() {
        if mounts.iter().any(|mount| {
            mount["Type"] == "bind"
                && mount["Destination"] == compose::persistence_target()
                && mount["Source"].as_str().is_some_and(|source| {
                    Path::new(source)
                        .canonicalize()
                        .is_ok_and(|source| source == legacy)
                })
        }) {
            // Quiesce legacy writers before copying, including when both trees exist.
            run(
                Command::new("docker").args(["stop", id]),
                "stop previous container for storage migration",
            )?;
            if !root.join(".legacy-imported").exists() {
                // The old mount may be private to a different container UID.
                // Docker copies out of stopped containers as the host user.
                let staged = tempfile::tempdir().map_err(|e| e.to_string())?;
                run(
                    Command::new("docker")
                        .args(["cp", &format!("{id}:{}/.", compose::persistence_target())])
                        .arg(staged.path()),
                    "copy previous host-backed assistant data",
                )?;
                import_tree(staged.path(), root)?;
                fs::write(
                    root.join(".legacy-imported"),
                    b"Imported project storage; original files retained.\n",
                )
                .map_err(|e| e.to_string())?;
            }
            return Ok(());
        }
    }
    import_legacy(configuration, root)?;
    if root.join("codex").exists() && root.join("share/opencode").exists() {
        return Ok(());
    }
    // Starting an old stopped container lets us resolve its actual user's home and
    // environment before Compose replaces it. No shell guesses about usernames.
    run(
        Command::new("docker").args(["start", id]),
        "start previous container for migration",
    )?;
    let runtime = Runtime {
        host_workspace: configuration.workspace.clone(),
        container_id: id.to_owned(),
        workspace_folder: configuration.workspace_folder.clone(),
        remote_user: configuration.remote_user.clone(),
        workspace_storage: None,
    };
    for (relative, expression) in [
        ("codex", "${CODEX_HOME:-$home/.codex}"),
        (
            "share/opencode",
            "${XDG_DATA_HOME:-$home/.local/share}/opencode",
        ),
    ] {
        let destination = root.join(relative);
        if destination.exists() {
            continue;
        }
        let script = format!(
            r#"set -eu
home=$(getent passwd "$(id -u)" | cut -d: -f6)
[ -n "$home" ]
directory={expression}
if [ -d "$directory" ]; then printf '%s' "$directory"; fi"#
        );
        let output = run(
            runtime.command("sh").args(["-c", &script]),
            "resolve previous assistant data",
        )?;
        let source = String::from_utf8(output).map_err(|_| "Invalid assistant data path")?;
        if source.is_empty() {
            continue;
        }
        let parent = destination
            .parent()
            .ok_or("Invalid persistence destination")?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let staging = tempfile::tempdir_in(parent).map_err(|error| error.to_string())?;
        run(
            Command::new("docker")
                .arg("cp")
                .arg(format!("{}:{source}/.", runtime.container_id))
                .arg(staging.path()),
            "migrate assistant data",
        )?;
        fs::rename(staging.path(), &destination)
            .map_err(|error| format!("Cannot save migrated assistant data: {error}"))?;
    }
    Ok(())
}

fn checked(command: &mut Command, operation: &str) -> Result<Vec<u8>, String> {
    let output = command
        .output()
        .map_err(|error| format!("Cannot {operation}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Cannot {operation}; see Docker configuration and storage permissions"
        ));
    }
    Ok(output.stdout)
}

pub(super) fn initialize(runtime: &Runtime) -> Result<(), String> {
    let identity = checked(
        runtime
            .command("sh")
            .args(["-c", "printf '%s:%s' \"$(id -u)\" \"$(id -g)\""]),
        "resolve assistant storage owner",
    )?;
    let identity = String::from_utf8(identity).map_err(|_| "Invalid container identity")?;
    if !identity
        .split(':')
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        || identity.matches(':').count() != 1
    {
        return Err("Invalid container identity".into());
    }
    checked(Command::new("docker").args(["exec", "-u", "0", &runtime.container_id, "sh", "-c",
        "set -eu; mkdir -p /focus-editor-assistant-data/codex /focus-editor-assistant-data/share/opencode; chown -R \"$1\" /focus-editor-assistant-data; chmod 700 /focus-editor-assistant-data /focus-editor-assistant-data/codex /focus-editor-assistant-data/share /focus-editor-assistant-data/share/opencode", "assistant-storage", &identity]), "initialize assistant storage permissions")?;
    checked(runtime.command("sh").args(["-c", "test -w /focus-editor-assistant-data/codex && test -w /focus-editor-assistant-data/share/opencode"]), "verify writable assistant storage")?;
    Ok(())
}

#[cfg(test)]
mod tests;
