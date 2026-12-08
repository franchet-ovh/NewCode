use super::*;
use object::{Object, ObjectSection};
use std::fs::{self, File};
use std::io::Read;
use std::path::Component;

const MAX_MANIFEST: usize = 64 * 1024;

pub(super) fn load_manifest(path: &Path) -> Result<Manifest, String> {
    load_manifest_for_target(path, packages::target())
}

pub(super) fn load_manifest_for_target(
    path: &Path,
    target: Option<&str>,
) -> Result<Manifest, String> {
    let directory = path.parent().ok_or("Missing addon directory")?;
    let metadata = fs::metadata(path).map_err(|e| e.to_string())?;
    if metadata.len() > MAX_MANIFEST as u64 {
        return Err("Addon manifest is too large".into());
    }
    let mut legacy: Manifest =
        toml::from_str(&fs::read_to_string(path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    validate_manifest(directory, &legacy, target)?;
    if let Some(embedded) = embedded_manifest(&directory.join(&legacy.executable))? {
        validate_manifest(directory, &embedded, target)?;
        if legacy.target.is_none() {
            legacy.target.clone_from(&embedded.target);
        }
        let legacy_json = serde_json::to_value(&legacy).map_err(|e| e.to_string())?;
        let embedded_json = serde_json::to_value(&embedded).map_err(|e| e.to_string())?;
        if legacy_json != embedded_json {
            return Err("Embedded addon metadata does not match addon.toml".into());
        }
    }
    Ok(legacy)
}

pub(crate) fn load_package_manifest(
    directory: &Path,
    target: Option<&str>,
) -> Result<Manifest, String> {
    let legacy = directory.join("addon.toml");
    match legacy.symlink_metadata() {
        Ok(_) => return load_manifest_for_target(&legacy, target),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.to_string()),
    }
    let mut found = None;
    for entry in fs::read_dir(directory).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_file() {
            continue;
        }
        let Some(manifest) = embedded_manifest(&entry.path())? else {
            continue;
        };
        if manifest.executable != Path::new(&entry.file_name()) || found.is_some() {
            return Err(
                "Addon package must contain exactly one matching embedded executable".into(),
            );
        }
        validate_manifest(directory, &manifest, target)?;
        found = Some(manifest);
    }
    found.ok_or_else(|| "No embedded addon metadata or addon.toml found".into())
}

fn embedded_manifest(path: &Path) -> Result<Option<Manifest>, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut magic = [0; 4];
    match file.read_exact(&mut magic) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.to_string()),
    }
    let section_name = match &magic {
        b"\x7fELF" => ".focus_addon",
        // Released addons are thin, 64-bit, little-endian Mach-O binaries.
        b"\xcf\xfa\xed\xfe" => "__focus_addon",
        _ => return Ok(None),
    };
    let reader = object::read::ReadCache::new(file);
    let executable = object::File::parse(&reader).map_err(|e| e.to_string())?;
    let mut sections = executable
        .sections()
        .filter(|s| s.name() == Ok(section_name));
    let Some(section) = sections.next() else {
        return Ok(None);
    };
    if sections.next().is_some() || section.size() > MAX_MANIFEST as u64 {
        return Err("Invalid embedded addon metadata section".into());
    }
    #[derive(serde::Deserialize)]
    struct Info {
        schema: u32,
        manifest: Manifest,
    }
    let data = section.data().map_err(|e| e.to_string())?;
    let info: Info = serde_json::from_slice(data)
        .map_err(|e| format!("Invalid embedded addon metadata: {e}"))?;
    let expected_architecture = match (section_name, info.manifest.target.as_deref()) {
        (".focus_addon", Some("x86_64-unknown-linux-gnu" | "x86_64-unknown-linux-musl"))
        | ("__focus_addon", Some("x86_64-apple-darwin")) => object::Architecture::X86_64,
        (".focus_addon", Some("aarch64-unknown-linux-gnu" | "aarch64-unknown-linux-musl"))
        | ("__focus_addon", Some("aarch64-apple-darwin")) => object::Architecture::Aarch64,
        _ => return Err("Invalid embedded addon target".into()),
    };
    if info.schema != 1 || executable.architecture() != expected_architecture {
        return Err("Unsupported embedded addon schema or mismatched architecture".into());
    }
    Ok(Some(info.manifest))
}

fn validate_manifest(
    directory: &Path,
    manifest: &Manifest,
    target: Option<&str>,
) -> Result<(), String> {
    if manifest.id.is_empty()
        || !manifest
            .id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err("Addon ID must contain letters, digits, - or _".into());
    }
    if manifest.local_build.as_deref().is_some_and(|timestamp| {
        timestamp.is_empty() || semver::BuildMetadata::new(timestamp).is_err()
    }) {
        return Err("Invalid local addon build timestamp".into());
    }
    focus_addon_sdk::check_compatibility(
        manifest.editor_version_req.as_deref(),
        manifest.protocol,
        env!("CARGO_PKG_VERSION"),
    )?;
    if manifest
        .target
        .as_deref()
        .is_some_and(|actual| target.is_some_and(|expected| actual != expected))
    {
        return Err("Addon package targets a different platform".into());
    }
    let mut setting_keys = std::collections::HashSet::new();
    for setting in &manifest.settings {
        if !focus_addon_sdk::valid_id(&setting.key)
            || setting.label.trim().is_empty()
            || !setting_keys.insert(&setting.key)
        {
            return Err("Invalid or duplicate addon setting".into());
        }
        let mut option_values = std::collections::HashSet::new();
        for option in &setting.options {
            if !focus_addon_sdk::valid_id(&option.value)
                || option.label.trim().is_empty()
                || !option_values.insert(&option.value)
            {
                return Err("Invalid or duplicate addon setting option".into());
            }
        }
    }
    let mut extensions = std::collections::HashSet::new();
    for language in &manifest.languages {
        if !focus_addon_sdk::valid_id(&language.id)
            || language.extensions.is_empty()
            || language.extensions.iter().any(|e| {
                e.is_empty()
                    || !e.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    || !extensions.insert(e)
            })
        {
            return Err("Invalid or duplicate addon language extension".into());
        }
    }
    let root = directory.canonicalize().map_err(|e| e.to_string())?;
    for relative in [&manifest.executable, &manifest.icon] {
        if relative.as_os_str().is_empty()
            || !relative
                .components()
                .all(|p| matches!(p, Component::Normal(_)))
        {
            return Err("Addon assets must use relative paths within the addon directory".into());
        }
        let resolved = root
            .join(relative)
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if !resolved.starts_with(&root) || !resolved.is_file() {
            return Err("Addon asset escapes its installation directory".into());
        }
    }
    if let Some(spec) = &manifest.credential {
        let url = reqwest::Url::parse(&spec.origin).map_err(|_| "Invalid credential origin")?;
        if url.scheme() != "https"
            || url.path() != "/"
            || url.query().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err("Credential origin must be an HTTPS origin".into());
        }
        if spec.program.is_empty()
            || spec.program.contains('/')
            || !spec
                .environment
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c == b'_')
        {
            return Err("Invalid credential tool/environment".into());
        }
    }
    Ok(())
}

pub(crate) fn load_installed_manifest(directory: &Path) -> Result<Manifest, String> {
    let payload = packages::active_payload(directory)?;
    let manifest = load_package_manifest(&payload, packages::target())?;
    if payload != directory {
        let version = format!("v{}", manifest.display_version());
        if payload
            .file_name()
            .is_none_or(|name| name != version.as_str())
        {
            return Err("Active addon release does not match its version".into());
        }
        for asset in [&manifest.executable, &manifest.icon] {
            let alias = asset.components().next().ok_or("Missing addon asset")?;
            if !fs::read_link(directory.join(alias))
                .is_ok_and(|link| link == Path::new(".current").join(alias))
            {
                return Err("Active addon asset link is missing or invalid".into());
            }
        }
    }
    Ok(manifest)
}

impl Addons {
    pub fn discover(&mut self, enabled: &BTreeMap<String, bool>) {
        self.notice = None;
        let mut result = || -> Result<Vec<Addon>, String> {
            let root = crate::app_paths::addons().map_err(|e| e.to_string())?;
            fs::create_dir_all(&root).map_err(|e| e.to_string())?;
            super::packages::recover(root.parent().unwrap())?;
            let mut entries = Vec::new();
            for directory in fs::read_dir(&root).map_err(|e| e.to_string())?.flatten() {
                let path = directory.path();
                if !directory.file_type().is_ok_and(|kind| kind.is_dir())
                    || path
                        .file_name()
                        .is_some_and(|s| s.to_string_lossy().starts_with('.'))
                {
                    continue;
                }
                match load_installed_manifest(&path) {
                    Ok(manifest) if path.file_name().is_some_and(|n| n == manifest.id.as_str()) => {
                        let enabled = enabled
                            .get(&manifest.id)
                            .copied()
                            .unwrap_or(manifest.enabled_by_default);
                        let storage = self.addon_storage(&manifest.id)?;
                        fs::create_dir_all(&storage).map_err(|e| e.to_string())?;
                        entries.push(Addon {
                            manifest,
                            storage,
                            directory: path,
                            enabled,
                            process: None,
                            error: None,
                            view: View::default(),
                            values: BTreeMap::new(),
                            icon: None,
                            working: false,
                            incarnation: 0,
                            surface: Default::default(),
                            seed: Default::default(),
                            status: String::new(),
                        });
                    }
                    Ok(_) => {
                        self.notice =
                            Some("An addon directory does not match its manifest ID".into())
                    }
                    Err(error) => self.notice = Some(format!("Cannot load addon: {error}")),
                }
            }
            entries.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
            Ok(entries)
        };
        match result() {
            Ok(mut entries) => {
                let mut previous: BTreeMap<_, _> = std::mem::take(&mut self.entries)
                    .into_iter()
                    .map(|a| (a.manifest.id.clone(), a))
                    .collect();
                for entry in &mut entries {
                    if let Some(old) = previous.remove(&entry.manifest.id) {
                        if serde_json::to_value(&old.manifest).ok()
                            == serde_json::to_value(&entry.manifest).ok()
                        {
                            *entry = old;
                        }
                    }
                }
                self.entries = entries;
            }
            Err(error) => self.notice = Some(error),
        }
    }
}
