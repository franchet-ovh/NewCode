//! One application data root for logs and installed addons.
use std::{io, path::PathBuf};
pub(crate) fn data_root() -> io::Result<PathBuf> {
    let default = dirs::data_local_dir()
        .map(|p| p.join("focus-editor"))
        .ok_or_else(|| io::Error::other("Cannot locate application data directory"))?;
    #[cfg(target_os = "macos")]
    {
        let home =
            dirs::home_dir().ok_or_else(|| io::Error::other("Cannot locate home directory"))?;
        return Ok(macos_data_root(
            default,
            home.join(".local/share/focus-editor"),
        ));
    }
    #[cfg(not(target_os = "macos"))]
    Ok(default)
}

#[cfg(any(target_os = "macos", test))]
fn macos_data_root(default: PathBuf, fallback: PathBuf) -> PathBuf {
    if default.is_dir() { default } else { fallback }
}

pub(crate) fn log_data_root() -> io::Result<()> {
    let root = data_root()?;
    log::info!(
        "Application data directory selected: {} (addons: {})",
        root.display(),
        root.join("addons").display()
    );
    #[cfg(target_os = "macos")]
    if root
        == dirs::home_dir()
            .unwrap_or_default()
            .join(".local/share/focus-editor")
    {
        log::info!(
            "Using source-install data directory because the default macOS focus-editor directory was not found"
        );
    }
    Ok(())
}
pub(crate) fn addons() -> io::Result<PathBuf> {
    Ok(data_root()?.join("addons"))
}

/// Stable identity shared by absolute, relative, and symlinked workspace paths.
pub(crate) fn workspace_path(path: &std::path::Path) -> io::Result<PathBuf> {
    path.canonicalize()
}

pub(crate) fn workspace_dir(path: &std::path::Path) -> io::Result<PathBuf> {
    use sha2::{Digest, Sha256};
    let canonical = workspace_path(path)?;
    let id: String = Sha256::digest(canonical.as_os_str().as_encoded_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(data_root()?.join("workspaces").join(id))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn macos_prefers_default_directory_and_otherwise_uses_source_install() {
        let root = tempfile::tempdir().unwrap();
        let default = root.path().join("Library/Application Support/focus-editor");
        let fallback = root.path().join(".local/share/focus-editor");
        assert_eq!(macos_data_root(default.clone(), fallback.clone()), fallback);
        std::fs::create_dir_all(&fallback).unwrap();
        assert_eq!(macos_data_root(default.clone(), fallback.clone()), fallback);
        std::fs::create_dir_all(&default).unwrap();
        assert_eq!(macos_data_root(default.clone(), fallback), default);
    }
    #[test]
    fn workspace_identity_is_canonical_and_beside_shared_assets() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a");
        let b = root.path().join("b");
        std::fs::create_dir_all(a.join("nested")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let dir = workspace_dir(&a).unwrap();
        assert_eq!(
            dir.parent().unwrap(),
            data_root().unwrap().join("workspaces")
        );
        assert_ne!(dir, workspace_dir(&b).unwrap());
        assert_eq!(dir, workspace_dir(&a.join("nested/..")).unwrap());
        #[cfg(unix)]
        {
            let alias = root.path().join("alias");
            std::os::unix::fs::symlink(&a, &alias).unwrap();
            assert_eq!(dir, workspace_dir(&alias).unwrap());
        }
    }
}
