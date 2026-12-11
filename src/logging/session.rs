//! Bounded process-local records and a fresh, single-session diagnostic file.
use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Source {
    Editor,
    Git,
    DevContainer,
    DockerCompose,
    Terminal,
    Addons,
}
impl Source {
    pub(crate) const ALL: [Self; 6] = [
        Self::Editor,
        Self::Git,
        Self::DevContainer,
        Self::DockerCompose,
        Self::Terminal,
        Self::Addons,
    ];
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Editor => "Editor",
            Self::Git => "Git",
            Self::DevContainer => "Dev Container",
            Self::DockerCompose => "Docker Compose",
            Self::Terminal => "Terminal",
            Self::Addons => "Addons",
        }
    }
    pub(crate) fn from_target(target: &str) -> Self {
        if target.contains("addons") {
            Self::Addons
        } else if target.contains("dev_container::compose") {
            Self::DockerCompose
        } else if target.contains("dev_container") {
            Self::DevContainer
        } else if target.contains("git_ui") {
            Self::Git
        } else if target.contains("terminal") || target.ends_with("::shell") {
            Self::Terminal
        } else {
            Self::Editor
        }
    }
}
#[derive(Clone)]
pub(crate) struct Entry {
    pub timestamp: String,
    pub level: log::Level,
    pub source: Source,
    pub text: String,
}
#[derive(Default)]
struct Store {
    entries: VecDeque<std::sync::Arc<Entry>>,
    bytes: usize,
    errors: usize,
    warnings: usize,
    context: Option<eframe::egui::Context>,
}
impl Store {
    fn push(&mut self, entry: Entry) {
        self.bytes += entry.text.len();
        self.errors += usize::from(entry.level == log::Level::Error);
        self.warnings += usize::from(entry.level == log::Level::Warn);
        self.entries.push_back(std::sync::Arc::new(entry));
        while self.entries.len() > 10_000 || self.bytes > 8 * 1024 * 1024 {
            if let Some(entry) = self.entries.pop_front() {
                self.bytes -= entry.text.len();
                self.errors -= usize::from(entry.level == log::Level::Error);
                self.warnings -= usize::from(entry.level == log::Level::Warn);
            }
        }
    }
    fn clear(&mut self, source: Option<Source>) {
        self.entries
            .retain(|entry| source.is_some_and(|s| entry.source != s));
        self.bytes = self.entries.iter().map(|entry| entry.text.len()).sum();
        self.errors = self
            .entries
            .iter()
            .filter(|entry| entry.level == log::Level::Error)
            .count();
        self.warnings = self
            .entries
            .iter()
            .filter(|entry| entry.level == log::Level::Warn)
            .count();
    }
}
static STORE: LazyLock<Mutex<Store>> = LazyLock::new(|| Mutex::new(Store::default()));
pub(crate) fn attach(context: &eframe::egui::Context) {
    STORE.lock().unwrap_or_else(|e| e.into_inner()).context = Some(context.clone());
}
pub(crate) fn push(entry: Entry, repaint: bool) {
    let context = {
        let mut store = STORE.lock().unwrap_or_else(|e| e.into_inner());
        store.push(entry);
        repaint.then(|| store.context.clone()).flatten()
    };
    if let Some(context) = context {
        context.request_repaint();
    }
}
/// Counts of retained application records, independent of viewer filters.
pub(crate) fn diagnostic_counts() -> (usize, usize) {
    let store = STORE.lock().unwrap_or_else(|e| e.into_inner());
    (store.errors, store.warnings)
}
pub(crate) fn snapshot() -> Vec<std::sync::Arc<Entry>> {
    STORE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entries
        .iter()
        .cloned()
        .collect()
}
pub(crate) fn clear(source: Option<Source>) {
    STORE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear(source);
}
pub(crate) fn log_path() -> io::Result<PathBuf> {
    Ok(crate::app_paths::data_root()?.join("logs/launch.log"))
}
pub(crate) fn fresh_file(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Invalid log path"))?;
    std::fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(
        ".launch-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temporary)?;
    if let Err(error) = std::fs::rename(&temporary, path) {
        let _ = std::fs::remove_file(temporary);
        return Err(error);
    }
    Ok(file)
}
#[cfg(test)]
mod tests;
