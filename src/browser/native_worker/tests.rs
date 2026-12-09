use super::*;
use eframe::egui::{self, Modifiers};
use std::sync::atomic::AtomicUsize;

#[test]
fn repaint_deadlines_coalesce_and_immediate_requests_are_rate_limited() {
    let (sender, incoming) = mpsc::sync_channel(1);
    let schedule = Schedule {
        due: Mutex::new(None),
        sender,
    };
    let now = Instant::now();
    schedule.request(Duration::from_secs(10));
    let later = schedule.deadline(now).unwrap();
    schedule.request(Duration::from_secs(20));
    assert_eq!(schedule.deadline(now), Some(later));
    // A full wake queue must still retain the earlier deadline.
    schedule.request(Duration::ZERO);
    assert_eq!(schedule.deadline(now), Some(now + FRAME_INTERVAL));
    assert!(!schedule.take_due(now, now));
    assert!(schedule.take_due(now + FRAME_INTERVAL, now));
    assert!(schedule.deadline(now).is_none());
    assert_eq!(incoming.try_iter().count(), 1);
    schedule.request(Duration::MAX);
    assert!(schedule.deadline(now).is_none());
}

fn input(epoch: u64, events: Vec<egui::Event>) -> Input {
    Input {
        size: [1200.0, 800.0],
        pixels_per_point: 1.0,
        focused: false,
        events,
        epoch: Some(epoch),
        is_mac: cfg!(target_os = "macos"),
    }
}

#[track_caller]
fn frame(worker: &Worker) -> Box<Frame> {
    match worker
        .incoming
        .recv_timeout(Duration::from_secs(15))
        .unwrap()
    {
        Event::Frame(frame) => frame,
        Event::Failed(error) => panic!("{error}"),
        _ => panic!("Expected a frame"),
    }
}

fn acknowledge(worker: &Worker, reset: bool) {
    worker.sender.send(Command::Applied { reset }).unwrap();
}

#[track_caller]
fn close_result(worker: &Worker, action: CloseAction) -> CloseResult {
    worker.sender.send(Command::Close(action)).unwrap();
    loop {
        match worker
            .incoming
            .recv_timeout(Duration::from_secs(15))
            .unwrap()
        {
            Event::Close(result) => return result,
            Event::Frame(_) => acknowledge(worker, false),
            Event::Failed(error) => panic!("{error}"),
            _ => panic!("Unexpected session event"),
        }
    }
}

fn key_event(key: egui::Key, modifiers: Modifiers, pressed: bool) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed,
        repeat: false,
        modifiers,
    }
}

fn replace_text_events(text: &str, modifiers: Modifiers) -> Vec<egui::Event> {
    // Source begins below the toolbar, tabs, and breadcrumb row.
    let metrics = crate::ui_theme::preset(crate::ui_theme::Appearance::Light).metrics;
    let position = egui::pos2(
        600.0,
        metrics.toolbar_height + metrics.tab_height + 28.0 + metrics.editor_top_padding + 10.0,
    );
    vec![
        egui::Event::PointerMoved(position),
        egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        },
        egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        },
        key_event(egui::Key::A, modifiers, true),
        key_event(egui::Key::A, modifiers, false),
        egui::Event::Text(text.into()),
    ]
}

fn replace_text(worker: &Worker, epoch: u64, text: &str) {
    let mut next = input(epoch, replace_text_events(text, command_modifiers()));
    next.focused = true;
    worker.sender.send(Command::Input(next)).unwrap();
}

fn command_modifiers() -> Modifiers {
    Modifiers::COMMAND
        | if cfg!(target_os = "macos") {
            Modifiers::MAC_CMD
        } else {
            Modifiers::CTRL
        }
}

#[test]
fn native_session_idle_delivery_backpressure_input_close_and_cleanup() {
    const CHILD: &str = "FOCUS_NATIVE_TEST_ROOT";
    let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) else {
        let root = tempfile::tempdir().unwrap();
        let shell = root.path().join("quiet-shell");
        std::fs::write(&shell, "#!/bin/sh\nprintf '%s' \"$$\" > \"$FOCUS_NATIVE_TEST_ROOT/shell-pid\"\nexec sleep 60\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o700)).unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "browser::native_worker::tests::native_session_idle_delivery_backpressure_input_close_and_cleanup", "--nocapture"])
            .env(CHILD, root.path())
            .env("FOCUS_TEST_DATA_HOME", root.path().join("data"))
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env("XDG_CONFIG_HOME", root.path().join("config"))
            .env("SHELL", shell)
            .output().unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    };
    let root = root.canonicalize().unwrap();
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let source = workspace.join("example.txt");
    std::fs::write(&source, "original").unwrap();
    let (_, settings_path) = crate::settings::load_workspace(Some(&workspace)).unwrap();
    crate::settings::write_workspace(
        &settings_path,
        &crate::settings::Settings {
            workspace: Some(workspace.clone()),
            session_workspace: Some(workspace.clone()),
            open_files: vec![source.clone()],
            active_file: Some(source.clone()),
            ..Default::default()
        },
    )
    .unwrap();

    let args = Arguments {
        workspace: Some(workspace.clone()),
        ..Default::default()
    };
    let notifications = Arc::new(AtomicUsize::new(0));
    let count = notifications.clone();
    let worker = Worker::start(&args, move || {
        count.fetch_add(1, Ordering::SeqCst);
    })
    .unwrap();
    let epoch = worker.control.epoch;
    assert!(worker.control.owned);
    worker
        .sender
        .send(Command::Input(input(epoch, vec![])))
        .unwrap();
    let initial = frame(&worker);
    assert!(initial.reset && !initial.textures.is_empty());
    acknowledge(&worker, false);

    // Allow initial layout and font uploads to settle, consuming each snapshot.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        assert!(
            Instant::now() < deadline,
            "Idle native session never settled"
        );
        match worker.incoming.recv_timeout(Duration::from_millis(250)) {
            Ok(Event::Frame(_)) => acknowledge(&worker, false),
            Err(mpsc::RecvTimeoutError::Timeout) => break,
            _ => panic!("Unexpected idle event"),
        }
    }
    assert!(notifications.load(Ordering::SeqCst) > 0);

    let mut resized = input(epoch, vec![]);
    resized.size = [1100.0, 800.0];
    worker.sender.send(Command::Input(resized)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let resized = loop {
        assert!(
            Instant::now() < deadline,
            "Resize frame was never delivered"
        );
        let next = frame(&worker);
        if next.size == [1100.0, 800.0] {
            break next;
        }
        // Late background results can legitimately change the initial view.
        // Apply/acknowledge them as the GUI does, so they cannot block resize.
        acknowledge(&worker, false);
    };
    assert_eq!(resized.size, [1100.0, 800.0]);
    // Hold the frame unacknowledged. Backend input, saving and HTTP still work.
    replace_text(&worker, epoch, "native queued edit");
    assert_eq!(
        close_result(&worker, CloseAction::Check),
        CloseResult::Dirty
    );
    assert_eq!(std::fs::read_to_string(&source).unwrap(), "original");
    assert!(worker.incoming.try_recv().is_err());
    let mut save = input(
        epoch,
        vec![key_event(egui::Key::S, command_modifiers(), true)],
    );
    save.focused = true;
    worker.sender.send(Command::Input(save)).unwrap();
    assert_eq!(
        close_result(&worker, CloseAction::Check),
        CloseResult::Allowed
    );
    assert_eq!(
        std::fs::read_to_string(&source).unwrap(),
        "native queued edit"
    );

    replace_text(&worker, epoch, "second edit");
    assert_eq!(
        close_result(&worker, CloseAction::Check),
        CloseResult::Dirty
    );
    let backup = root.join("backup.txt");
    std::fs::rename(&source, &backup).unwrap();
    std::fs::create_dir(&source).unwrap();
    assert_eq!(
        close_result(&worker, CloseAction::Save),
        CloseResult::SaveFailed
    );
    assert_eq!(
        std::fs::read_to_string(&backup).unwrap(),
        "native queued edit"
    );
    assert_eq!(
        close_result(&worker, CloseAction::Discard),
        CloseResult::Allowed
    );
    std::fs::remove_dir(&source).unwrap();
    std::fs::rename(&backup, &source).unwrap();
    assert_eq!(
        close_result(&worker, CloseAction::Save),
        CloseResult::Allowed
    );
    assert_eq!(std::fs::read_to_string(&source).unwrap(), "second edit");

    let mut copy = input(
        epoch,
        vec![
            egui::Event::Key {
                key: egui::Key::A,
                physical_key: Some(egui::Key::A),
                pressed: true,
                repeat: false,
                modifiers: command_modifiers(),
            },
            egui::Event::Copy,
            egui::Event::Key {
                key: egui::Key::A,
                physical_key: Some(egui::Key::A),
                pressed: false,
                repeat: false,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    copy.focused = true;
    worker.sender.send(Command::Input(copy)).unwrap();
    worker
        .sender
        .send(Command::Close(CloseAction::Check))
        .unwrap();
    acknowledge(&worker, false);
    // A snapshot can arrive before the close reply. Unlike close_result, retain
    // its one-shot commands instead of acknowledging and discarding them.
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut checked = false;
    let mut copied = None;
    while !checked || copied.is_none() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match worker
            .incoming
            .recv_timeout(remaining)
            .expect("Copy frame or close reply was never delivered")
        {
            Event::Close(result) => {
                assert_eq!(result, CloseResult::Allowed);
                checked = true;
            }
            Event::Frame(next) if !next.output.commands.is_empty() => {
                assert!(
                    copied.replace(next).is_none(),
                    "Clipboard command delivered twice"
                );
            }
            Event::Frame(_) => acknowledge(&worker, false),
            Event::Failed(error) => panic!("{error}"),
            _ => panic!("Unexpected copy event"),
        }
    }
    let copied = copied.unwrap();
    assert_eq!(
        copied.output.commands,
        [egui::OutputCommand::CopyText("second edit".into())]
    );

    let record = registry::records().unwrap().pop().unwrap();
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let post = |path: &str| {
        client
            .post(format!("{}/api/{path}", record.endpoint))
            .header("Origin", &record.endpoint)
            .header("X-Focus-Token", &record.token)
            .header("X-Focus-Client", "remote-test")
            .header("X-Focus-Remote", "1")
    };
    assert!(
        !post("connect")
            .send()
            .unwrap()
            .json::<Control>()
            .unwrap()
            .owned
    );
    let remote = post("claim").send().unwrap().json::<Control>().unwrap();
    assert!(remote.owned && remote.epoch > epoch);
    acknowledge(&worker, true);
    let reset = frame(&worker);
    assert!(reset.reset && !reset.textures.is_empty());
    assert!(!reset.control.owned);
    assert_eq!(reset.control.epoch, remote.epoch);
    assert!(
        reset.output.commands.is_empty(),
        "Clipboard command was replayed"
    );
    acknowledge(&worker, false);
    let browser_frame = |events| {
        let mut next = input(remote.epoch, events);
        next.is_mac = true;
        next.focused = true;
        post("frame")
            .json(&next)
            .send()
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Frame>()
            .unwrap()
    };
    let command = Modifiers::COMMAND | Modifiers::MAC_CMD;
    let mut events = replace_text_events("remote Mac edit", command);
    events.push(key_event(egui::Key::F, command, true));
    events.push(key_event(egui::Key::S, Modifiers::CTRL, true));
    let editing = browser_frame(events);
    assert!(editing.dirty);
    assert!(editing.output.ime.is_some(), "Find should own text input");
    assert_eq!(std::fs::read_to_string(&source).unwrap(), "second edit");
    let saved = browser_frame(vec![key_event(egui::Key::S, command, true)]);
    assert!(!saved.dirty);
    assert_eq!(std::fs::read_to_string(&source).unwrap(), "remote Mac edit");
    worker.sender.send(Command::Claim).unwrap();
    let reclaimed = loop {
        let next = frame(&worker);
        if next.control.owned {
            break next;
        }
        acknowledge(&worker, false);
    };
    assert!(reclaimed.control.epoch > remote.epoch);

    let pid: i32 = std::fs::read_to_string(root.join("shell-pid"))
        .unwrap()
        .parse()
        .unwrap();
    let start = Instant::now();
    drop(worker); // No acknowledgment, and no GUI thread, are needed to stop.
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(registry::records().unwrap().is_empty());
    crate::terminal::wait_reaped(pid as u32);
    assert!(settings_path.is_file());

    let invalid = Arguments {
        headless: true,
        workspace: Some(root.join("missing")),
        ..Default::default()
    };
    assert!(Worker::start(&invalid, || {}).is_err());
    assert!(registry::records().unwrap().is_empty());
}
