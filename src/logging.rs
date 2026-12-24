//! Logging configuration and launch argument parsing; protocol content is Debug-only.
use std::{
    ffi::OsString,
    io::Write,
    path::PathBuf,
    str::FromStr,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
pub(crate) mod config;
pub(crate) mod process;
pub(crate) mod redaction;
pub(crate) mod session;
pub(crate) use config::{Level, Preferences};

#[derive(Clone, Debug)]
pub(crate) struct Arguments {
    pub(crate) version: bool,
    pub(crate) help: bool,
    pub(crate) ui: bool,
    pub(crate) headless: bool,
    pub(crate) panels: bool,
    pub(crate) level: Option<log::LevelFilter>,
    pub(crate) workspace: Option<PathBuf>,
    pub(crate) attachment_request: Option<crate::dev_container::attachment::Request>,
    pub(crate) attachment: Option<crate::dev_container::attachment::Attachment>,
    pub(crate) disabled_addons: Vec<String>,
}
impl Default for Arguments {
    fn default() -> Self {
        Self {
            version: false,
            help: false,
            ui: true,
            headless: false,
            panels: false,
            level: None,
            workspace: None,
            attachment_request: None,
            attachment: None,
            disabled_addons: Vec::new(),
        }
    }
}

pub(crate) const HELP: &str = "Focus Editor — native desktop editor

Usage: focus-editor [OPTIONS] [WORKSPACE]

Options:
  --ui                     Native desktop window (default)
  --browser                Chromium/Chrome app window (requires installed browser)
  --headless               Workspace session without a local window; requires a workspace
  --attach-container NAME  Attach to an already running container
  --container-workspace DIR  Absolute folder inside that container; host bind mount required
  --panels                 Try the single-panel workspace layout for this launch
  --foreground             Stay attached to the launching terminal
  --no-addon ID            Suppress an addon for this launch; repeatable
  --log-level LEVEL        trace, debug, info, warn, error, or off
  -V, --version            Print version
  -h, --help               Print this help
  --                       Treat following arguments as workspace paths

Window modes are mutually exclusive. Native mode requires a desktop display.
For remote browser access, run focus-editor-server.
Attachment requires both container flags and no positional WORKSPACE. No configuration file is needed.

Examples:
  focus-editor ./my-project
  focus-editor --browser ./my-project
  focus-editor --ui --foreground --log-level debug ./my-project
  focus-editor --attach-container my-container --container-workspace /workspaces/my-project";

impl Arguments {
    pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, String> {
        let mut result = Self::default();
        let mut args = args.into_iter();
        let mut positional = false;
        let mut mode: Option<OsString> = None;
        let mut container: Option<String> = None;
        let mut container_folder: Option<PathBuf> = None;
        while let Some(arg) = args.next() {
            if !positional && (arg == "--help" || arg == "-h") {
                result.help = true;
                continue;
            }
            if !positional && (arg == "--ui" || arg == "--browser" || arg == "--headless") {
                if mode.as_ref().is_some_and(|old| old != &arg) {
                    return Err("Choose only one of --ui, --browser, or --headless".into());
                }
                result.ui = arg == "--ui";
                result.headless = arg == "--headless";
                mode = Some(arg);
                continue;
            }
            if !positional
                && matches!(
                    arg.to_str().unwrap_or("").split('=').next().unwrap_or(""),
                    "--server" | "--bind" | "--port" | "--server-config" | "--config"
                )
            {
                return Err(
                    "Server mode moved to focus-editor-server; run focus-editor-server instead"
                        .into(),
                );
            }
            if !positional && arg == "--panels" {
                result.panels = true;
                continue;
            }
            if !positional && (arg == "--version" || arg == "-V") {
                result.version = true;
                continue;
            }
            if !positional && arg == "--" {
                positional = true;
                continue;
            }
            let text = arg.to_string_lossy();
            if !positional {
                let flag = text.split('=').next().unwrap_or("");
                if matches!(flag, "--attach-container" | "--container-workspace") {
                    let value = if let Some((_, value)) = text.split_once('=') {
                        OsString::from(value)
                    } else {
                        args.next()
                            .ok_or_else(|| format!("{flag} requires a value"))?
                    };
                    if value.is_empty() || value.to_string_lossy().starts_with("--") {
                        return Err(format!("{flag} requires a value"));
                    }
                    if flag == "--attach-container" {
                        if container.is_some() {
                            return Err("--attach-container must be supplied once".into());
                        }
                        container = Some(
                            value
                                .into_string()
                                .map_err(|_| "Container name must be UTF-8")?,
                        );
                    } else {
                        if container_folder.is_some() {
                            return Err("--container-workspace must be supplied once".into());
                        }
                        container_folder = Some(value.into());
                    }
                    continue;
                }
            }
            if !positional && (text == "--no-addon" || text.starts_with("--no-addon=")) {
                let id = if text == "--no-addon" {
                    args.next()
                        .ok_or("--no-addon requires an addon ID")?
                        .to_string_lossy()
                        .into_owned()
                } else {
                    text[11..].to_owned()
                };
                if id.is_empty() {
                    return Err("--no-addon requires an addon ID".into());
                }
                result.disabled_addons.push(id);
                continue;
            }
            let value = if !positional && arg == "--log-level" {
                Some(
                    args.next()
                        .ok_or("--log-level requires trace, debug, info, warn, error, or off")?,
                )
            } else if !positional && text.starts_with("--log-level=") {
                Some(OsString::from(&text[12..]))
            } else {
                None
            };
            if let Some(value) = value {
                let value = value.to_str().ok_or("Invalid --log-level value")?;
                result.level = Some(log::LevelFilter::from_str(value).map_err(
                    |_| "Invalid --log-level; use trace, debug, info, warn, error, or off",
                )?);
            } else if (positional || !text.starts_with('-')) && result.workspace.is_none() {
                result.workspace = Some(arg.into());
            }
        }
        if !result.help && !result.version {
            match (container, container_folder) {
                (Some(container), Some(folder)) => {
                    if result.workspace.is_some() {
                        return Err("Container attachment cannot be combined with a positional host workspace".into());
                    }
                    let request = crate::dev_container::attachment::Request { container, folder };
                    request.validate()?;
                    result.attachment_request = Some(request);
                }
                (None, None) => {}
                _ => {
                    return Err(
                        "Attachment requires both --attach-container and --container-workspace"
                            .into(),
                    );
                }
            }
        }
        if !result.help
            && !result.version
            && result.headless
            && result.workspace.is_none()
            && result.attachment_request.is_none()
        {
            return Err("--headless requires a workspace".into());
        }
        Ok(result)
    }

    /// Resolve before settings, terminals, or addons can initialize a host session.
    pub(crate) fn resolve_attachment(&mut self) -> Result<(), String> {
        if let Some(request) = &self.attachment_request {
            let attachment = request.resolve()?;
            self.workspace = Some(attachment.runtime.host_workspace.clone());
            self.attachment = Some(attachment);
        }
        Ok(())
    }
}
fn filter(level: Option<log::LevelFilter>, environment: Option<String>) -> String {
    if let Some(level) = level {
        format!(
            "{},focus_editor={}",
            level.min(log::LevelFilter::Warn).as_str().to_lowercase(),
            level.as_str().to_lowercase()
        )
    } else {
        environment
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "warn,focus_editor=info".into())
    }
}
fn rust_log_editor_level(environment: &str) -> Level {
    environment
        .split(',')
        .filter_map(|directive| {
            directive
                .trim()
                .rsplit('=')
                .next()
                .and_then(|value| log::LevelFilter::from_str(value.trim()).ok())
        })
        .map(Level::from_filter)
        .reduce(Level::most_verbose)
        .unwrap_or(Level::Info)
}
fn resolve(
    arguments: &Arguments,
    preferences: &Preferences,
    environment: Option<String>,
) -> (String, Level) {
    if let Some(level) = arguments.level {
        (filter(Some(level), None), Level::from_filter(level))
    } else if let Some(environment) = environment.filter(|v| !v.trim().is_empty()) {
        let inherited = rust_log_editor_level(&environment);
        (environment, inherited)
    } else if let Some(level) = preferences.editor {
        (filter(Some(level.filter()), None), level)
    } else {
        (filter(None, None), Level::Info)
    }
}
static ACTIVE_EDITOR_LEVEL: LazyLock<Mutex<Level>> = LazyLock::new(|| Mutex::new(Level::Info));
static DISK: LazyLock<Mutex<Option<std::fs::File>>> = LazyLock::new(|| Mutex::new(None));
static READY: AtomicBool = AtomicBool::new(false);

pub(crate) fn editor_level() -> Level {
    *ACTIVE_EDITOR_LEVEL
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}
pub(crate) fn init(arguments: &Arguments) -> Result<(), Box<dyn std::error::Error>> {
    let preferences = config::path()
        .map(|path| config::load(&path))
        .unwrap_or_default();
    init_with(arguments, &preferences, &session::log_path()?)
}

pub(crate) fn init_server(
    level: Option<log::LevelFilter>,
) -> Result<(), Box<dyn std::error::Error>> {
    init_at(
        &Arguments {
            level,
            ..Default::default()
        },
        &crate::app_paths::data_root()?.join("logs/server.log"),
    )
}

fn init_at(
    arguments: &Arguments,
    path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    init_with(arguments, &Preferences::default(), path)
}

fn init_with(
    arguments: &Arguments,
    preferences: &Preferences,
    path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let (filter, inherited_level) = resolve(arguments, preferences, std::env::var("RUST_LOG").ok());
    let detached = std::env::args_os().any(|a| a == "--focus-editor-detached");
    let disk = if detached {
        None
    } else {
        Some(session::fresh_file(path)?)
    };
    let mut logger = env_logger::Builder::new();
    logger
        .parse_filters(&filter)
        .target(env_logger::Target::Stderr)
        .format(move |buffer, record| {
            let timestamp = buffer.timestamp_millis().to_string();
            // Protocol records are already redacted and bounded before reaching the facade.
            let messages = redaction::sanitize(&record.args().to_string());
            for message in messages {
                let text = publish(
                    &timestamp,
                    record.level(),
                    record.target(),
                    message,
                    !matches!(record.target().split("::").next(), Some("egui" | "epaint")),
                );
                writeln!(buffer, "{text}")?;
            }
            Ok(())
        });
    logger.try_init()?;
    *DISK.lock().unwrap_or_else(|error| error.into_inner()) = disk;
    *ACTIVE_EDITOR_LEVEL
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = inherited_level;
    READY.store(true, Ordering::Release);
    Ok(())
}

fn publish(
    timestamp: &str,
    level: log::Level,
    target: &str,
    message: String,
    repaint: bool,
) -> String {
    let source = session::Source::from_target(target);
    let text = format!(
        "{} {:5} pid={} [{}] {}",
        timestamp,
        level,
        std::process::id(),
        target,
        message
    );
    session::push(
        session::Entry {
            timestamp: timestamp.to_owned(),
            level,
            source,
            text: text.clone(),
        },
        repaint,
    );
    if let Some(file) = DISK
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_mut()
        && let Err(error) = writeln!(file, "{text}").and_then(|_| file.flush())
    {
        eprintln!("Could not write current-session application log: {error}");
    }
    text
}

/// Addon stderr has already passed that process's selected level. Publishing it
/// directly keeps one verbose addon from changing the editor's own filter.
pub(crate) fn addon(id: &str, level: log::Level, message: &str) {
    if !READY.load(Ordering::Acquire) || message.trim().is_empty() {
        return;
    }
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .to_string();
    let target = format!("focus_editor::addons::{id}");
    let detail = format!("Addon {id}: {message}");
    for message in redaction::sanitize(&detail) {
        let text = publish(&timestamp, level, &target, message, true);
        let _ = writeln!(std::io::stderr().lock(), "{text}");
    }
}

/// Subprocess diagnostics are never protocol payloads or terminal contents.
pub(crate) fn process_line(target: &str, line: &str) {
    if line.trim().is_empty() {
        return;
    }
    let lower = line.to_ascii_lowercase();
    let level = if lower.contains("error") || lower.contains("failed") {
        log::Level::Error
    } else if lower.contains("warn") {
        log::Level::Warn
    } else {
        log::Level::Info
    };
    // Sanitize before the facade too: alternate/test loggers must not see secrets.
    for text in redaction::sanitize(line) {
        log::log!(target: target, level, "{text}");
    }
}

#[cfg(test)]
mod tests;
