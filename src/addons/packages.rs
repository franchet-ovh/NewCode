//! Validated packages and transactional installation shared by every manager entry point.
use super::installation::load_manifest;
use focus_addon_sdk::{Manifest, Package};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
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

fn lock_publication(addons: &Path, id: &str) -> Result<Lease, String> {
    let locks = addons.join(".package-locks");
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(lease) = Lease::try_acquire(&locks, id, false)? {
            return Ok(lease);
        }
        if Instant::now() >= deadline {
            return Err("Another operation is changing this addon. Retry shortly.".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn legacy_mutation_lock(addons: &Path, id: &str) -> Result<Lease, String> {
    Lease::try_acquire(addons, id, false)?.ok_or_else(|| {
        "An older addon runtime is using this installation. Stop it and retry.".into()
    })
}

fn release_lock(
    addons: &Path,
    id: &str,
    name: &str,
    shared: bool,
) -> Result<Option<Lease>, String> {
    if !focus_addon_sdk::valid_id(id) || !is_release_name(name) {
        return Err("Invalid addon release lock".into());
    }
    // Lease keys use a narrower alphabet than release names.
    let key = name
        .replace('_', "_u")
        .replace('.', "_d")
        .replace('+', "_p");
    // Split long names so the lock filename always fits filesystem limits.
    let (parent, key) = key.split_at(key.len().saturating_sub(200));
    let directory = addons.join(".release-locks").join(id);
    let directory = parent.as_bytes().chunks(200).fold(directory, |path, part| {
        path.join(std::str::from_utf8(part).expect("ASCII release name"))
    });
    Lease::try_acquire(&directory, key, shared)
}

pub(super) struct Binding {
    pub payload: PathBuf,
    pub manifest: Manifest,
    _lease: Lease,
}

#[cfg(test)]
impl Binding {
    pub(super) fn legacy_fixture(directory: &Path, manifest: &Manifest) -> Result<Self, String> {
        Ok(Self {
            payload: directory.to_owned(),
            manifest: manifest.clone(),
            _lease: Lease::acquire(
                directory.parent().ok_or("Missing addon directory")?,
                &manifest.id,
                true,
            )?,
        })
    }
}

pub(super) fn bind(directory: &Path) -> Result<Binding, String> {
    try_bind(directory)?.ok_or_else(|| "Addon installation is being changed. Retry shortly.".into())
}

// Resolve the pointer and acquire the release lease before a writer can change
// the installation. Flat installations retain the original process lease.
pub(super) fn try_bind(directory: &Path) -> Result<Option<Binding>, String> {
    let addons = directory.parent().ok_or("Missing addons directory")?;
    let id = directory
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("Invalid addon directory")?;
    let Some(_publication) = Lease::try_acquire(&addons.join(".package-locks"), id, true)? else {
        return Ok(None);
    };
    let Some(legacy) = Lease::try_acquire(addons, id, true)? else {
        return Ok(None);
    };
    if transaction_path(
        addons
            .parent()
            .ok_or("Missing application data directory")?,
        id,
    )
    .exists()
    {
        return Err(
            "An interrupted installation needs recovery. Rescan installed addons first.".into(),
        );
    }
    if !check_release_directory(directory)? {
        return Err("Addon installation is missing".into());
    }
    let release = current_release(directory)?;
    let (payload, lease) = if let Some(name) = &release {
        let lease =
            release_lock(addons, id, name, true)?.ok_or("Addon release is being removed")?;
        (directory.join(name), lease)
    } else {
        (directory.to_owned(), legacy)
    };
    let manifest = super::installation::load_installed_manifest(directory, &payload)?;
    if manifest.id != id {
        return Err("Addon payload does not match its installation path".into());
    }
    Ok(Some(Binding {
        payload,
        manifest,
        _lease: lease,
    }))
}

fn same_payload(left: &Path, right: &Path) -> Result<bool, String> {
    fn compare(left: &Path, right: &Path) -> std::io::Result<bool> {
        let left_meta = left.symlink_metadata()?;
        let right_meta = match right.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        if left_meta.is_dir() && right_meta.is_dir() {
            let mut count = 0;
            for entry in left.read_dir()? {
                let entry = entry?;
                if !compare(&entry.path(), &right.join(entry.file_name()))? {
                    return Ok(false);
                }
                count += 1;
            }
            return Ok(count == right.read_dir()?.count());
        }
        if !left_meta.is_file()
            || !right_meta.is_file()
            || left_meta.len() != right_meta.len()
            || left_meta.permissions().mode() & 0o111 != right_meta.permissions().mode() & 0o111
        {
            return Ok(false);
        }
        let mut left = BufReader::new(File::open(left)?);
        let mut right = BufReader::new(File::open(right)?);
        loop {
            let a = left.fill_buf()?;
            let b = right.fill_buf()?;
            let count = a.len().min(b.len());
            if a[..count] != b[..count] || (count == 0 && a.len() != b.len()) {
                return Ok(false);
            }
            if count == 0 {
                return Ok(true);
            }
            left.consume(count);
            right.consume(count);
        }
    }

    compare(left, right).map_err(|error| error.to_string())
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
        let id = path
            .file_stem()
            .and_then(|name| name.to_str())
            .ok_or("Invalid addon journal name")?;
        let addons = root.join("addons");
        let Some(_publication) = Lease::try_acquire(&addons.join(".package-locks"), id, false)?
        else {
            continue;
        };
        let Some(_legacy) = Lease::try_acquire(&addons, id, false)? else {
            continue;
        };
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.to_string()),
        };
        let transaction: Transaction = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if transaction.id != id {
            return Err("Addon journal does not match its installation".into());
        }
        let _release = if let Some(switch) = &transaction.switch
            && (!switch.had_release
                || addons
                    .join(&transaction.stage)
                    .join("previous-release")
                    .exists())
        {
            let Some(lease) = release_lock(&addons, id, &switch.next, false)? else {
                continue;
            };
            Some(lease)
        } else {
            None
        };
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
    let _publication = lock_publication(&addons, id)?;
    let _legacy = legacy_mutation_lock(&addons, id)?;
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
    let current = current_release(&target)?;
    let _migration_leases = if current.is_none() {
        lock_releases(&addons, id, &target)?
    } else {
        Vec::new()
    };
    let switch = if let Some(previous) = current {
        let mut added_aliases = Vec::new();
        for alias in &aliases {
            let path = target.join(alias);
            match path.symlink_metadata() {
                Ok(_)
                    if fs::read_link(&path).is_ok_and(|link| link == alias_destination(alias)) => {}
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
        let release = target.join(&version);
        let had_release = check_release_directory(&release)?;
        if had_release && !same_payload(&payload, &release)? {
            return Err(format!(
                "Release {version} already exists with different payload files"
            ));
        }
        if had_release && previous == version && added_aliases.is_empty() {
            let receipt = receipt(root, id).unwrap_or(prepared.receipt);
            return Ok((prepared.manifest, receipt));
        }
        Some(ReleaseSwitch {
            previous,
            had_release,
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
        {
            let old_payload = layout.join(&old_version);
            copy_payload(&target, &old_payload, &previous)?;
            if old_version == version {
                if !same_payload(&payload, &old_payload)? {
                    return Err(format!(
                        "Release {version} already exists with different payload files"
                    ));
                }
                fs::remove_dir_all(old_payload).map_err(|e| e.to_string())?;
            }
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
            if !switch.had_release {
                fs::rename(&payload, release).map_err(|e| e.to_string())?;
            }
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
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReleaseState {
    Default,
    InUse,
    Unused,
    Invalid,
}

pub(super) struct InstalledRelease {
    pub version: String,
    pub state: ReleaseState,
}

fn release_directories(directory: &Path) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(directory).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if let Ok(name) = entry.file_name().into_string()
            && is_release_name(&name)
            && entry.file_type().map_err(|e| e.to_string())?.is_dir()
        {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn lock_releases(addons: &Path, id: &str, directory: &Path) -> Result<Vec<Lease>, String> {
    if !check_release_directory(directory)? {
        return Ok(Vec::new());
    }
    release_directories(directory)?
        .into_iter()
        .map(|name| {
            release_lock(addons, id, &name, false)?
                .ok_or_else(|| format!("Release {} is in use by another workspace", &name[1..]))
        })
        .collect()
}

pub(super) fn inventory(root: &Path, id: &str) -> Result<Vec<InstalledRelease>, String> {
    let addons = root.join("addons");
    let _publication = Lease::acquire(&addons.join(".package-locks"), id, true)?;
    let _legacy = Lease::acquire(&addons, id, true)?;
    let directory = addons.join(id);
    if !check_release_directory(&directory)? || transaction_path(root, id).exists() {
        return Err("The addon installation is missing or needs recovery".into());
    }
    let Some(current) = current_release(&directory)? else {
        let manifest = super::installation::load_package_manifest(&directory, target())?;
        return Ok(vec![InstalledRelease {
            version: manifest.display_version().into_owned(),
            state: ReleaseState::Default,
        }]);
    };
    release_directories(&directory)?
        .into_iter()
        .map(|name| {
            let state = if name == current {
                ReleaseState::Default
            } else if release_lock(&addons, id, &name, false)?.is_none() {
                ReleaseState::InUse
            } else if validate_release(&directory.join(&name), id, &name).is_ok() {
                ReleaseState::Unused
            } else {
                ReleaseState::Invalid
            };
            Ok(InstalledRelease {
                version: name[1..].into(),
                state,
            })
        })
        .collect()
}

pub(super) fn cleanup(root: &Path, id: &str, candidates: &[String]) -> Result<String, String> {
    let addons = root.join("addons");
    let _publication = lock_publication(&addons, id)?;
    let _legacy = legacy_mutation_lock(&addons, id)?;
    if transaction_path(root, id).exists() {
        return Err(
            "An interrupted installation needs recovery. Rescan installed addons first.".into(),
        );
    }
    let directory = addons.join(id);
    if !check_release_directory(&directory)? {
        return Err("Addon installation is missing".into());
    }
    let current =
        current_release(&directory)?.ok_or("This addon uses an unversioned installation")?;
    let stage = staging(root)?;
    let mut removed = 0;
    let mut skipped = Vec::new();
    for version in candidates {
        let name = release_name(version)?;
        let path = directory.join(&name);
        let result = (|| -> Result<(), String> {
            if name == current {
                return Err("now the installed default".into());
            }
            if !check_release_directory(&path)? {
                return Err("already absent".into());
            }
            let _lease = release_lock(&addons, id, &name, false)?.ok_or("in use")?;
            validate_release(&path, id, &name)?;
            fs::rename(path, stage.path().join(name)).map_err(|error| error.to_string())
        })();
        match result {
            Ok(()) => removed += 1,
            Err(reason) => skipped.push(format!("{version} ({reason})")),
        }
    }
    stage.close().map_err(|e| e.to_string())?;
    let mut message = format!("Removed {removed} old releases");
    if !skipped.is_empty() {
        message.push_str(&format!(". Skipped {}", skipped.join(", ")));
    }
    Ok(message)
}

fn validate_release(path: &Path, id: &str, name: &str) -> Result<(), String> {
    let manifest = super::installation::read_package_manifest(path, None, false)?;
    if manifest.id != id || release_name(&manifest.display_version())? != name {
        return Err("Invalid installed release".into());
    }
    Ok(())
}

pub(super) fn uninstall(root: &Path, id: &str) -> Result<(), String> {
    let addons = root.join("addons");
    let _publication = lock_publication(&addons, id)?;
    let _legacy = legacy_mutation_lock(&addons, id)?;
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
    let _releases = lock_releases(&addons, id, &target)?;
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
mod tests;
