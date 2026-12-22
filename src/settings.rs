use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Layout {
    #[default]
    Normal,
    Panels,
}

impl Layout {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Panels => "Panels",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    pub(crate) layout: Layout,
    pub(crate) appearance: crate::ui_theme::Appearance,
    pub(crate) editor: crate::indentation::Preferences,
    pub(crate) lsp: crate::lsp::Config,
    pub(crate) workspace: Option<PathBuf>,
    pub(crate) session_workspace: Option<PathBuf>,
    pub(crate) open_files: Vec<PathBuf>,
    pub(crate) active_file: Option<PathBuf>,
    pub(crate) top_height: f32,
    pub(crate) explorer_width: f32,
    pub(crate) right_width: f32,
    pub(crate) right_command: String,
    pub(crate) addon_enabled: std::collections::BTreeMap<String, bool>,
    pub(crate) selected_right_addon: Option<String>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) agent_jobs: std::collections::BTreeMap<String, String>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) agent_deletions: std::collections::BTreeMap<String, Vec<String>>,
    pub(crate) addon_state: std::collections::BTreeMap<String, serde_json::Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            layout: Default::default(),
            appearance: Default::default(),
            editor: Default::default(),
            lsp: Default::default(),
            workspace: None,
            session_workspace: None,
            open_files: Vec::new(),
            active_file: None,
            top_height: 210.0,
            explorer_width: 282.0,
            right_width: 340.0,
            right_command: String::new(),
            addon_enabled: Default::default(),
            selected_right_addon: None,
            agent_jobs: Default::default(),
            agent_deletions: Default::default(),
            addon_state: Default::default(),
        }
    }
}

/// Load only the requested workspace; a plain launch never restores a session.
pub(crate) fn load_workspace(
    workspace: Option<&std::path::Path>,
) -> Result<(Settings, PathBuf), String> {
    let Some(workspace) = workspace else {
        return Ok((Settings::default(), PathBuf::new()));
    };
    let workspace = crate::app_paths::workspace_path(workspace).map_err(|e| e.to_string())?;
    let path = crate::app_paths::workspace_dir(&workspace)
        .map_err(|e| e.to_string())?
        .join("settings.toml");
    let settings = load_workspace_file(&workspace, &path)?;
    Ok((settings, path))
}

fn load_workspace_file(
    workspace: &std::path::Path,
    path: &std::path::Path,
) -> Result<Settings, String> {
    let mut settings = match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str::<Settings>(&text).unwrap_or_else(|_| {
            log::warn!("Invalid workspace settings; using defaults");
            Settings::default()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
        Err(e) => return Err(format!("Cannot read workspace settings: {e}")),
    };
    settings.workspace = Some(workspace.to_path_buf());
    settings.editor.sanitize();
    Ok(settings)
}

pub(crate) fn write_workspace(path: &std::path::Path, settings: &Settings) -> Result<(), String> {
    let _lock = workspace_lock(path)?;
    let mut settings = settings.clone();
    if let Some(saved) = read_workspace_definition::<Settings>(path)? {
        settings.agent_jobs = saved.agent_jobs;
        settings.agent_deletions = saved.agent_deletions;
    }
    write_workspace_definition(path, &settings)
}

pub(crate) fn workspace_lock(path: &std::path::Path) -> Result<std::fs::File, String> {
    let parent = path.parent().ok_or("Missing settings directory")?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(parent.join(".settings.lock"))
        .map_err(|error| error.to_string())?;
    lock.lock().map_err(|error| error.to_string())?;
    Ok(lock)
}

pub(crate) fn read_workspace_definition<T: serde::de::DeserializeOwned>(
    path: &std::path::Path,
) -> Result<Option<T>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text)
            .map(Some)
            .map_err(|error| error.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

pub(crate) fn write_workspace_definition(
    path: &std::path::Path,
    settings: &impl Serialize,
) -> Result<(), String> {
    use std::io::Write;
    let parent = path.parent().ok_or("Missing settings directory")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let text = toml::to_string_pretty(settings).map_err(|e| e.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    file.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    file.as_file().sync_all().map_err(|e| e.to_string())?;
    file.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod workspace_tests;

#[cfg(test)]
mod appearance_tests;
