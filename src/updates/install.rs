//! Staged replacements, serialized across processes and recovered before launch.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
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
    let output = std::process::Command::new(path)
        .arg("--version")
        .output()
        .map_err(error)?;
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
    unpack_macos_with(archive, destination, command)
}

#[cfg(any(target_os = "macos", test))]
fn unpack_macos_with(
    archive: &Path,
    destination: &Path,
    mut run: impl FnMut(&str, &[&std::ffi::OsStr]) -> Result<(), String>,
) -> Result<(), String> {
    let mount = tempfile::tempdir().map_err(error)?;
    run(
        "/usr/bin/hdiutil",
        &[
            "attach".as_ref(),
            "-readonly".as_ref(),
            "-nobrowse".as_ref(),
            "-mountpoint".as_ref(),
            mount.path().as_os_str(),
            archive.as_os_str(),
        ],
    )?;
    let result = (|| {
        let app = mount.path().join("Focus Editor.app");
        run(
            "/usr/bin/codesign",
            &[
                "--verify".as_ref(),
                "--deep".as_ref(),
                "--strict".as_ref(),
                app.as_os_str(),
            ],
        )?;
        run(
            "/usr/bin/ditto",
            &[
                app.as_os_str(),
                destination.join("Focus Editor.app").as_os_str(),
            ],
        )
    })();
    let detached = run(
        "/usr/bin/hdiutil",
        &["detach".as_ref(), mount.path().as_os_str()],
    );
    result.and(detached)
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
pub(super) mod tests {
    use super::*;

    pub fn archive(root: &Path, version: &str) -> PathBuf {
        let path = root.join("archive.tar.gz");
        let gzip = flate2::write::GzEncoder::new(
            File::create(&path).unwrap(),
            flate2::Compression::fast(),
        );
        let mut tar = tar::Builder::new(gzip);
        for name in ["focus-editor", "focus-editor-server"] {
            let script = format!(
                "#!/bin/sh\nif [ \"$1\" = --version ]; then echo '{name} {version}'; else printf '%s\\n' \"$PWD\" \"$FOCUS_UPDATE_TEST_INHERITED\" \"$@\" > \"$FOCUS_UPDATE_TEST_OUTPUT\"; fi\n"
            );
            let mut header = tar::Header::new_gnu();
            header.set_size(script.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tar.append_data(&mut header, name, script.as_bytes())
                .unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
        path
    }

    pub fn fixture(root: &Path) -> (PathBuf, Vec<PathBuf>) {
        let directory = root.join("transaction");
        fs::create_dir(&directory).unwrap();
        let targets = vec![root.join("focus-editor"), root.join("focus-editor-server")];
        for target in &targets {
            fs::write(target, b"previous version").unwrap();
        }
        (directory, targets)
    }

    #[test]
    fn staging_preserves_binaries_and_commit_replaces_both() {
        let root = tempfile::tempdir().unwrap();
        let (directory, targets) = fixture(root.path());
        let archive = archive(root.path(), "9.0.0");
        prepare(&directory, targets.clone(), false, &archive, "9.0.0").unwrap();
        for target in &targets {
            assert_eq!(fs::read(target).unwrap(), b"previous version");
        }
        let mut pending = load(&directory).unwrap().unwrap();
        commit(&directory, &mut pending).unwrap();
        for (target, name) in targets.iter().zip(["focus-editor", "focus-editor-server"]) {
            verify_binary(target, name, "9.0.0").unwrap();
        }
        rollback(&pending).unwrap();
        rollback(&pending).unwrap();
        for target in &targets {
            assert_eq!(fs::read(target).unwrap(), b"previous version");
        }
        cleanup(&directory, &pending).unwrap();
        assert!(load(&directory).unwrap().is_none());
    }

    #[test]
    fn interrupted_pair_replacement_recovers_both_originals() {
        let root = tempfile::tempdir().unwrap();
        let (directory, targets) = fixture(root.path());
        prepare(
            &directory,
            targets.clone(),
            false,
            &archive(root.path(), "9.0.0"),
            "9.0.0",
        )
        .unwrap();
        let mut pending = load(&directory).unwrap().unwrap();
        pending.phase = Phase::Applying;
        save(&directory, &pending).unwrap();
        fs::rename(&pending.entries[0].payload, &targets[0]).unwrap();
        let recovered = load(&directory).unwrap().unwrap();
        rollback(&recovered).unwrap();
        for target in targets {
            assert_eq!(fs::read(target).unwrap(), b"previous version");
        }
        cleanup(&directory, &recovered).unwrap();
    }

    #[test]
    fn failed_second_replacement_rolls_back_first() {
        let root = tempfile::tempdir().unwrap();
        let (directory, targets) = fixture(root.path());
        prepare(
            &directory,
            targets.clone(),
            false,
            &archive(root.path(), "9.0.0"),
            "9.0.0",
        )
        .unwrap();
        let mut pending = load(&directory).unwrap().unwrap();
        fs::remove_file(&pending.entries[1].payload).unwrap();
        assert!(commit(&directory, &mut pending).is_err());
        for target in targets {
            assert_eq!(fs::read(target).unwrap(), b"previous version");
        }
        assert!(load(&directory).unwrap().is_none());
    }

    #[test]
    fn changed_installation_is_not_overwritten() {
        let root = tempfile::tempdir().unwrap();
        let (directory, targets) = fixture(root.path());
        prepare(
            &directory,
            targets.clone(),
            false,
            &archive(root.path(), "9.0.0"),
            "9.0.0",
        )
        .unwrap();
        let mut pending = load(&directory).unwrap().unwrap();
        let replacement = root.path().join("manual");
        fs::write(&replacement, b"manual upgrade").unwrap();
        fs::rename(replacement, &targets[1]).unwrap();
        assert!(commit(&directory, &mut pending).is_err());
        assert_eq!(fs::read(&targets[0]).unwrap(), b"previous version");
        assert_eq!(fs::read(&targets[1]).unwrap(), b"manual upgrade");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_targets_are_resolved_without_changing_links() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("custom");
        fs::create_dir(&bin).unwrap();
        let editor = bin.join("arbitrary-editor-name");
        let server = root.path().join("server-target");
        fs::write(&editor, b"old").unwrap();
        fs::write(&server, b"old").unwrap();
        let link = root.path().join("editor-link");
        std::os::unix::fs::symlink(&editor, &link).unwrap();
        std::os::unix::fs::symlink(&server, bin.join("focus-editor-server")).unwrap();
        let (_, targets, bundle) = installation(&link).unwrap();
        assert!(!bundle);
        assert_eq!(
            targets,
            vec![
                editor.canonicalize().unwrap(),
                server.canonicalize().unwrap()
            ]
        );
        let directory = root.path().join("transaction");
        fs::create_dir(&directory).unwrap();
        prepare(
            &directory,
            targets,
            false,
            &archive(root.path(), "9.0.0"),
            "9.0.0",
        )
        .unwrap();
        let mut pending = load(&directory).unwrap().unwrap();
        commit(&directory, &mut pending).unwrap();
        assert!(link.is_symlink());
        assert!(bin.join("focus-editor-server").is_symlink());
        verify_binary(&link, "focus-editor", "9.0.0").unwrap();
        verify_binary(&server, "focus-editor-server", "9.0.0").unwrap();
        cleanup(&directory, &pending).unwrap();
    }

    #[test]
    fn installation_lock_excludes_other_processes() {
        let root = tempfile::tempdir().unwrap();
        let lease = Lock::acquire(root.path()).unwrap();
        assert!(Lock::acquire(root.path()).is_err());
        drop(lease);
        assert!(Lock::acquire(root.path()).is_ok());
    }

    #[test]
    fn wrong_version_never_changes_installation() {
        let root = tempfile::tempdir().unwrap();
        let (directory, targets) = fixture(root.path());
        assert!(
            prepare(
                &directory,
                targets.clone(),
                false,
                &archive(root.path(), "8.0.0"),
                "9.0.0"
            )
            .is_err()
        );
        assert!(load(&directory).unwrap().is_none());
        for target in targets {
            assert_eq!(fs::read(target).unwrap(), b"previous version");
        }
    }

    #[test]
    fn archive_rejects_links_duplicates_and_missing_server() {
        for kind in ["link", "duplicate", "missing"] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("unsafe.tar.gz");
            let gzip = flate2::write::GzEncoder::new(
                File::create(&path).unwrap(),
                flate2::Compression::fast(),
            );
            let mut tar = tar::Builder::new(gzip);
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o755);
            header.set_size(0);
            if kind == "link" {
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_link_name("/outside/installation").unwrap();
            }
            header.set_cksum();
            tar.append_data(&mut header, "focus-editor", io::empty())
                .unwrap();
            if kind == "duplicate" {
                tar.append_data(&mut header, "focus-editor", io::empty())
                    .unwrap();
            }
            tar.into_inner().unwrap().finish().unwrap();
            let unpacked = tempfile::tempdir().unwrap();
            assert!(unpack_linux(&path, unpacked.path()).is_err(), "{kind}");
        }
    }

    #[test]
    fn macos_detaches_after_verification_or_copy_failure() {
        for fail in ["", "/usr/bin/codesign", "/usr/bin/ditto"] {
            let root = tempfile::tempdir().unwrap();
            let mut calls = Vec::new();
            let result =
                unpack_macos_with(Path::new("release.dmg"), root.path(), |program, args| {
                    calls.push((
                        program.to_owned(),
                        args.iter()
                            .map(|s| s.to_string_lossy().into_owned())
                            .collect::<Vec<_>>(),
                    ));
                    if program == fail {
                        Err("simulated failure".into())
                    } else {
                        Ok(())
                    }
                });
            assert_eq!(result.is_err(), !fail.is_empty());
            assert_eq!(calls[0].1[0], "attach");
            assert!(calls[0].1.contains(&"-readonly".to_owned()));
            assert_eq!(calls.last().unwrap().1[0], "detach");
        }
    }
}
