//! Application-level diagnostic levels saved from the Settings and add-on UIs.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io::Write, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Off,
}

impl Level {
    pub(crate) const ALL: [Self; 6] = [
        Self::Trace,
        Self::Debug,
        Self::Info,
        Self::Warn,
        Self::Error,
        Self::Off,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Trace => "Trace",
            Self::Debug => "Debug",
            Self::Info => "Info",
            Self::Warn => "Warn",
            Self::Error => "Error",
            Self::Off => "Off",
        }
    }

    pub(crate) fn filter(self) -> log::LevelFilter {
        match self {
            Self::Trace => log::LevelFilter::Trace,
            Self::Debug => log::LevelFilter::Debug,
            Self::Info => log::LevelFilter::Info,
            Self::Warn => log::LevelFilter::Warn,
            Self::Error => log::LevelFilter::Error,
            Self::Off => log::LevelFilter::Off,
        }
    }

    pub(crate) fn from_filter(filter: log::LevelFilter) -> Self {
        match filter {
            log::LevelFilter::Trace => Self::Trace,
            log::LevelFilter::Debug => Self::Debug,
            log::LevelFilter::Info => Self::Info,
            log::LevelFilter::Warn => Self::Warn,
            log::LevelFilter::Error => Self::Error,
            log::LevelFilter::Off => Self::Off,
        }
    }

    pub(crate) fn allows(self, level: log::Level) -> bool {
        self.filter()
            .to_level()
            .is_some_and(|maximum| level <= maximum)
    }

    fn rank(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Error => 1,
            Self::Warn => 2,
            Self::Info => 3,
            Self::Debug => 4,
            Self::Trace => 5,
        }
    }

    pub(crate) fn most_verbose(left: Self, right: Self) -> Self {
        if left.rank() >= right.rank() {
            left
        } else {
            right
        }
    }

    pub(crate) fn environment_name(self) -> String {
        self.filter().as_str().to_ascii_lowercase()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Preferences {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) editor: Option<Level>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) addons: BTreeMap<String, Level>,
}

pub(crate) fn path() -> Result<std::path::PathBuf, String> {
    crate::app_paths::data_root()
        .map(|root| root.join("logging.toml"))
        .map_err(|error| error.to_string())
}

pub(crate) fn load(path: &Path) -> Preferences {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).unwrap_or_else(|error| {
            log::warn!("Invalid logging settings; using launch defaults: {error}");
            Preferences::default()
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Preferences::default(),
        Err(error) => {
            log::warn!("Cannot read logging settings; using launch defaults: {error}");
            Preferences::default()
        }
    }
}

pub(crate) fn write(path: &Path, preferences: &Preferences) -> Result<(), String> {
    let parent = path.parent().ok_or("Missing logging settings directory")?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let text = toml::to_string_pretty(preferences).map_err(|error| error.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
    file.write_all(text.as_bytes())
        .map_err(|error| error.to_string())?;
    file.as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    file.persist(path).map_err(|error| error.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests;
