//! Staged replacements, serialized across processes and recovered before launch.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub(super) fn root() -> Result<PathBuf, String> {
    Ok(crate::app_paths::data_root()
        .map_err(error)?
        .join("updates"))
}

pub(super) struct Lock(File);
impl Lock {
    pub fn acquire(directory: &Path) -> Result<Self, String> {
        fs::create_dir_all(directory).map_err(error)?;
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join("lock"))
            .map_err(error)?;
        file.try_lock()
            .map_err(|_| "Another process is preparing or installing an update".to_string())?;
        Ok(Self(file))
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Entry {
    pub target: PathBuf,
    pub payload: PathBuf,
    pub backup: PathBuf,
    pub existed: bool,
    pub original_inode: u64,
}
#[derive(PartialEq, Serialize, Deserialize)]
pub(super) enum Phase {
    Ready,
    Applying,
    Applied,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Pending {
    pub version: String,
    pub entries: Vec<Entry>,
    pub phase: Phase,
    pub bundle: bool,
}

pub(super) fn save(directory: &Path, pending: &Pending) -> Result<(), String> {
    let mut file = tempfile::NamedTempFile::new_in(directory).map_err(error)?;
    file.write_all(&serde_json::to_vec(pending).map_err(error)?)
        .map_err(error)?;
    file.as_file().sync_all().map_err(error)?;
    file.persist(directory.join("pending.json"))
        .map_err(error)?;
    File::open(directory)
        .and_then(|f| f.sync_all())
        .map_err(error)
}

pub(super) fn load(directory: &Path) -> Result<Option<Pending>, String> {
    let path = directory.join("pending.json");
    if !path.exists() {
        return Ok(None);
    }
    let pending: Pending =
        serde_json::from_slice(&fs::read(path).map_err(error)?).map_err(error)?;
    if pending.entries.is_empty() || pending.entries.len() > 2 {
        return Err("Invalid update transaction".into());
    }
    for e in &pending.entries {
        let stage = e.payload.parent().ok_or("Missing update stage")?;
        if !e.target.is_absolute()
            || stage.parent() != e.target.parent()
            || !stage
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .starts_with(".focus-update-")
            || e.backup != stage.join("previous")
            || e.payload != stage.join("payload")
            || stage
                .symlink_metadata()
                .map_err(error)?
                .file_type()
                .is_symlink()
        {
            return Err("Invalid update staging paths".into());
        }
    }
    Ok(Some(pending))
}

pub(super) fn installation(executable: &Path) -> Result<(PathBuf, Vec<PathBuf>, bool), String> {
    let executable = executable.canonicalize().map_err(error)?;
    #[cfg(target_os = "macos")]
    if let Some(app) = executable
        .ancestors()
        .find(|p| p.extension().is_some_and(|s| s == "app"))
    {
        return Ok((
            identity(&[app.to_path_buf()])?,
            vec![app.to_path_buf()],
            true,
        ));
    }
    if cfg!(target_os = "macos") {
        return Err("Automatic macOS updates require an installed app bundle".into());
    }
    let server = executable
        .parent()
        .ok_or("Missing binary directory")?
        .join("focus-editor-server");
    let server = if server.try_exists().map_err(error)? {
        server.canonicalize().map_err(error)?
    } else {
        server
    };
    if server == executable {
        return Err("Editor and server resolve to the same executable".into());
    }
    let targets = vec![executable, server];
    Ok((identity(&targets)?, targets, false))
}

fn identity(paths: &[PathBuf]) -> Result<PathBuf, String> {
    let mut hash = Sha256::new();
    for path in paths {
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update([0]);
    }
    Ok(root()?.join(super::hex(hash.finalize())))
}

pub(super) fn matches(pending: &Pending, executable: &Path) -> bool {
    pending.entries.iter().any(|e| {
        if pending.bundle {
            executable.starts_with(&e.target)
        } else {
            executable == e.target
        }
    })
}

fn verify_binary(path: &Path, name: &str, version: &str) -> Result<(), String> {
    let mut command = std::process::Command::new(path);
    command.arg("--version");
    // A concurrent fork can briefly inherit the extraction file descriptor
    // until the child execs and closes it.
    let mut retries = 10;
    let output = loop {
        match command.output() {
            Ok(output) => break output,
            Err(err) if err.raw_os_error() == Some(libc::ETXTBSY) && retries > 0 => {
                retries -= 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => return Err(format!("Could not verify {name}: {err}")),
        }
    };
    if !output.status.success()
        || String::from_utf8_lossy(&output.stdout).trim() != format!("{name} {version}")
    {
        return Err(format!("Downloaded {name} has an unexpected version"));
    }
    Ok(())
}

pub(super) fn unpack_linux(archive: &Path, destination: &Path) -> Result<(), String> {
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(
        File::open(archive).map_err(error)?,
    ));
    let mut seen = std::collections::HashSet::new();
    let mut total = 0u64;
    for entry in tar.entries().map_err(error)? {
        let mut entry = entry.map_err(error)?;
        let path = entry.path().map_err(error)?.into_owned();
        if path.components().count() != 1
            || !matches!(
                path.components().next(),
                Some(std::path::Component::Normal(_))
            )
            || !entry.header().entry_type().is_file()
            || !seen.insert(path.clone())
        {
            return Err("Release archive contains unsafe or duplicate entries".into());
        }
        let size = entry.size();
        total = total.checked_add(size).ok_or("Archive size overflow")?;
        if total > 1024 * 1024 * 1024 {
            return Err("Expanded update exceeds size limit".into());
        }
        if path == Path::new("focus-editor") || path == Path::new("focus-editor-server") {
            let mut file = File::create(destination.join(path)).map_err(error)?;
            io::copy(&mut entry.by_ref().take(size + 1), &mut file).map_err(error)?;
            file.sync_all().map_err(error)?;
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o755))
                .map_err(error)?;
        }
    }
    if !seen.contains(Path::new("focus-editor")) || !seen.contains(Path::new("focus-editor-server"))
    {
        return Err("Release archive is missing editor or server".into());
    }
    Ok(())
}

pub(super) fn prepare(
    directory: &Path,
    targets: Vec<PathBuf>,
    bundle: bool,
    archive: &Path,
    version: &str,
) -> Result<(), String> {
    let unpacked = tempfile::tempdir().map_err(error)?;
    if bundle {
        unpack_macos(archive, unpacked.path())?;
    } else {
        unpack_linux(archive, unpacked.path())?;
    }
    let binaries = if bundle {
        unpacked.path().join("Focus Editor.app/Contents/MacOS")
    } else {
        unpacked.path().to_path_buf()
    };
    for name in ["focus-editor", "focus-editor-server"] {
        verify_binary(&binaries.join(name), name, version)?;
    }
    let mut stages = Vec::new();
    let mut entries = Vec::new();
    for (index, target) in targets.into_iter().enumerate() {
        let stage = tempfile::Builder::new()
            .prefix(".focus-update-")
            .tempdir_in(target.parent().ok_or("Missing installation directory")?)
            .map_err(error)?;
        let payload = stage.path().join("payload");
        let backup = stage.path().join("previous");
        let existed = target.try_exists().map_err(error)?;
        if bundle {
            copy_bundle(&unpacked.path().join("Focus Editor.app"), &payload)?;
        } else {
            fs::copy(
                binaries.join(if index == 0 {
                    "focus-editor"
                } else {
                    "focus-editor-server"
                }),
                &payload,
            )
            .map_err(error)?;
            if existed {
                fs::copy(&target, &backup).map_err(error)?;
            }
            File::open(&payload)
                .and_then(|f| f.sync_all())
                .map_err(error)?;
            if existed {
                File::open(&backup)
                    .and_then(|f| f.sync_all())
                    .map_err(error)?;
            }
        }
        use std::os::unix::fs::MetadataExt;
        let original_inode = if existed {
            fs::metadata(&target).map_err(error)?.ino()
        } else {
            0
        };
        File::open(stage.path())
            .and_then(|f| f.sync_all())
            .map_err(error)?;
        File::open(target.parent().unwrap())
            .and_then(|f| f.sync_all())
            .map_err(error)?;
        entries.push(Entry {
            target,
            payload,
            backup,
            existed,
            original_inode,
        });
        stages.push(stage);
    }
    let pending = Pending {
        version: version.into(),
        entries,
        phase: Phase::Ready,
        bundle,
    };
    save(directory, &pending)?;
    for stage in stages {
        let _ = stage.keep();
    }
    Ok(())
}

pub(super) fn cleanup(directory: &Path, pending: &Pending) -> Result<(), String> {
    // Remove the marker first: a partial cleanup must not resurrect a transaction.
    fs::remove_file(directory.join("pending.json")).map_err(error)?;
    for entry in &pending.entries {
        fs::remove_dir_all(entry.payload.parent().unwrap()).map_err(error)?;
    }
    Ok(())
}

pub(super) fn rollback(pending: &Pending) -> Result<(), String> {
    for e in &pending.entries {
        if pending.bundle {
            use std::os::unix::fs::MetadataExt;
            if fs::metadata(&e.target).map_err(error)?.ino() != e.original_inode {
                swap_bundle(&e.payload, &e.target)?;
            }
        } else if e.existed {
            // Copy rather than consume backups so recovery itself can be interrupted.
            let restore = e.payload.parent().unwrap().join("restore");
            fs::copy(&e.backup, &restore).map_err(error)?;
            fs::rename(restore, &e.target).map_err(error)?;
        } else if e.target.exists() {
            fs::remove_file(&e.target).map_err(error)?;
        }
    }
    Ok(())
}

pub(super) fn commit(directory: &Path, pending: &mut Pending) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    for entry in &pending.entries {
        let current = fs::symlink_metadata(&entry.target);
        let unchanged = match current {
            Ok(metadata) => {
                entry.existed
                    && !metadata.file_type().is_symlink()
                    && metadata.ino() == entry.original_inode
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => !entry.existed,
            Err(_) => false,
        };
        if !unchanged {
            cleanup(directory, pending)?;
            return Err(
                "Installation changed since this update was downloaded; check for updates again"
                    .into(),
            );
        }
    }
    pending.phase = Phase::Applying;
    save(directory, pending)?;
    for e in &pending.entries {
        let result = if pending.bundle {
            swap_bundle(&e.payload, &e.target)
        } else {
            fs::rename(&e.payload, &e.target).map_err(error)
        };
        if let Err(failure) = result {
            rollback(pending)?;
            cleanup(directory, pending)?;
            return Err(failure);
        }
        File::open(e.target.parent().unwrap())
            .and_then(|f| f.sync_all())
            .map_err(error)?;
    }
    pending.phase = Phase::Applied;
    save(directory, pending)
}

#[cfg(target_os = "macos")]
fn command(program: &str, args: &[&std::ffi::OsStr]) -> Result<(), String> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(error)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{program} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}
#[cfg(target_os = "macos")]
fn copy_bundle(from: &Path, to: &Path) -> Result<(), String> {
    command("/usr/bin/ditto", &[from.as_os_str(), to.as_os_str()])
}
#[cfg(not(target_os = "macos"))]
fn copy_bundle(_: &Path, _: &Path) -> Result<(), String> {
    Err("macOS bundles are unsupported on this platform".into())
}

#[cfg(target_os = "macos")]
fn unpack_macos(archive: &Path, destination: &Path) -> Result<(), String> {
    extract_macos(archive, destination)?;
    command(
        "/usr/bin/codesign",
        &[
            "--verify".as_ref(),
            "--deep".as_ref(),
            "--strict".as_ref(),
            destination.join("Focus Editor.app").as_os_str(),
        ],
    )
}

#[cfg(any(target_os = "macos", test))]
const MACOS_DIRECTORIES: &[&str] = &[
    "Focus Editor.app",
    "Focus Editor.app/Contents",
    "Focus Editor.app/Contents/MacOS",
    "Focus Editor.app/Contents/Resources",
    "Focus Editor.app/Contents/_CodeSignature",
];

#[cfg(any(target_os = "macos", test))]
const MACOS_FILES: &[&str] = &[
    "Focus Editor.app/Contents/MacOS/focus-editor",
    "Focus Editor.app/Contents/MacOS/focus-editor-server",
    "Focus Editor.app/Contents/Info.plist",
    "Focus Editor.app/Contents/Resources/LICENSE",
    "Focus Editor.app/Contents/Resources/THIRD_PARTY_NOTICES.txt",
    "Focus Editor.app/Contents/_CodeSignature/CodeResources",
    "INSTALL.txt",
    "LICENSE",
    "THIRD_PARTY_NOTICES.txt",
];

#[cfg(any(target_os = "macos", test))]
fn extract_macos(archive: &Path, destination: &Path) -> Result<(), String> {
    use std::{collections::HashSet, os::unix::fs::PermissionsExt};

    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(
        File::open(archive).map_err(error)?,
    ));
    let mut seen = HashSet::new();
    let mut total = 0u64;
    // Raw iteration rejects metadata extensions before they can allocate or override paths.
    for entry in tar.entries().map_err(error)?.raw(true) {
        let mut entry = entry.map_err(error)?;
        let kind = entry.header().entry_type();
        let size = entry.size();
        let path = entry.path_bytes();
        let path = if kind.is_dir() {
            path.strip_suffix(b"/").unwrap_or(&path)
        } else {
            &path
        };
        let expected = if kind.is_file() {
            MACOS_FILES
        } else if kind.is_dir() && size == 0 {
            MACOS_DIRECTORIES
        } else {
            return Err("Release archive contains an unexpected entry type".into());
        };
        let name = expected
            .iter()
            .copied()
            .find(|name| name.as_bytes() == path)
            .ok_or("Release archive contains an unexpected path")?;
        if !seen.insert(name) {
            return Err("Release archive contains duplicate entries".into());
        }
        total = total.checked_add(size).ok_or("Archive size overflow")?;
        if total > 1024 * 1024 * 1024 {
            return Err("Expanded update exceeds size limit".into());
        }

        let target = destination.join(name);
        if kind.is_dir() {
            fs::create_dir_all(target).map_err(error)?;
        } else {
            fs::create_dir_all(target.parent().unwrap()).map_err(error)?;
            let mut file = File::create_new(target).map_err(error)?;
            if io::copy(&mut entry, &mut file).map_err(error)? != size {
                return Err("Release archive contains a truncated file".into());
            }
            let mode = if name.starts_with("Focus Editor.app/Contents/MacOS/") {
                0o755
            } else {
                0o644
            };
            file.set_permissions(fs::Permissions::from_mode(mode))
                .map_err(error)?;
        }
    }
    if seen.len() != MACOS_DIRECTORIES.len() + MACOS_FILES.len() {
        return Err("Release archive is missing expected files or directories".into());
    }
    Ok(())
}
#[cfg(not(target_os = "macos"))]
fn unpack_macos(_: &Path, _: &Path) -> Result<(), String> {
    Err("macOS packages are unsupported on this platform".into())
}

#[cfg(target_os = "macos")]
fn swap_bundle(from: &Path, to: &Path) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let from = std::ffi::CString::new(from.as_os_str().as_bytes()).map_err(error)?;
    let to = std::ffi::CString::new(to.as_os_str().as_bytes()).map_err(error)?;
    // RENAME_SWAP is an atomic exchange, preserving an executable at the app's original path.
    let result = unsafe {
        libc::renameatx_np(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_SWAP,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(error(io::Error::last_os_error()))
    }
}
#[cfg(not(target_os = "macos"))]
fn swap_bundle(_: &Path, _: &Path) -> Result<(), String> {
    Err("macOS bundles are unsupported on this platform".into())
}

#[cfg(test)]
pub(super) mod tests;
