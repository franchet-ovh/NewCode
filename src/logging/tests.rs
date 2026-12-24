#[test]
fn logger_records_current_session_to_both_sinks_and_redacts() {
    if let Some(root) = std::env::var_os("FOCUS_LOG_SMOKE_ROOT") {
        let path = std::path::PathBuf::from(root).join("launch.log");
        super::init_at(&super::Arguments::default(), &path).unwrap();
        assert!(super::session::snapshot().is_empty());
        super::addon("example", log::Level::Debug, "addon-debug-marker");
        log::info!(target:"focus_editor::git_ui", "git-session-marker");
        let context = eframe::egui::Context::default();
        super::session::attach(&context);
        context.memory_mut(|_| log::warn!(target: "epaint::tessellator", "renderer-lock-marker"));
        super::process_line("focus_editor::dev_container::compose", "Building image");
        super::process_line("focus_editor::addons::example", "WARN TOKEN=do-not-expose");
        let mut child = std::process::Command::new("sh")
            .args([
                "-c",
                "printf 'live-compose-progress\n'; read ignored; printf 'finished\n'",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let capture = super::process::capture(child.stdout.take().unwrap(), true);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !super::session::snapshot()
            .iter()
            .any(|e| e.text.contains("live-compose-progress"))
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!capture.is_finished());
        assert!(
            super::session::snapshot()
                .iter()
                .any(|e| e.text.contains("live-compose-progress"))
        );
        {
            use std::io::Write;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(b"continue\n")
                .unwrap();
        }
        assert!(child.wait().unwrap().success());
        assert!(capture.join().unwrap().unwrap().ends_with(b"finished\n"));
        let records = super::session::snapshot();
        assert!(
            records
                .iter()
                .any(|e| e.source == super::session::Source::Git)
        );
        assert!(
            records
                .iter()
                .any(|e| e.source == super::session::Source::DockerCompose
                    && e.level == log::Level::Info)
        );
        assert!(
            records
                .iter()
                .any(|e| e.source == super::session::Source::Addons && e.level == log::Level::Warn)
        );
        assert!(records.iter().any(|e| {
            e.source == super::session::Source::Addons
                && e.level == log::Level::Debug
                && e.text.contains("addon-debug-marker")
        }));
        assert!(records.iter().all(|e| !e.text.contains("do-not-expose")));
        let disk = std::fs::read_to_string(path).unwrap();
        assert!(!disk.contains("old-history"));
        assert!(!disk.contains("do-not-expose"));
        assert_eq!(disk.matches("git-session-marker").count(), 1);
        assert!(disk.contains("addon-debug-marker"));
        return;
    }
    let root = std::env::temp_dir().join(format!("focus-logger-smoke-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    for _ in 0..2 {
        std::fs::write(root.join("launch.log"), "old-history").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "logging::tests::logger_records_current_session_to_both_sinks_and_redacts",
                "--nocapture",
            ])
            .env("FOCUS_LOG_SMOKE_ROOT", &root)
            .env_remove("RUST_LOG")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

use super::*;
#[test]
fn attachment_requires_two_parameters_and_no_manual_host_settings() {
    for args in [
        vec![
            "--attach-container",
            "my-container",
            "--container-workspace",
            "/workspaces/my project",
        ],
        vec![
            "--headless",
            "--attach-container=/my-container",
            "--container-workspace=/workspaces/my project",
        ],
        vec![
            "--browser",
            "--container-workspace=/workspaces/my project",
            "--attach-container=my-container",
        ],
    ] {
        let parsed = Arguments::parse(args.into_iter().map(Into::into)).unwrap();
        assert!(parsed.workspace.is_none());
        assert!(parsed.attachment.is_none());
        let request = parsed.attachment_request.unwrap();
        assert_eq!(
            request.folder,
            std::path::Path::new("/workspaces/my project")
        );
    }
    for args in [
        vec!["--attach-container"],
        vec!["--attach-container=dev"],
        vec!["--container-workspace=/workspace"],
        vec!["--attach-container=", "--container-workspace=/workspace"],
        vec![
            "--attach-container=--help",
            "--container-workspace=/workspace",
        ],
        vec!["--attach-container=dev", "--container-workspace=relative"],
        vec!["--attach-container=dev", "--container-workspace="],
        vec![
            "--attach-container=dev",
            "--container-workspace=/workspace",
            "host-dir",
        ],
        vec![
            "--attach-container=dev",
            "--attach-container=other",
            "--container-workspace=/workspace",
        ],
        vec![
            "--attach-container=dev",
            "--container-workspace=/workspace",
            "--container-workspace=/other",
        ],
    ] {
        assert!(Arguments::parse(args.into_iter().map(Into::into)).is_err());
    }
    assert_eq!(
        Arguments::parse(["--", "--attach-container"].map(Into::into))
            .unwrap()
            .workspace,
        Some("--attach-container".into())
    );
    assert!(
        Arguments::parse(["--attach-container=dev", "--help"].map(Into::into))
            .unwrap()
            .help
    );
}
#[test]
fn native_is_default_and_ui_flag_preserves_other_arguments() {
    assert!(Arguments::parse(Vec::<OsString>::new()).unwrap().ui);
    for args in [
        vec![
            "--ui",
            "project",
            "--no-addon",
            "codex",
            "--log-level=debug",
        ],
        vec!["project", "--log-level=debug", "--ui", "--no-addon=codex"],
    ] {
        let parsed = Arguments::parse(args.into_iter().map(Into::into)).unwrap();
        assert!(parsed.ui);
        assert_eq!(parsed.workspace, Some("project".into()));
        assert_eq!(parsed.disabled_addons, ["codex"]);
        assert_eq!(parsed.level, Some(log::LevelFilter::Debug));
    }
    let positional = Arguments::parse(["--".into(), "--ui".into()]).unwrap();
    assert!(positional.ui);
    assert_eq!(positional.workspace, Some("--ui".into()));
    assert!(
        Arguments::parse(["--ui".into(), "--version".into()])
            .unwrap()
            .version
    );
}
#[test]
fn version_flags_do_not_start_a_workspace_and_respect_separator() {
    for flag in ["--version", "-V"] {
        let parsed = Arguments::parse([flag.into()]).unwrap();
        assert!(parsed.version);
        assert!(parsed.workspace.is_none());
    }
    let parsed = Arguments::parse(["--".into(), "--version".into()]).unwrap();
    assert!(!parsed.version);
    assert_eq!(parsed.workspace, Some("--version".into()));
}
#[test]
fn levels_do_not_become_workspace_arguments() {
    for args in [
        vec!["--log-level", "debug", "project"],
        vec!["project", "--log-level=debug"],
        vec![
            "--foreground",
            "--log-level",
            "debug",
            "--no-addon=example",
            "--focus-editor-detached",
            "project",
        ],
    ] {
        let parsed = Arguments::parse(args.into_iter().map(Into::into)).unwrap();
        assert_eq!(parsed.level, Some(log::LevelFilter::Debug));
        assert_eq!(parsed.workspace, Some("project".into()));
    }
    assert!(Arguments::parse(["--log-level".into()]).is_err());
    assert!(Arguments::parse(["--log-level=oops".into()]).is_err());
    assert!(Arguments::parse(["--log-level=".into()]).is_err());
    assert_eq!(
        Arguments::parse(["--".into(), "--log-level=debug".into()])
            .unwrap()
            .workspace,
        Some("--log-level=debug".into())
    );
}
#[test]
fn precedence_and_quiet_dependency_defaults() {
    assert_eq!(filter(None, None), "warn,focus_editor=info");
    assert_eq!(
        filter(Some(log::LevelFilter::Off), None),
        "off,focus_editor=off"
    );
    assert_eq!(
        filter(Some(log::LevelFilter::Error), None),
        "error,focus_editor=error"
    );
    assert_eq!(
        filter(None, Some("focus_editor=trace,reqwest=debug".into())),
        "focus_editor=trace,reqwest=debug"
    );
    assert_eq!(
        filter(Some(log::LevelFilter::Debug), Some("off".into())),
        "warn,focus_editor=debug"
    );
}
#[test]
fn filters_enable_expected_levels_without_dependency_debug_noise() {
    use log::{Level, LevelFilter, Log, Metadata};
    let build = |level| {
        let mut builder = env_logger::Builder::new();
        builder.parse_filters(&filter(level, None));
        builder.build()
    };
    let default = build(None);
    assert!(
        default.enabled(
            &Metadata::builder()
                .target("focus_editor::editor")
                .level(Level::Info)
                .build()
        )
    );
    assert!(
        !default.enabled(
            &Metadata::builder()
                .target("focus_editor::editor")
                .level(Level::Debug)
                .build()
        )
    );
    assert!(
        !default.enabled(
            &Metadata::builder()
                .target("reqwest")
                .level(Level::Info)
                .build()
        )
    );
    let debug = build(Some(LevelFilter::Debug));
    assert!(
        debug.enabled(
            &Metadata::builder()
                .target("focus_editor::git_ui")
                .level(Level::Debug)
                .build()
        )
    );
    let off = build(Some(LevelFilter::Off));
    assert!(
        !off.enabled(
            &Metadata::builder()
                .target("focus_editor")
                .level(Level::Error)
                .build()
        )
    );
}

#[test]
fn server_flags_redirect_and_headless_requires_workspace() {
    for flag in [
        "--server",
        "--port=1234",
        "--bind",
        "--server-config",
        "--config",
    ] {
        assert!(
            Arguments::parse([flag.into()])
                .unwrap_err()
                .contains("focus-editor-server")
        );
    }
    assert!(Arguments::parse(["--headless".into()]).is_err());
    assert!(Arguments::parse(["--headless".into(), "--ui".into(), "project".into()]).is_err());
    assert!(
        Arguments::parse(["--headless".into(), "project".into()])
            .unwrap()
            .headless
    );
}

#[test]
fn explicit_window_modes_conflict_but_headless_overrides_native_default() {
    let browser = Arguments::parse(["--browser".into(), "project".into()]).unwrap();
    assert!(!browser.ui && !browser.headless);
    let headless = Arguments::parse(["--headless".into(), "project".into()]).unwrap();
    assert!(headless.headless && !headless.ui);
    for args in [
        ["--ui", "--browser"],
        ["--headless", "--ui"],
        ["--browser", "--headless"],
    ] {
        assert!(Arguments::parse(args.map(Into::into)).is_err());
    }
    for help in ["-h", "--help"] {
        assert!(Arguments::parse([help.into()]).unwrap().help);
    }
    assert!(
        !Arguments::parse(["--".into(), "--help".into()])
            .unwrap()
            .help
    );
}

#[test]
fn panels_is_an_opt_in_independent_of_window_mode() {
    assert!(!Arguments::parse(["project".into()]).unwrap().panels);
    for mode in ["--ui", "--browser", "--headless"] {
        let options = Arguments::parse([mode.into(), "--panels".into(), "project".into()]).unwrap();
        assert!(options.panels);
        assert_eq!(options.ui, mode == "--ui");
        assert_eq!(options.headless, mode == "--headless");
    }
    assert_eq!(
        Arguments::parse(["--".into(), "--panels".into()])
            .unwrap()
            .workspace,
        Some("--panels".into())
    );
}

use super::config::Preferences;

#[test]
fn saved_levels_obey_launch_and_environment_precedence() {
    let preferences = Preferences {
        editor: Some(Level::Debug),
        addons: Default::default(),
    };
    let (filter, inherited) = resolve(
        &Arguments {
            level: Some(log::LevelFilter::Warn),
            ..Default::default()
        },
        &preferences,
        Some("debug".into()),
    );
    assert!(filter.contains("focus_editor=warn"));
    assert_eq!(inherited, Level::Warn);

    let (filter, inherited) = resolve(
        &Arguments::default(),
        &preferences,
        Some("warn,focus_editor::git_ui=debug".into()),
    );
    assert_eq!(filter, "warn,focus_editor::git_ui=debug");
    assert_eq!(inherited, Level::Debug);

    let (filter, inherited) = resolve(&Arguments::default(), &preferences, None);
    assert!(filter.contains("focus_editor=debug"));
    assert_eq!(inherited, Level::Debug);

    let (filter, inherited) = resolve(&Arguments::default(), &Preferences::default(), None);
    assert_eq!(filter, "warn,focus_editor=info");
    assert_eq!(inherited, Level::Info);
}
