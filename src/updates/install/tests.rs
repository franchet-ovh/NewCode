use super::*;

pub fn archive(root: &Path, version: &str) -> PathBuf {
    let path = root.join("archive.tar.gz");
    let gzip =
        flate2::write::GzEncoder::new(File::create(&path).unwrap(), flate2::Compression::fast());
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

fn append_macos_entry(
    tar: &mut tar::Builder<impl Write>,
    path: &str,
    kind: tar::EntryType,
    size: u64,
    data: &[u8],
) {
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(kind);
    header.set_size(size);
    header.set_mode(0o7777);
    if kind.is_symlink() || kind.is_hard_link() {
        header.set_link_name("LICENSE").unwrap();
    }
    // Write the path bytes directly so unsafe paths reach the extractor.
    header.as_ustar_mut().unwrap().name[..path.len()].copy_from_slice(path.as_bytes());
    header.set_cksum();
    tar.append(&header, data).unwrap();
}

#[test]
fn macos_extracts_expected_bundle_and_rejects_unsafe_entries() {
    use std::os::unix::fs::PermissionsExt;
    use tar::EntryType;

    for (extra, missing) in [
        (None, false),
        (None, true),
        (Some(("LICENSE", EntryType::Regular, 0)), false),
        (Some(("../escape", EntryType::Regular, 0)), false),
        (Some(("/LICENSE", EntryType::Regular, 0)), false),
        (
            Some(("Focus Editor.app/../LICENSE", EntryType::Regular, 0)),
            false,
        ),
        (Some(("LICENSE", EntryType::Symlink, 0)), false),
        (Some(("LICENSE", EntryType::Link, 0)), false),
        (Some(("LICENSE", EntryType::XHeader, 0)), false),
        (
            Some(("LICENSE", EntryType::Regular, 1024 * 1024 * 1024 + 1)),
            false,
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("release.tar.gz");
        let gzip = flate2::write::GzEncoder::new(
            File::create(&path).unwrap(),
            flate2::Compression::fast(),
        );
        let mut tar = tar::Builder::new(gzip);
        if let Some((name, kind, size)) = extra {
            append_macos_entry(&mut tar, name, kind, size, b"");
        }
        for directory in MACOS_DIRECTORIES {
            append_macos_entry(
                &mut tar,
                &format!("{directory}/"),
                EntryType::Directory,
                0,
                b"",
            );
        }
        for file in MACOS_FILES.iter().skip(usize::from(missing)) {
            append_macos_entry(&mut tar, file, EntryType::Regular, 7, b"fixture");
        }
        tar.into_inner().unwrap().finish().unwrap();
        let unpacked = tempfile::tempdir().unwrap();
        let result = extract_macos(&path, unpacked.path());
        if extra.is_some() || missing {
            assert!(result.is_err(), "{extra:?}, missing: {missing}");
        } else {
            result.unwrap();
            let editor = unpacked.path().join(MACOS_FILES[0]);
            assert_eq!(fs::read(&editor).unwrap(), b"fixture");
            assert_eq!(
                fs::metadata(editor).unwrap().permissions().mode() & 0o7777,
                0o755
            );
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_packaged_bundle_can_be_installed_updated_and_rolled_back() {
    let root = tempfile::tempdir().unwrap();
    let version = env!("CARGO_PKG_VERSION");
    for name in ["focus-editor", "focus-editor-server"] {
        let source = root.path().join(format!("{name}.c"));
        fs::write(
            &source,
            format!("#include <stdio.h>\nint main(void) {{ puts(\"{name} {version}\"); }}\n"),
        )
        .unwrap();
        command(
            "/usr/bin/cc",
            &[
                source.as_os_str(),
                "-o".as_ref(),
                root.path().join(name).as_os_str(),
            ],
        )
        .unwrap();
    }

    let stage = root.path().join("stage");
    fs::create_dir(&stage).unwrap();
    let archive = root.path().join("release.tar.gz");
    command(
        "/usr/bin/env",
        &[
            "python3".as_ref(),
            "-c".as_ref(),
            "import sys; from pathlib import Path; sys.path.insert(0, 'scripts/release'); from package import package_macos; package_macos(*map(Path, sys.argv[1:]))".as_ref(),
            root.path().join("focus-editor").as_os_str(),
            archive.as_os_str(),
            stage.as_os_str(),
        ],
    )
    .unwrap();

    let installed = root.path().join("installed");
    fs::create_dir(&installed).unwrap();
    unpack_macos(&archive, &installed).unwrap();
    let app = installed.join("Focus Editor.app");
    let marker = app.join("original-installation");
    fs::write(&marker, "").unwrap();
    let transaction = root.path().join("transaction");
    fs::create_dir(&transaction).unwrap();
    prepare(&transaction, vec![app.clone()], true, &archive, version).unwrap();
    assert!(marker.exists());
    let mut pending = load(&transaction).unwrap().unwrap();
    commit(&transaction, &mut pending).unwrap();
    assert!(!marker.exists());
    for name in ["focus-editor", "focus-editor-server"] {
        verify_binary(&app.join("Contents/MacOS").join(name), name, version).unwrap();
    }
    rollback(&pending).unwrap();
    assert!(marker.exists());
    cleanup(&transaction, &pending).unwrap();
}
