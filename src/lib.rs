#![cfg(not(target_arch = "wasm32"))]

mod filesystem;
use focus_addon_support::assistant_ui;
mod addons;
mod app_paths;
mod browser;
mod dev_container;
mod editor;
mod file_picker;
mod git_ui;
mod indentation;
mod launch;
mod logging;
mod lsp;
mod platform;
mod repository_jobs;
mod server;
mod settings;
mod source_view;
mod syntax;
mod terminal;
mod terminal_fonts;
mod ui_theme;
mod updates;
mod workspaces;

fn display_version() -> std::borrow::Cow<'static, str> {
    focus_addon_sdk::version_with_local_build(
        env!("CARGO_PKG_VERSION"),
        option_env!("FOCUS_LOCAL_BUILD_TIMESTAMP"),
    )
}

pub fn editor_main() -> Result<(), Box<dyn std::error::Error>> {
    let result = run();
    terminal::finish_shutdown();
    if result.is_err() {
        log::error!("Application terminated with an error");
    }
    result
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut raw = std::env::args_os().skip(1);
    let first = raw.next();
    if first.as_deref() == Some(std::ffi::OsStr::new("--addon-info")) {
        let directory = raw.next().ok_or("Expected an addon package directory")?;
        if raw.next().is_some() {
            return Err("Expected one addon package directory".into());
        }
        let manifest = addons::inspect_addon_directory(std::path::Path::new(&directory))?;
        println!("{}", serde_json::to_string(&manifest)?);
        return Ok(());
    }
    if first.as_deref() == Some(std::ffi::OsStr::new("--install-addon-directory")) {
        let directory = raw.next().ok_or("Expected an addon package directory")?;
        let root = raw.next().ok_or("Expected an application data directory")?;
        if raw.next().is_some() {
            return Err(
                "Expected an addon package directory and an application data directory".into(),
            );
        }
        addons::install_addon_directory(
            std::path::Path::new(&root),
            std::path::Path::new(&directory),
        )?;
        return Ok(());
    }
    if first.as_deref() == Some(std::ffi::OsStr::new("--import-container-addon")) {
        let archive = raw.next().ok_or("Expected a container addon archive")?;
        let root = raw.next().ok_or("Expected an application data directory")?;
        if raw.next().is_some() {
            return Err(
                "Expected a container addon archive and an application data directory".into(),
            );
        }
        let message = addons::import_container_addon(
            std::path::Path::new(&root),
            std::path::Path::new(&archive),
        )?;
        println!("{message}");
        return Ok(());
    }
    if first.as_deref() == Some(std::ffi::OsStr::new("--check-addon-compatibility")) {
        let path = raw.next().ok_or("Expected an addon.toml path")?;
        if raw.next().is_some() {
            return Err("Expected one addon.toml path".into());
        }
        let manifest: focus_addon_sdk::Manifest = toml::from_str(&std::fs::read_to_string(path)?)?;
        focus_addon_sdk::check_compatibility(
            manifest.editor_version_req.as_deref(),
            manifest.protocol,
            env!("CARGO_PKG_VERSION"),
        )?;
        return Ok(());
    }
    let mut arguments = logging::Arguments::parse(std::env::args_os().skip(1))?;
    if arguments.help {
        println!("{}", logging::HELP);
        return Ok(());
    }
    if arguments.version {
        println!("focus-editor {}", display_version());
        return Ok(());
    }
    updates::apply_at_startup();
    platform::prepare_environment();
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return Err("Focus Editor supports Linux and macOS".into());
    }
    arguments.resolve_attachment()?;
    if arguments.attachment.is_some() {
        // Attachment must not fall back to an empty local session on settings errors.
        settings::load_workspace(arguments.workspace.as_deref())?;
    }
    if arguments.headless
        && !arguments
            .workspace
            .as_deref()
            .is_some_and(|path| path.is_dir())
    {
        return Err("Headless workspace must be an existing directory".into());
    }
    if !arguments.ui && !arguments.headless {
        browser::validate_runtime()?;
    }
    if launch::detach()? {
        return Ok(());
    }
    logging::init(&arguments)?;
    log::debug!("Launch arguments validated");
    log::info!("Application starting version={}", display_version());
    if arguments.headless {
        browser::run_headless(&arguments)?;
    } else if !arguments.ui {
        browser::run(&arguments)?;
    } else {
        browser::run_native(&arguments)?;
    }
    log::info!("Application stopped");
    Ok(())
}

#[cfg(test)]
mod test_helpers;
#[cfg(test)]
use test_helpers::test_frame;

/// Start the manually managed browser gateway.
pub fn server_main() -> Result<(), Box<dyn std::error::Error>> {
    server::run()
}
