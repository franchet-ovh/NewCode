//! Exercise the actual editor with a Docker shim, isolated from parallel-test environments.
use super::super::*;
use std::{
    fs,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

#[test]
fn in_process_attachment_saves_files_and_restores_independent_sessions() {
    let marker = "FOCUS_ATTACH_TRANSITION_ROOT";
    let Ok(root) = std::env::var(marker) else {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("bin")).unwrap();
        let docker = root.path().join("bin/docker");
        fs::write(
            &docker,
            include_str!("../../../tests/fixtures/attachment-docker.sh"),
        )
        .unwrap();
        fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "editor::tests::attachment::in_process_attachment_saves_files_and_restores_independent_sessions", "--nocapture"])
            .env(marker, root.path()).env("FOCUS_ATTACH_TEST_ROOT", root.path())
            .env("FOCUS_TEST_DATA_HOME", root.path().join("data"))
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env("XDG_CONFIG_HOME", root.path().join("config"))
            .env("PATH", root.path().join("bin")).output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };
    let root = PathBuf::from(root).canonicalize().unwrap();
    let workspace = root.join("source/sub project");
    fs::create_dir_all(&workspace).unwrap();
    fs::write(
        root.join("inspection.json"),
        serde_json::json!({"Id":"initial-id", "State":{"Running":true,"Paused":false},
        "Mounts":[{"Type":"bind","Source":root.join("source"),"Destination":"/workspace"}]})
        .to_string(),
    )
    .unwrap();
    let local_file = workspace.join("local.txt");
    let container_file = workspace.join("container.txt");
    fs::write(&local_file, "original local").unwrap();
    fs::write(&container_file, "original container").unwrap();
    let ctx = egui::Context::default();
    let arguments = crate::logging::Arguments {
        workspace: Some(workspace.clone()),
        ..Default::default()
    };
    let mut app = EditorApp::new(&ctx, &arguments);
    app.open_file(local_file.clone());
    app.buffer = "saved before attach".into();
    app.dirty = true;
    let resolve = || {
        crate::dev_container::attachment::Request {
            container: "my-container".into(),
            folder: "/workspace/sub project".into(),
        }
        .resolve()
        .unwrap()
    };
    app.new_terminal(&ctx, Some(&workspace), None);
    assert_eq!(app.active_terminal, 1);
    let local_pids: Vec<_> = app
        .terminals
        .iter()
        .map(|session| session.as_ref().unwrap().process_id().unwrap())
        .collect();
    let pid = std::process::id();
    assert!(app.attach_resolved(resolve(), &ctx));
    assert_eq!(std::process::id(), pid);
    assert_eq!(
        fs::read_to_string(&local_file).unwrap(),
        "saved before attach"
    );
    assert!(app.open_files.is_empty());
    assert_eq!(app.terminals.len(), 1);
    assert_eq!(app.active_terminal, 0);
    for pid in local_pids {
        crate::terminal::wait_reaped(pid);
    }
    let runtime = app.dev_container.runtime().unwrap().clone();
    assert!(
        app.terminals[0]
            .as_ref()
            .unwrap()
            .matches_context(Some(&runtime.host_workspace), Some(&runtime))
    );
    app.new_terminal(&ctx, Some(&workspace), Some(&runtime));
    assert_eq!(app.active_terminal, 1);
    assert!(
        app.terminals[1]
            .as_ref()
            .unwrap()
            .matches_context(Some(&workspace), Some(&runtime))
    );
    let container_pids: Vec<_> = app
        .terminals
        .iter()
        .map(|session| session.as_ref().unwrap().process_id().unwrap())
        .collect();
    app.open_file(container_file.clone());
    app.buffer = "saved before detach".into();
    app.dirty = true;
    click(&mut app, &ctx, "Detach");
    assert!(app.dev_container.runtime().is_none());
    assert_eq!(app.terminals.len(), 1);
    assert_eq!(app.active_terminal, 0);
    for pid in container_pids {
        crate::terminal::wait_reaped(pid);
    }
    assert_eq!(
        fs::read_to_string(&container_file).unwrap(),
        "saved before detach"
    );
    assert_eq!(app.open_files, std::slice::from_ref(&local_file));
    assert!(app.attach_resolved(resolve(), &ctx));
    assert_eq!(app.open_files, std::slice::from_ref(&container_file));
    assert_eq!(app.active_file, Some(container_file.clone()));
    assert_eq!(app.buffer, "saved before detach");
    assert!(app.save_settings());
    drop(app);
    let attachment = resolve();
    let attached = crate::logging::Arguments {
        attachment: Some(attachment),
        workspace: Some(workspace.clone()),
        ..Default::default()
    };
    let mut app = EditorApp::new(&ctx, &attached);
    assert_eq!(app.open_files, [container_file]);
    click(&mut app, &ctx, "Detach");
    assert_eq!(app.open_files, std::slice::from_ref(&local_file));
    // Saving a now-missing dirty document cannot discard or switch the local session.
    app.buffer = "cannot save".into();
    app.dirty = true;
    fs::remove_file(&local_file).unwrap();
    fs::create_dir(&local_file).unwrap();
    assert!(!app.attach_resolved(resolve(), &ctx));
    assert!(app.dev_container.runtime().is_none());
    assert_eq!(app.buffer, "cannot save");
    assert_eq!(app.open_files, [local_file]);
}

#[test]
fn attachment_starts_in_container_and_offers_logs_and_detach() {
    let marker = "FOCUS_ATTACH_TEST_ROOT";
    let Ok(root) = std::env::var(marker) else {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("bin")).unwrap();
        let docker = root.path().join("bin/docker");
        fs::write(
            &docker,
            include_str!("../../../tests/fixtures/attachment-docker.sh"),
        )
        .unwrap();
        fs::set_permissions(docker, fs::Permissions::from_mode(0o700)).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "editor::tests::attachment::attachment_starts_in_container_and_offers_logs_and_detach", "--nocapture"])
            .env(marker, root.path())
            .env("FOCUS_TEST_DATA_HOME", root.path().join("data"))
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env("XDG_CONFIG_HOME", root.path().join("config"))
            .env("PATH", root.path().join("bin"))
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };
    let root = PathBuf::from(root).canonicalize().unwrap();
    let workspace = root.join("source/sub project");
    fs::create_dir_all(&workspace).unwrap();
    fs::write(
        workspace.join(".devcontainer.json"),
        "invalid, must not be read",
    )
    .unwrap();
    fs::write(workspace.join(".gitignore"), "keep-this\n").unwrap();
    let inspection = serde_json::json!({"Id":"initial-id", "State":{"Running":true,"Paused":false},
        "Mounts":[{"Type":"bind","Source":root.join("source"),"Destination":"/workspace"}]});
    fs::write(root.join("inspection.json"), inspection.to_string()).unwrap();
    let mut args = crate::logging::Arguments::parse(
        [
            "--attach-container",
            "my-container",
            "--container-workspace",
            "/workspace/sub project",
        ]
        .map(Into::into),
    )
    .unwrap();
    args.resolve_attachment().unwrap();
    let ctx = egui::Context::default();
    let mut app = EditorApp::new(&ctx, &args);
    for _ in 0..2 {
        let output = crate::test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1440.0, 700.0),
                )),
                ..Default::default()
            },
            |root| app.toolbar(root),
        );
        let labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
                _ => None,
            })
            .collect();
        assert!(!labels.contains(&"Addons"));
        assert!(!labels.contains(&"Updates"));
        assert!(labels.contains(&"Dev Container"));
    }
    let original = app.dev_container.runtime().unwrap().clone();
    assert_eq!(app.workspace(), Some(workspace.canonicalize().unwrap()));
    assert_eq!(
        original.workspace_folder,
        Path::new("/workspace/sub project")
    );
    assert!(app.window_title().contains("Devcontainer"));
    assert!(
        app.terminals[0]
            .as_ref()
            .unwrap()
            .matches_context(Some(&original.host_workspace), Some(&original))
    );
    wait(|| {
        fs::read_to_string(root.join("docker.log"))
            .unwrap()
            .contains("exec -it")
    });
    let file = workspace.join("file.txt");
    fs::write(&file, "before").unwrap();
    assert!(app.open_file(file.clone()));
    app.buffer = "saved through attached workspace".into();
    app.mark_modified();
    app.save_file();
    assert_eq!(
        fs::read_to_string(file).unwrap(),
        "saved through attached workspace"
    );

    assert_eq!(
        labels(&mut app, &ctx),
        ["Show logs", "Connected to my-container", "Detach"]
    );
    click(&mut app, &ctx, "Show logs");
    crate::test_frame(&ctx, Default::default(), |root| app.toolbar(root));
    assert!(matches!(app.bottom_tab, super::super::logs::Tab::Logs));
    assert_eq!(
        app.logs.source,
        Some(crate::logging::session::Source::DevContainer)
    );
    assert_eq!(app.dev_container.runtime(), Some(&original));

    // A failed save must leave the attached session and dirty buffer intact.
    let blocked_file = workspace.join("cannot-save.txt");
    fs::write(&blocked_file, "original").unwrap();
    assert!(app.open_file(blocked_file.clone()));
    app.buffer = "unsaved container edits".into();
    app.mark_modified();
    fs::remove_file(&blocked_file).unwrap();
    fs::create_dir(&blocked_file).unwrap();
    click(&mut app, &ctx, "Detach");
    assert_eq!(app.dev_container.runtime(), Some(&original));
    assert_eq!(app.active_file, Some(blocked_file.clone()));
    assert_eq!(app.buffer, "unsaved container edits");
    assert!(app.dirty);
    fs::remove_dir(&blocked_file).unwrap();
    fs::write(&blocked_file, "original").unwrap();
    click(&mut app, &ctx, "Detach");
    assert!(app.dev_container.runtime().is_none());
    assert!(!app.dev_container.tick());
    assert!(!app.window_title().contains("Devcontainer"));
    assert_eq!(
        fs::read_to_string(&blocked_file).unwrap(),
        "unsaved container edits"
    );

    // The existing workspace switch must clear an active attachment too.
    app.dev_container = crate::dev_container::DevContainer::attached(args.attachment.unwrap());
    let next = root.join("other-workspace");
    fs::create_dir(&next).unwrap();
    app.switch_workspace(next.clone(), &ctx);
    assert_eq!(app.workspace(), Some(next));
    assert!(app.dev_container.runtime().is_none());
    assert_eq!(
        fs::read_to_string(workspace.join(".gitignore")).unwrap(),
        "keep-this\n"
    );
    assert!(!workspace.join(".devcontainer").exists());
    let log = fs::read_to_string(root.join("docker.log")).unwrap();
    assert!(
        log.lines()
            .all(|line| line.starts_with("inspect ") || line.starts_with("exec "))
    );
}

fn wait(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !predicate() {
        assert!(Instant::now() < deadline, "Attachment test timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn labels(app: &mut EditorApp, ctx: &egui::Context) -> Vec<String> {
    let output = crate::test_frame(ctx, Default::default(), |root| {
        egui::CentralPanel::default().show(root, |ui| app.container_menu(ui, ctx));
    });
    output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if !text.galley.job.text.is_empty() => {
                Some(text.galley.job.text.clone())
            }
            _ => None,
        })
        .collect()
}

fn click(app: &mut EditorApp, ctx: &egui::Context, label: &str) {
    let output = crate::test_frame(ctx, Default::default(), |root| {
        egui::CentralPanel::default().show(root, |ui| app.container_menu(ui, ctx));
    });
    let position = output
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == label => {
                Some(text.visual_bounding_rect().center())
            }
            _ => None,
        })
        .unwrap();
    crate::test_frame(
        ctx,
        egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(position),
                egui::Event::PointerButton {
                    pos: position,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
                egui::Event::PointerButton {
                    pos: position,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ],
            ..Default::default()
        },
        |root| {
            egui::CentralPanel::default().show(root, |ui| app.container_menu(ui, ctx));
        },
    );
}
