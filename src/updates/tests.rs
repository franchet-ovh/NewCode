use super::*;
#[test]
fn next_startup_executes_new_binary_with_original_context() {
    const CHILD: &str = "FOCUS_UPDATE_TEST_TRANSACTION";
    if let Some(directory) = std::env::var_os(CHILD) {
        let directory = std::path::PathBuf::from(directory);
        let pending = install::load(&directory).unwrap().unwrap();
        let executable = pending.entries[0].target.clone();
        let _lock = install::Lock::acquire(&directory).unwrap();
        activate(&directory, pending, &executable).unwrap();
        panic!("exec should replace the process");
    }
    let root = tempfile::tempdir().unwrap();
    let (directory, targets) = install::tests::fixture(root.path());
    install::prepare(
        &directory,
        targets,
        false,
        &install::tests::archive(root.path(), "9.0.0"),
        "9.0.0",
    )
    .unwrap();
    let output = root.path().join("output");
    let args = [
        "--exact",
        "updates::tests::next_startup_executes_new_binary_with_original_context",
        "--nocapture",
    ];
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(args)
        .current_dir(root.path())
        .env(CHILD, &directory)
        .env("FOCUS_UPDATE_TEST_INHERITED", "preserved")
        .env("FOCUS_UPDATE_TEST_OUTPUT", &output)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let contents = std::fs::read_to_string(output).unwrap();
    assert_eq!(
        contents,
        format!(
            "{}\npreserved\n{}\n",
            root.path().canonicalize().unwrap().display(),
            args.join("\n")
        )
    );
    let pending = install::load(&directory).unwrap().unwrap();
    assert!(pending.phase == install::Phase::Applied);
    // The next entrypoint cleans the completed transaction without reinstalling.
    activate(&directory, pending, Path::new("unused")).unwrap();
    assert!(install::load(&directory).unwrap().is_none());
}

#[test]
fn settings_controls_show_update_states_and_allow_retry() {
    let ctx = egui::Context::default();
    let mut updates = Updates::default();
    let (sender, receiver) = mpsc::channel();

    let frame = |updates: &mut Updates, events| {
        crate::test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(360.0, 420.0),
                )),
                events,
                ..Default::default()
            },
            |ui| updates.settings_controls(ui, 44.0),
        )
    };
    let position = |output: &egui::FullOutput, label: &str| {
        output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
    };
    let click = |updates: &mut Updates, pos| {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(updates, vec![egui::Event::PointerMoved(pos), button(true)]);
        frame(updates, vec![button(false)])
    };

    let output = frame(&mut updates, vec![]);
    assert!(position(&output, "Editor updates have not been checked").is_some());
    assert!(position(&output, "Download a published release").is_none());

    updates.pending = Some(receiver);
    updates.last_check = Some(Instant::now());
    sender.send(Event::Progress("Downloading…".into())).unwrap();
    updates.tick(&ctx);
    let output = frame(&mut updates, vec![]);
    assert!(position(&output, "Downloading…").is_some());
    let check = position(&output, "Check for editor updates").unwrap();
    click(&mut updates, check);
    assert!(!updates.enabled);
    assert!(updates.last_check.is_some());

    let ready = "Update ready — 9.0.0 available at next startup";
    sender.send(Event::Finished(Ok(ready.into()))).unwrap();
    updates.tick(&ctx);
    let output = frame(&mut updates, vec![]);
    assert!(position(&output, ready).is_some());
    assert!(position(&output, "Download a published release").is_none());

    let (sender, receiver) = mpsc::channel();
    updates.pending = Some(receiver);
    sender.send(Event::Finished(Err("offline".into()))).unwrap();
    updates.tick(&ctx);
    let output = frame(&mut updates, vec![]);
    assert!(position(&output, "Editor update failed: offline").is_some());
    let release = position(&output, "Download a published release").unwrap();
    let release_output = click(&mut updates, release);
    assert!(
        release_output
            .platform_output
            .commands
            .iter()
            .any(|command| {
                matches!(command, egui::OutputCommand::OpenUrl(url) if url.url == RELEASES)
            })
    );

    let check = position(&output, "Check for editor updates").unwrap();
    click(&mut updates, check);
    assert!(updates.enabled);
    assert!(updates.last_check.is_none());
}
