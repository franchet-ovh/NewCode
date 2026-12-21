use super::*;
#[test]
fn native_platforms_select_matching_addon_targets() {
    for (os, arch, expected) in [
        ("linux", "x86_64", "x86_64-unknown-linux-gnu"),
        ("linux", "aarch64", "aarch64-unknown-linux-gnu"),
        ("macos", "x86_64", "x86_64-apple-darwin"),
        ("macos", "aarch64", "aarch64-apple-darwin"),
    ] {
        assert_eq!(target_for(os, arch), Some(expected));
    }
    assert_eq!(target_for("macos", "unknown"), None);
}

fn source(version: &str) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("addon.toml"),format!("category='Test'\nid='fixture'\nname='Fixture'\nversion='{version}'\nprotocol=1\nexecutable='program'\nicon='icon.png'\ntarget='{}'\n",target().unwrap())).unwrap();
    fs::write(directory.path().join("program"), version).unwrap();
    fs::write(directory.path().join("icon.png"), "icon").unwrap();
    directory
}
fn install(root: &Path, source: &Path) {
    commit(
        root,
        prepare_local(root, &source.join("addon.toml")).unwrap(),
    )
    .unwrap();
}
fn archive(source: &Path, extra: Option<(&str, tar::EntryType)>) -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().unwrap();
    let encoder =
        flate2::write::GzEncoder::new(file.reopen().unwrap(), flate2::Compression::default());
    let mut archive = tar::Builder::new(encoder);
    for name in ["addon.toml", "program", "icon.png"] {
        if name == "addon.toml" && !source.join(name).exists() {
            continue;
        }
        archive
            .append_path_with_name(source.join(name), name)
            .unwrap();
    }
    if let Some((name, kind)) = extra {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(0);
        header.set_mode(0o755);
        if kind.is_symlink() {
            header.set_link_name("/outside").unwrap();
        }
        let bytes = header.as_mut_bytes();
        bytes[..100].fill(0);
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        header.set_cksum();
        archive.append(&header, &[][..]).unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap();
    file
}
#[test]
fn embedded_addon_archives_load_for_the_requested_target_without_execution() {
    use object::{Architecture, BinaryFormat, Endianness, SectionKind, write::Object};
    let root = tempfile::tempdir().unwrap();
    for (format, segment, section, requested_target) in [
        (
            BinaryFormat::Elf,
            &b""[..],
            &b".focus_addon"[..],
            "aarch64-unknown-linux-musl",
        ),
        (
            BinaryFormat::MachO,
            &b"__DATA"[..],
            &b"__focus_addon"[..],
            "aarch64-apple-darwin",
        ),
    ] {
        let directory = source("1.2.3");
        let path = directory.path();
        let definition = path.join("addon.toml");
        let manifest = fs::read_to_string(&definition).unwrap();
        let mut metadata: Manifest = toml::from_str(&manifest).unwrap();
        metadata.target = Some(requested_target.into());
        let encode = |payload: &[u8]| {
            let mut binary = Object::new(format, Architecture::Aarch64, Endianness::Little);
            let section = binary.add_section(segment.to_vec(), section.to_vec(), SectionKind::Data);
            binary.append_section_data(section, payload, 1);
            fs::write(path.join("program"), binary.write().unwrap()).unwrap();
        };
        let info = serde_json::json!({"schema":1,"manifest":metadata});
        encode(info.to_string().as_bytes());
        // A legacy manifest with conflicting metadata is rejected.
        let conflicting = manifest
            .replace(target().unwrap(), requested_target)
            .replace("1.2.3", "1.2.4");
        fs::write(&definition, conflicting).unwrap();
        assert!(
            super::super::installation::load_package_manifest(path, Some(requested_target))
                .unwrap_err()
                .contains("does not match addon.toml")
        );
        fs::remove_file(&definition).unwrap();

        let payload = archive(path, None);
        let prepared =
            prepare_archive_for_target(root.path(), payload.path(), None, Some(requested_target))
                .unwrap();
        assert_eq!(prepared.manifest.version, "1.2.3");
        assert!(!prepared.payload().join("addon.toml").exists());
        assert!(
            prepare_archive_for_target(
                root.path(),
                payload.path(),
                None,
                Some("x86_64-unknown-linux-gnu")
            )
            .err()
            .unwrap()
            .contains("different platform")
        );

        encode(b"damaged metadata");
        let payload = archive(path, None);
        assert!(
            prepare_archive_for_target(root.path(), payload.path(), None, Some(requested_target))
                .err()
                .unwrap()
                .contains("Invalid embedded addon metadata")
        );
    }
}

#[test]
fn install_update_and_uninstall_preserve_data() {
    let root = tempfile::tempdir().unwrap();
    let one = source("1");
    install(root.path(), one.path());
    let state = root
        .path()
        .join("workspaces/workspace-a/addon-data/fixture/state.json");
    fs::create_dir_all(state.parent().unwrap()).unwrap();
    fs::write(&state, "keep").unwrap();
    let obsolete = root.path().join("addon-data/fixture/state.json");
    fs::create_dir_all(obsolete.parent().unwrap()).unwrap();
    fs::write(&obsolete, "unused").unwrap();
    let two = source("2");
    install(root.path(), two.path());
    assert_eq!(
        fs::read_to_string(root.path().join("addons/fixture/program")).unwrap(),
        "2"
    );
    assert_eq!(fs::read_to_string(&state).unwrap(), "keep");
    uninstall(root.path(), "fixture").unwrap();
    assert!(!root.path().join("addons/fixture").exists());
    assert_eq!(fs::read_to_string(&state).unwrap(), "keep");
    assert_eq!(fs::read_to_string(&obsolete).unwrap(), "unused");
    install(root.path(), two.path());
    uninstall(root.path(), "fixture").unwrap();
    assert_eq!(fs::read_to_string(&state).unwrap(), "keep");
}
#[test]
fn upgrading_a_flat_install_keeps_both_releases_and_switches_the_active_link() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("addons/fixture");
    let flat = source("0.8.2");
    fs::create_dir_all(directory.parent().unwrap()).unwrap();
    fs::create_dir(&directory).unwrap();
    for entry in fs::read_dir(flat.path()).unwrap().flatten() {
        fs::rename(entry.path(), directory.join(entry.file_name())).unwrap();
    }
    let two = source("0.8.3");
    install(root.path(), two.path());
    assert_eq!(
        fs::read_link(directory.join(CURRENT)).unwrap(),
        Path::new("v0.8.3")
    );
    assert_eq!(
        fs::read_link(directory.join("program")).unwrap(),
        Path::new(".current/program")
    );
    assert_eq!(
        fs::read_to_string(directory.join("v0.8.2/program")).unwrap(),
        "0.8.2"
    );
    assert_eq!(
        fs::read_to_string(directory.join("program")).unwrap(),
        "0.8.3"
    );

    let three = source("0.8.4");
    install(root.path(), three.path());
    assert_eq!(
        fs::read_to_string(directory.join("v0.8.3/program")).unwrap(),
        "0.8.3"
    );
    assert_eq!(
        fs::read_to_string(directory.join("program")).unwrap(),
        "0.8.4"
    );
    assert_eq!(
        super::super::installation::load_installed_manifest(
            &directory,
            &active_payload(&directory).unwrap()
        )
        .unwrap()
        .version,
        "0.8.4"
    );

    install(root.path(), three.path());
    fs::write(three.path().join("program"), "rebuilt").unwrap();
    let conflict = prepare_local(root.path(), &three.path().join("addon.toml")).unwrap();
    assert!(
        commit(root.path(), conflict)
            .unwrap_err()
            .contains("different payload")
    );
    assert_eq!(
        fs::read_to_string(directory.join("program")).unwrap(),
        "0.8.4"
    );
    assert_eq!(
        fs::read_to_string(directory.join("v0.8.3/program")).unwrap(),
        "0.8.3"
    );
}

#[test]
fn interrupted_release_switch_restores_active_links_and_receipt() {
    let root = tempfile::tempdir().unwrap();
    let one = source("1");
    install(root.path(), one.path());
    let target = root.path().join("addons/fixture");
    let prepared = prepare_local(root.path(), &source("2").path().join("addon.toml")).unwrap();
    let stage = prepared.stage.path();
    let transaction = Transaction {
        id: "fixture".into(),
        stage: stage.file_name().unwrap().to_string_lossy().into(),
        had_previous: true,
        had_receipt: true,
        switch: Some(ReleaseSwitch {
            previous: "v1".into(),
            next: "v2".into(),
            had_release: false,
            added_aliases: vec!["new-icon.png".into()],
        }),
    };
    let receipt = root.path().join("addon-receipts/fixture.json");
    let old_receipt = fs::read(&receipt).unwrap();
    fs::copy(&receipt, stage.join("receipt.previous.json")).unwrap();
    write_transaction(root.path(), &transaction).unwrap();
    fs::rename(prepared.payload(), target.join("v2")).unwrap();
    symlink(".current/new-icon.png", target.join("new-icon.png")).unwrap();
    switch_current(&target, stage, "v2").unwrap();
    fs::write(&receipt, "interrupted receipt").unwrap();
    let _ = prepared.stage.keep();

    recover(root.path()).unwrap();
    assert_eq!(
        fs::read_link(target.join(CURRENT)).unwrap(),
        Path::new("v1")
    );
    assert_eq!(fs::read_to_string(target.join("program")).unwrap(), "1");
    assert!(!target.join("v2").exists());
    assert!(target.join("new-icon.png").symlink_metadata().is_err());
    assert_eq!(fs::read(receipt).unwrap(), old_receipt);
}

#[test]
fn timestamped_builds_of_the_same_version_install_as_distinct_releases() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("addons/fixture");
    let fixture = source("0.8.2");
    let manifest = fixture.path().join("addon.toml");
    let base_definition = fs::read_to_string(&manifest).unwrap();
    for timestamp in ["20261208T143052123456Z", "20261208T143053123456Z"] {
        fs::write(
            &manifest,
            format!("{base_definition}\nlocal_build='{timestamp}'\n"),
        )
        .unwrap();
        fs::write(fixture.path().join("program"), timestamp).unwrap();
        install(root.path(), fixture.path());

        let active = super::super::installation::load_installed_manifest(
            &directory,
            &active_payload(&directory).unwrap(),
        )
        .unwrap();
        assert_eq!(active.version, "0.8.2");
        assert_eq!(active.display_version(), format!("0.8.2+local.{timestamp}"));
        assert_eq!(
            fs::read_to_string(directory.join("program")).unwrap(),
            timestamp
        );
    }
    assert!(
        directory
            .join("v0.8.2+local.20261208T143052123456Z/program")
            .is_file()
    );
}

#[test]
fn failed_update_restores_previous_package() {
    let root = tempfile::tempdir().unwrap();
    let one = source("1");
    install(root.path(), one.path());
    fs::remove_dir_all(root.path().join("addon-receipts")).unwrap();
    fs::write(root.path().join("addon-receipts"), "blocked").unwrap();
    let two = source("2");
    assert!(
        commit(
            root.path(),
            prepare_local(root.path(), &two.path().join("addon.toml")).unwrap()
        )
        .is_err()
    );
    assert_eq!(
        fs::read_to_string(root.path().join("addons/fixture/program")).unwrap(),
        "1"
    );
}
#[test]
fn interrupted_swap_is_recovered() {
    let root = tempfile::tempdir().unwrap();
    let one = source("1");
    install(root.path(), one.path());
    let stage = staging(root.path()).unwrap();
    let transaction = Transaction {
        id: "fixture".into(),
        stage: stage.path().file_name().unwrap().to_string_lossy().into(),
        had_previous: true,
        had_receipt: true,
        switch: None,
    };
    fs::copy(
        root.path().join("addon-receipts/fixture.json"),
        stage.path().join("receipt.previous.json"),
    )
    .unwrap();
    write_transaction(root.path(), &transaction).unwrap();
    fs::rename(
        root.path().join("addons/fixture"),
        stage.path().join("previous"),
    )
    .unwrap();
    let _ = stage.keep();
    recover(root.path()).unwrap();
    assert_eq!(
        fs::read_to_string(root.path().join("addons/fixture/program")).unwrap(),
        "1"
    );
    assert!(!transaction_path(root.path(), "fixture").exists());
}
#[test]
fn active_process_lease_blocks_replacement() {
    let root = tempfile::tempdir().unwrap();
    let one = source("1");
    install(root.path(), one.path());
    let _running = Lease::acquire(&root.path().join("addons"), "fixture", true).unwrap();
    assert!(
        commit(
            root.path(),
            prepare_local(root.path(), &one.path().join("addon.toml")).unwrap()
        )
        .unwrap_err()
        .contains("older addon runtime")
    );
}
#[test]
fn python_release_packages_install_through_the_manager() {
    let release = tempfile::tempdir().unwrap();
    let source = source("1.0.0");
    let definition = release.path().join("addons/fixture");
    let stage = release.path().join("build/addons/fixture");
    fs::create_dir_all(&definition).unwrap();
    fs::create_dir_all(&stage).unwrap();
    fs::copy(
        source.path().join("addon.toml"),
        definition.join("addon.toml"),
    )
    .unwrap();
    for name in ["addon.toml", "program", "icon.png"] {
        fs::copy(source.path().join(name), stage.join(name)).unwrap();
    }
    for name in ["LICENSE", "THIRD_PARTY_NOTICES.txt"] {
        fs::write(stage.join(name), "release notice").unwrap();
    }
    fs::write(
        release.path().join("Cargo.toml"),
        "[package]\nversion='1.0.0'\n",
    )
    .unwrap();
    let result = std::process::Command::new("python3")
        .args(["-c", "import sys; from pathlib import Path; sys.path.insert(0, sys.argv[1]); from addon_release import package_addons; root=Path(sys.argv[2]); package_addons(root/'build', root/'dist', 'release/v1', sys.argv[3], root)"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/release"))
        .arg(release.path())
        .arg(target().unwrap())
        .output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let index = fs::read_dir(release.path().join("dist"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|v| v == "json"))
        .unwrap();
    let catalog: focus_addon_sdk::Catalog =
        serde_json::from_slice(&fs::read(index).unwrap()).unwrap();
    catalog.validate().unwrap();
    let package = &catalog.packages[0];
    let root = tempfile::tempdir().unwrap();
    let prepared = prepare_archive(
        root.path(),
        &release.path().join("dist").join(&package.archive),
        Some((package, &catalog.release)),
    )
    .unwrap();
    commit(root.path(), prepared).unwrap();
    assert_eq!(
        fs::read_to_string(root.path().join("addons/fixture/program")).unwrap(),
        "1.0.0"
    );
    assert_eq!(
        receipt(root.path(), "fixture").unwrap().release.as_deref(),
        Some("release/v1")
    );
}
#[test]
fn unsafe_archives_and_checksum_mismatches_are_rejected() {
    let root = tempfile::tempdir().unwrap();
    let source = source("1");
    for extra in [
        ("../escape", tar::EntryType::Regular),
        ("link", tar::EntryType::Symlink),
        ("state.json", tar::EntryType::Regular),
    ] {
        let archive = archive(source.path(), Some(extra));
        assert!(prepare_archive(root.path(), archive.path(), None).is_err());
    }
    let file = archive(source.path(), None);
    let package = Package {
        category: String::new(),
        background_agents: false,
        id: "fixture".into(),
        name: "Fixture".into(),
        description: String::new(),
        publisher: String::new(),
        version: "1".into(),
        protocol: 1,
        editor_version_req: None,
        target: target().unwrap().into(),
        archive: "fixture.tar.gz".into(),
        source_release: None,
        size: file.as_file().metadata().unwrap().len(),
        sha256: "0".repeat(64),
    };
    assert!(
        prepare_archive(root.path(), file.path(), Some((&package, "v1")))
            .err()
            .unwrap()
            .contains("checksum")
    );
    let mut package = package;
    package.sha256 = Sha256::digest(fs::read(file.path()).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let prepared = prepare_archive(root.path(), file.path(), Some((&package, "v1"))).unwrap();
    assert_eq!(prepared.receipt.release.as_deref(), Some("v1"));
}

#[test]
fn cleanup_and_uninstall_respect_workspace_release_leases() {
    let root = tempfile::tempdir().unwrap();
    let one = source("1");
    let two = source("2");
    install(root.path(), one.path());
    let directory = root.path().join("addons/fixture");
    let old = bind(&directory).unwrap();
    install(root.path(), two.path());
    let new = bind(&directory).unwrap();
    assert_eq!(old.manifest.version, "1");
    assert_eq!(new.manifest.version, "2");
    assert_eq!(
        fs::read_to_string(old.payload.join("program")).unwrap(),
        "1"
    );
    let releases = inventory(root.path(), "fixture").unwrap();
    assert!(releases[0].state == ReleaseState::InUse);
    assert!(releases[1].state == ReleaseState::Default);
    let versions = ["1".into(), "2".into()];
    let summary = cleanup(root.path(), "fixture", &versions).unwrap();
    assert!(summary.contains("1 (in use)"));
    assert!(summary.contains("2 (now the installed default)"));
    assert!(uninstall(root.path(), "fixture").is_err());
    drop(old);
    assert!(
        cleanup(root.path(), "fixture", &versions)
            .unwrap()
            .contains("Removed 1")
    );
    assert!(!directory.join("v1").exists());
    assert!(uninstall(root.path(), "fixture").is_err());
    drop(new);
    uninstall(root.path(), "fixture").unwrap();
}
