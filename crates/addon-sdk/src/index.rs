//! Central repository registry, distinct from an individual release's catalog.
use crate::{Catalog, Package, check_compatibility, valid_id};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AddonIndex {
    pub schema: u32,
    pub addons: Vec<IndexedAddon>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IndexedAddon {
    pub id: String,
    pub path: String,
    pub versions: Vec<IndexedVersion>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IndexedVersion {
    pub version: String,
    pub release: String,
    pub status: PublicationStatus,
    pub protocol: Option<u32>,
    pub editor_version_req: Option<String>,
    pub packages: Vec<Package>,
    /// Frozen target set for an incrementally published release; absent in historical records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_targets: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationStatus {
    Planned,
    Published,
    Reserved,
}

impl AddonIndex {
    pub fn package_for(
        &self,
        id: &str,
        version: &str,
        target: &str,
        editor: &str,
    ) -> Result<Package, String> {
        self.validate()?;
        for addon in &self.addons {
            if addon.id != id {
                continue;
            }
            for release in &addon.versions {
                if release.version != version || release.status != PublicationStatus::Published {
                    continue;
                }
                for package in &release.packages {
                    if package.target == target {
                        check_compatibility(
                            package.editor_version_req.as_deref(),
                            package.protocol,
                            editor,
                        )?;
                        let mut package = package.clone();
                        package.source_release = Some(release.release.clone());
                        return Ok(package);
                    }
                }
            }
        }
        Err(format!(
            "No published {id} {version} container package for {target}. Install a release containing container packages, or import a matching local package."
        ))
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.schema != 1 {
            return Err("Unsupported addon index schema".into());
        }
        let mut ids = HashSet::new();
        for addon in &self.addons {
            if !valid_id(&addon.id)
                || !ids.insert(&addon.id)
                || addon.path != format!("addons/{}", addon.id)
            {
                return Err("Invalid or duplicate addon index identity/path".into());
            }
            let mut versions = HashSet::new();
            for version in &addon.versions {
                let parsed = semver::Version::parse(&version.version).map_err(|e| e.to_string())?;
                if !parsed.pre.is_empty()
                    || !parsed.build.is_empty()
                    || !versions.insert(&version.version)
                    || version.release != format!("addon_{}_{}", addon.id, version.version)
                {
                    return Err("Invalid or duplicate addon index version".into());
                }
                if let Some(expected) = &version.expected_targets {
                    let unique: HashSet<_> = expected.iter().collect();
                    let supported = [
                        "x86_64-unknown-linux-gnu",
                        "aarch64-unknown-linux-gnu",
                        "x86_64-unknown-linux-musl",
                        "aarch64-unknown-linux-musl",
                        "x86_64-apple-darwin",
                        "aarch64-apple-darwin",
                    ];
                    if expected.is_empty()
                        || unique.len() != expected.len()
                        || expected
                            .iter()
                            .any(|target| !supported.contains(&target.as_str()))
                        || version
                            .packages
                            .iter()
                            .any(|package| !unique.contains(&package.target))
                    {
                        return Err("Invalid incremental release targets".into());
                    }
                }
                if version.status != PublicationStatus::Reserved {
                    if version.protocol.is_none_or(|protocol| protocol == 0) {
                        return Err("Missing addon protocol in index".into());
                    }
                    let requirement = version
                        .editor_version_req
                        .as_deref()
                        .filter(|value| !value.trim().is_empty())
                        .ok_or("Missing editor compatibility in index")?;
                    semver::VersionReq::parse(requirement).map_err(|e| e.to_string())?;
                }
                if version.status != PublicationStatus::Published {
                    if !version.packages.is_empty() {
                        return Err("Unpublished addon version advertises packages".into());
                    }
                    continue;
                }
                if version.packages.is_empty() {
                    return Err("Published addon version has no packages".into());
                }
                Catalog {
                    schema: 2,
                    release: version.release.clone(),
                    editor_version: String::new(),
                    packages: version.packages.clone(),
                }
                .validate()?;
                for package in &version.packages {
                    if package.id != addon.id
                        || package.version != version.version
                        || Some(package.protocol) != version.protocol
                        || package.editor_version_req != version.editor_version_req
                        || package
                            .source_release
                            .as_ref()
                            .is_some_and(|tag| tag != &version.release)
                    {
                        return Err("Addon index and package identity/compatibility differ".into());
                    }
                }
            }
        }
        Ok(())
    }

    /// Select one highest compatible published version per addon for this host.
    pub fn catalog_for(&self, editor: &str, target: &str) -> Result<Catalog, String> {
        self.validate()?;
        let mut selected = BTreeMap::<String, (semver::Version, Package)>::new();
        for addon in &self.addons {
            for version in &addon.versions {
                if version.status != PublicationStatus::Published {
                    continue;
                }
                let parsed = semver::Version::parse(&version.version).map_err(|e| e.to_string())?;
                for package in &version.packages {
                    if package.target != target
                        || check_compatibility(
                            package.editor_version_req.as_deref(),
                            package.protocol,
                            editor,
                        )
                        .is_err()
                        || selected
                            .get(&addon.id)
                            .is_some_and(|(current, _)| current >= &parsed)
                    {
                        continue;
                    }
                    let mut package = package.clone();
                    package.source_release = Some(version.release.clone());
                    selected.insert(addon.id.clone(), (parsed.clone(), package));
                }
            }
        }
        let catalog = Catalog {
            schema: 2,
            release: "latest".into(),
            editor_version: String::new(),
            packages: selected.into_values().map(|(_, package)| package).collect(),
        };
        catalog.validate()?;
        Ok(catalog)
    }
}

#[cfg(test)]
mod tests;
