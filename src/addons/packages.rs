//! Validated packages and transactional installation shared by every manager entry point.
use super::installation::load_manifest;
use focus_addon_sdk::{Manifest, Package};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::Write,
    os::unix::fs::symlink,
    path::{Component, Path, PathBuf},
};

pub(super) const MAX_ARCHIVE: u64 = 256 * 1024 * 1024;
const MAX_EXPANDED: u64 = 512 * 1024 * 1024;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Receipt {
    pub source: String,
    pub release: Option<String>,
    pub package: Option<Package>,
}
pub(super) struct Prepared {
    pub manifest: Manifest,
    pub receipt: Receipt,
    stage: tempfile::TempDir,
}
pub(super) use focus_addon_support::agent::Lease;
#[derive(Serialize, Deserialize)]
struct Transaction {
    id: String,
    stage: String,
    had_previous: bool,
    had_receipt: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    switch: Option<ReleaseSwitch>,
}

#[derive(Serialize, Deserialize)]
struct ReleaseSwitch {
    previous: String,
    next: String,
    had_release: bool,
    added_aliases: Vec<String>,
}

const CURRENT: &str = ".current";

fn release_name(version: &str) -> Result<String, String> {
    if version.is_empty()
        || version.len() > 200
        || !version
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".+_-".contains(&c))
    {
        return Err("Invalid addon release version".into());
    }
    Ok(format!("v{version}"))
}

fn is_release_name(name: &str) -> bool {
    name.strip_prefix('v')
        .is_some_and(|version| release_name(version).is_ok())
}

fn alias_destination(alias: &str) -> PathBuf {
    Path::new(CURRENT).join(alias)
}

fn valid_alias(alias: &str) -> bool {
    alias != CURRENT
        && Path::new(alias)
            .file_name()
            .is_some_and(|name| name == alias)
}

fn current_release(directory: &Path) -> Result<Option<String>, String> {
    let release = match fs::read_link(directory.join(CURRENT)) {
        Ok(release) => release,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Invalid active addon release: {error}")),
    };
    let release = release
        .to_str()
        .filter(|name| is_release_name(name))
        .ok_or("Invalid active addon release path")?;
    check_release_directory(&directory.join(release))?;
    if !directory.join(release).is_dir() {
        return Err("Active addon release is missing".into());
    }
    Ok(Some(release.to_owned()))
}

fn check_release_directory(path: &Path) -> Result<bool, String> {
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => Err("Addon release path is not a real directory".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.to_string()),
    }
}

pub(super) fn active_payload(directory: &Path) -> Result<PathBuf, String> {
    Ok(match current_release(directory)? {
        Some(release) => directory.join(release),
        None => directory.to_owned(),
    })
}

fn switch_current(directory: &Path, stage: &Path, version: &str) -> Result<(), String> {
    let link = stage.join("current-link");
    if link.symlink_metadata().is_ok() {
        fs::remove_file(&link).map_err(|e| e.to_string())?;
    }
    symlink(version, &link).map_err(|e| e.to_string())?;
    fs::rename(link, directory.join(CURRENT)).map_err(|e| e.to_string())
}

fn aliases_in(payload: &Path) -> Result<Vec<String>, String> {
    fs::read_dir(payload)
        .map_err(|e| e.to_string())?
        .map(|entry| {
            let alias = entry.map_err(|e| e.to_string())?.file_name();
            alias
                .into_string()
                .ok()
                .filter(|alias| valid_alias(alias))
                .ok_or_else(|| "Invalid addon asset name for a versioned installation".into())
        })
        .collect()
}

fn restore_release(directory: &Path, stage: &Path, switch: &ReleaseSwitch) -> Result<(), String> {
    if !is_release_name(&switch.previous)
        || !is_release_name(&switch.next)
        || !switch.added_aliases.iter().all(|name| valid_alias(name))
    {
        return Err("Invalid interrupted addon release switch".into());
    }
    let release = directory.join(&switch.next);
    let backup = stage.join("previous-release");
    if check_release_directory(&backup)? {
        if check_release_directory(&release)? {
            fs::remove_dir_all(&release).map_err(|e| e.to_string())?;
        }
        fs::rename(backup, &release).map_err(|e| e.to_string())?;
    } else if !switch.had_release && check_release_directory(&release)? {
        fs::remove_dir_all(&release).map_err(|e| e.to_string())?;
    }
    switch_current(directory, stage, &switch.previous)?;
    for alias in &switch.added_aliases {
        let path = directory.join(alias);
        if fs::read_link(&path).is_ok_and(|link| link == alias_destination(alias)) {
            fs::remove_file(path).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn transaction_path(root: &Path, id: &str) -> PathBuf {
    root.join("addons/.transactions").join(format!("{id}.json"))
}
fn write_transaction(root: &Path, transaction: &Transaction) -> Result<(), String> {
    let directory = root.join("addons/.transactions");
    directory_checked(root, &directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory).map_err(|e| e.to_string())?;
    file.write_all(&serde_json::to_vec(transaction).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    file.as_file().sync_all().map_err(|e| e.to_string())?;
    file.persist(transaction_path(root, &transaction.id))
        .map_err(|e| e.to_string())?;
    Ok(())
}
fn restore(root: &Path, transaction: &Transaction) -> Result<(), String> {
    if !focus_addon_sdk::valid_id(&transaction.id)
        || !transaction.stage.starts_with(".install-")
        || Path::new(&transaction.stage).components().count() != 1
    {
        return Err("Invalid interrupted addon transaction".into());
    }
    let addons = root.join("addons");
    let stage = addons.join(&transaction.stage);
    let target = addons.join(&transaction.id);
    let backup = stage.join("previous");
    if stage
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
        || target
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err("Interrupted addon transaction contains a symlink".into());
    }
    if let Some(switch) = &transaction.switch {
        restore_release(&target, &stage, switch)?;
    } else if backup.exists() {
        if target.exists() {
            fs::remove_dir_all(&target).map_err(|e| e.to_string())?;
        }
        fs::rename(backup, &target).map_err(|e| e.to_string())?;
    } else if !transaction.had_previous && target.exists() {
        fs::remove_dir_all(&target).map_err(|e| e.to_string())?;
    }
    let receipt = root
        .join("addon-receipts")
        .join(format!("{}.json", transaction.id));
    if transaction.had_receipt {
        fs::copy(stage.join("receipt.previous.json"), receipt).map_err(|e| e.to_string())?;
    } else if receipt.exists() {
        fs::remove_file(receipt).map_err(|e| e.to_string())?;
    }
    fs::remove_file(transaction_path(root, &transaction.id)).map_err(|e| e.to_string())?;
    Ok(())
}
pub(super) fn recover(root: &Path) -> Result<(), String> {
    let directory = root.join("addons/.transactions");
    if !directory.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(directory).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().is_none_or(|s| s != "json") {
            continue;
        }
        let transaction: Transaction =
            serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        let _lease = Lease::acquire(&root.join("addons"), &transaction.id, false)?;
        restore(root, &transaction)?;
        let stage = root.join("addons").join(transaction.stage);
        if stage.is_dir() {
            fs::remove_dir_all(stage).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
fn directory_checked(root: &Path, path: &Path) -> Result<(), String> {
    if path
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err("Addon directory must not be a symlink".into());
    }
    fs::create_dir_all(path).map_err(|e| e.to_string())?;
    if !path
        .canonicalize()
        .map_err(|e| e.to_string())?
        .starts_with(root.canonicalize().map_err(|e| e.to_string())?)
    {
        return Err("Addon directory escapes application data".into());
    }
    Ok(())
}
pub(super) fn target() -> Option<&'static str> {
    target_for(std::env::consts::OS, std::env::consts::ARCH)
}
fn target_for(os: &str, architecture: &str) -> Option<&'static str> {
    match (os, architecture) {
        ("linux", "x86_64") => Some("x86_64-unknown-linux-gnu"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-gnu"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        _ => None,
    }
}
pub(super) fn receipt(root: &Path, id: &str) -> Option<Receipt> {
    serde_json::from_slice(&fs::read(root.join("addon-receipts").join(format!("{id}.json"))).ok()?)
        .ok()
}
fn check_manifest(manifest: &Manifest) -> Result<(), String> {
    if manifest
        .target
        .as_deref()
        .is_some_and(|value| Some(value) != target())
    {
        return Err("This addon package targets a different platform".into());
    }
    Ok(())
}
fn staging(root: &Path) -> Result<tempfile::TempDir, String> {
    fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let addons = root.join("addons");
    directory_checked(root, &addons)?;
    let stage = tempfile::Builder::new()
        .prefix(".install-")
        .tempdir_in(addons)
        .map_err(|e| e.to_string())?;
    fs::create_dir(stage.path().join("payload")).map_err(|e| e.to_string())?;
    Ok(stage)
}
pub(super) fn prepare_local(root: &Path, source: &Path) -> Result<Prepared, String> {
    let directory = active_payload(source.parent().ok_or("Missing addon directory")?)?;
    let manifest =
        load_manifest(&directory.join(source.file_name().ok_or("Missing addon manifest name")?))?;
    prepare_directory(root, &directory, manifest)
}

pub(super) fn prepare_directory(
    root: &Path,
    source: &Path,
    manifest: Manifest,
) -> Result<Prepared, String> {
    check_manifest(&manifest)?;
    let stage = staging(root)?;
    copy_payload(source, &stage.path().join("payload"), &manifest)?;
    Ok(Prepared {
        manifest,
        receipt: Receipt {
            source: "local".into(),
            release: None,
            package: None,
        },
        stage,
    })
}

fn copy_payload(source: &Path, destination: &Path, manifest: &Manifest) -> Result<(), String> {
    let mut assets = HashSet::from([manifest.executable.clone(), manifest.icon.clone()]);
    for optional in ["addon.toml", "LICENSE", "THIRD_PARTY_NOTICES.txt"] {
        if source.join(optional).is_file() {
            assets.insert(optional.into());
        }
    }
    let canonical_source = source.canonicalize().map_err(|e| e.to_string())?;
    for relative in assets {
        let input = source.join(&relative);
        if !input
            .symlink_metadata()
            .map_err(|e| e.to_string())?
            .is_file()
            || !input
                .canonicalize()
                .map_err(|e| e.to_string())?
                .starts_with(&canonical_source)
        {
            return Err("Addon assets must be regular files within the package".into());
        }
        let output = destination.join(relative);
        fs::create_dir_all(output.parent().unwrap()).map_err(|e| e.to_string())?;
        fs::copy(input, output).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(super) fn prepare_archive(
    root: &Path,
    path: &Path,
    expected: Option<(&Package, &str)>,
) -> Result<Prepared, String> {
    prepare_archive_for_target(root, path, expected, target())
}

pub(super) fn prepare_archive_for_target(
    root: &Path,
    path: &Path,
    expected: Option<(&Package, &str)>,
    target: Option<&str>,
) -> Result<Prepared, String> {
    if fs::metadata(path).map_err(|e| e.to_string())?.len() > MAX_ARCHIVE {
        return Err("Addon archive exceeds size limit".into());
    }
    if let Some((package, _)) = expected {
        let bytes = fs::read(path).map_err(|e| e.to_string())?;
        let hash = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        if bytes.len() as u64 != package.size || !hash.eq_ignore_ascii_case(&package.sha256) {
            return Err("Addon archive checksum or size does not match the catalog".into());
        }
    }
    let stage = staging(root)?;
    let payload = stage.path().join("payload");
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let mut total = 0u64;
    let mut names = HashSet::new();
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let name = entry.path().map_err(|e| e.to_string())?.into_owned();
        if name.as_os_str().is_empty()
            || !name.components().all(|c| matches!(c, Component::Normal(_)))
            || !entry.header().entry_type().is_file()
            || !names.insert(name.clone())
            || names.len() > 64
        {
            return Err(
                "Addon archive contains unsafe paths, links, duplicate, or excessive entries"
                    .into(),
            );
        }
        let size = entry.size();
        total = total
            .checked_add(size)
            .filter(|v| *v <= MAX_EXPANDED)
            .ok_or("Expanded addon exceeds size limit")?;
        let output = payload.join(&name);
        fs::create_dir_all(output.parent().unwrap()).map_err(|e| e.to_string())?;
        let mut file = File::create(output).map_err(|e| e.to_string())?;
        let copied = std::io::copy(&mut entry, &mut file).map_err(|e| e.to_string())?;
        if copied != size {
            return Err("Incomplete addon archive".into());
        }
    }
    let manifest = super::installation::load_package_manifest(&payload, target)?;
    let allowed: HashSet<_> = [
        PathBuf::from("addon.toml"),
        manifest.executable.clone(),
        manifest.icon.clone(),
        "LICENSE".into(),
        "THIRD_PARTY_NOTICES.txt".into(),
    ]
    .into_iter()
    .collect();
    if names.iter().any(|name| !allowed.contains(name)) {
        return Err("Addon archive includes unexpected files".into());
    }
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        payload.join(&manifest.executable),
        fs::Permissions::from_mode(0o755),
    )
    .map_err(|e| e.to_string())?;
    let receipt = if let Some((package, release)) = expected {
        if manifest.id != package.id
            || manifest.version != package.version
            || manifest.local_build.is_some()
            || manifest.protocol != package.protocol
            || manifest.editor_version_req != package.editor_version_req
            || manifest.target.as_deref() != Some(&package.target)
        {
            return Err("Addon manifest does not match the release catalog".into());
        }
        Receipt {
            source: "official".into(),
            release: Some(release.into()),
            package: Some(package.clone()),
        }
    } else {
        Receipt {
            source: "local".into(),
            release: None,
            package: None,
        }
    };
    Ok(Prepared {
        manifest,
        receipt,
        stage,
    })
}

impl Prepared {
    pub(super) fn payload(&self) -> PathBuf {
        self.stage.path().join("payload")
    }
}
pub(super) fn commit(root: &Path, prepared: Prepared) -> Result<(Manifest, Receipt), String> {
    let id = &prepared.manifest.id;
    let addons = root.join("addons");
    let _lease = Lease::acquire(&addons, id, false)?;
    if transaction_path(root, id).exists() {
        return Err(
            "An interrupted installation needs recovery. Rescan installed addons first.".into(),
        );
    }
    let target = addons.join(id);
    if target
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err("Addon installation must not be a symlink".into());
    }
    let version = release_name(&prepared.manifest.display_version())?;
    let stage = prepared.stage.path();
    let payload = prepared.payload();
    let aliases = aliases_in(&payload)?;
    if aliases.contains(&version) {
        return Err("Addon asset conflicts with its release directory".into());
    }
    let switch = if let Some(previous) = current_release(&target)? {
        let mut added_aliases = Vec::new();
        for alias in &aliases {
            let path = target.join(alias);
            match path.symlink_metadata() {
                Ok(_)
                    if fs::read_link(&path).is_ok_and(|link| link == alias_destination(alias)) =>
                {
                    ()
                }
                Ok(_) => {
                    return Err(format!(
                        "Addon asset conflicts with installed path: {alias}"
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    added_aliases.push(alias.clone())
                }
                Err(error) => return Err(error.to_string()),
            }
        }
        Some(ReleaseSwitch {
            previous,
            had_release: check_release_directory(&target.join(&version))?,
            next: version.clone(),
            added_aliases,
        })
    } else {
        let layout = stage.join("layout");
        fs::create_dir(&layout).map_err(|e| e.to_string())?;
        symlink(&version, layout.join(CURRENT)).map_err(|e| e.to_string())?;
        for alias in &aliases {
            symlink(alias_destination(alias), layout.join(alias)).map_err(|e| e.to_string())?;
        }
        if target.is_dir()
            && let Ok(previous) =
                super::installation::load_package_manifest(&target, self::target())
            && previous.id == *id
            && let Ok(old_version) = release_name(&previous.display_version())
            && old_version != version
        {
            copy_payload(&target, &layout.join(old_version), &previous)?;
        }
        fs::rename(&payload, layout.join(&version)).map_err(|e| e.to_string())?;
        None
    };
    let journal = Transaction {
        id: id.clone(),
        stage: prepared
            .stage
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        had_previous: target.exists(),
        had_receipt: root
            .join("addon-receipts")
            .join(format!("{id}.json"))
            .is_file(),
        switch,
    };
    if journal.had_receipt {
        fs::copy(
            root.join("addon-receipts").join(format!("{id}.json")),
            prepared.stage.path().join("receipt.previous.json"),
        )
        .map_err(|e| e.to_string())?;
    }
    write_transaction(root, &journal)?;
    let result = (|| -> Result<(), String> {
        if let Some(switch) = &journal.switch {
            let release = target.join(&version);
            if switch.had_release {
                fs::rename(&release, stage.join("previous-release")).map_err(|e| e.to_string())?;
            }
            fs::rename(&payload, release).map_err(|e| e.to_string())?;
            for alias in &switch.added_aliases {
                symlink(alias_destination(alias), target.join(alias)).map_err(|e| e.to_string())?;
            }
            switch_current(&target, stage, &version)?;
        } else {
            if journal.had_previous {
                fs::rename(&target, stage.join("previous")).map_err(|e| e.to_string())?;
            }
            fs::rename(stage.join("layout"), &target).map_err(|e| e.to_string())?;
        }
        let receipts = root.join("addon-receipts");
        directory_checked(root, &receipts)?;
        let mut file = tempfile::NamedTempFile::new_in(&receipts).map_err(|e| e.to_string())?;
        file.write_all(&serde_json::to_vec(&prepared.receipt).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        file.as_file().sync_all().map_err(|e| e.to_string())?;
        file.persist(receipts.join(format!("{id}.json")))
            .map_err(|e| e.to_string())?;
        fs::remove_file(transaction_path(root, id)).map_err(|e| e.to_string())?;
        Ok(())
    })();
    if let Err(error) = result {
        if let Err(rollback) = restore(root, &journal) {
            let retained = prepared.stage.keep();
            return Err(format!(
                "{error}; rollback pending at {}: {rollback}",
                retained.display()
            ));
        }
        return Err(error);
    }
    // Remove compatibility links for assets that the new release no longer ships.
    if let Ok(entries) = fs::read_dir(&target) {
        for entry in entries.flatten() {
            if let Some(alias) = entry.file_name().to_str().filter(|name| valid_alias(name))
                && fs::read_link(entry.path()).is_ok_and(|link| link == alias_destination(alias))
                && !entry.path().exists()
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    Ok((prepared.manifest, prepared.receipt))
}
pub(super) fn uninstall(root: &Path, id: &str) -> Result<(), String> {
    let addons = root.join("addons");
    let _lease = Lease::acquire(&addons, id, false)?;
    if transaction_path(root, id).exists() {
        return Err(
            "An interrupted installation needs recovery. Rescan installed addons first.".into(),
        );
    }
    let target = addons.join(id);
    let stage = staging(root)?;
    let saved = stage.path().join("previous");
    if target
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err("Addon installation must not be a symlink".into());
    }
    let existed = target.exists();
    if existed {
        fs::rename(&target, &saved).map_err(|e| e.to_string())?;
    }
    let result = (|| -> Result<(), String> {
        let receipt = root.join("addon-receipts").join(format!("{id}.json"));
        if receipt.exists() {
            fs::rename(receipt, stage.path().join("receipt.json")).map_err(|e| e.to_string())?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        let rollback = (|| -> Result<(), std::io::Error> {
            if existed {
                fs::rename(saved, target)?;
            }
            Ok(())
        })();
        if let Err(rollback) = rollback {
            let retained = stage.keep();
            return Err(format!(
                "{error}; retained files at {}: {rollback}",
                retained.display()
            ));
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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
                let section =
                    binary.add_section(segment.to_vec(), section.to_vec(), SectionKind::Data);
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
            let prepared = prepare_archive_for_target(
                root.path(),
                payload.path(),
                None,
                Some(requested_target),
            )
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
                prepare_archive_for_target(
                    root.path(),
                    payload.path(),
                    None,
                    Some(requested_target)
                )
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
            super::super::installation::load_installed_manifest(&directory)
                .unwrap()
                .version,
            "0.8.4"
        );

        fs::write(three.path().join("program"), "rebuilt").unwrap();
        install(root.path(), three.path());
        assert_eq!(
            fs::read_to_string(directory.join("program")).unwrap(),
            "rebuilt"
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

            let active = super::super::installation::load_installed_manifest(&directory).unwrap();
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
            .contains("in use")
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
}
