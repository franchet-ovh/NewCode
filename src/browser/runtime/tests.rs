use super::*;
use crate::logging::Arguments;
use eframe::egui;

#[test]
fn shared_frames_control_epochs_transients_and_expiry() {
    if std::env::var_os("FOCUS_RUNTIME_TEST").is_none() {
        let root = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "browser::runtime::tests::shared_frames_control_epochs_transients_and_expiry",
                "--nocapture",
            ])
            .env("FOCUS_RUNTIME_TEST", "1")
            .env("SHELL", "/bin/sh")
            .env("FOCUS_TEST_DATA_HOME", root.path().join("data"))
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env("XDG_CONFIG_HOME", root.path().join("config"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let mut runtime = Runtime::new(&Arguments::default());
    let local = runtime.connect("local", false);
    assert!(local.owned);
    assert!(!runtime.connect("remote", true).owned);
    let input = |epoch, size| Input {
        epoch: Some(epoch),
        is_mac: false,
        size,
        pixels_per_point: 1.0,
        focused: true,
        events: vec![],
    };
    let local_frame = runtime
        .frame("local", input(local.epoch, [1200.0, 800.0]))
        .unwrap()
        .unwrap();
    // Test identical-frame suppression independently of background editor
    // work: a live worker may legitimately deliver late Git or font updates.
    for _ in 0..40 {
        runtime.publish(runtime.latest.clone().unwrap());
        assert!(runtime.snapshot("local").unwrap().is_none());
    }
    let observer = runtime
        .frame("remote", input(local.epoch, [600.0, 400.0]))
        .unwrap()
        .unwrap();
    assert_eq!(observer.size, local_frame.size);
    assert!(observer.reset && !observer.textures.is_empty());
    let remote = runtime.claim("remote");
    assert!(remote.owned && remote.epoch > local.epoch);
    runtime
        .frame("remote", input(remote.epoch, [1000.0, 700.0]))
        .unwrap();
    let stale = runtime
        .frame("local", input(local.epoch, [2000.0, 1500.0]))
        .unwrap()
        .unwrap();
    assert_eq!(stale.size, [1000.0, 700.0]);
    assert!(!stale.control.owned);
    let mut frame = runtime.renderer.render_frame(None, true).unwrap();
    frame
        .output
        .commands
        .push(egui::OutputCommand::CopyText("controller-only".into()));
    frame.paste = true;
    runtime.publish(frame);
    if let Some(observer) = runtime.snapshot("local").unwrap() {
        assert!(observer.output.commands.is_empty() && !observer.paste);
    }
    let delivered = runtime.snapshot("remote").unwrap().unwrap();
    assert_eq!(delivered.output.commands.len(), 1);
    assert!(delivered.paste);
    assert!(runtime.snapshot("remote").unwrap().is_none());
    // Lagging viewers receive a complete texture atlas after delta retention expires.
    for number in 0..70 {
        let mut frame = runtime.latest.clone().unwrap();
        frame.title = Some(format!("Revision {number}"));
        runtime.publish(frame);
    }
    let replay = runtime.snapshot("local").unwrap().unwrap();
    assert!(replay.reset && replay.textures.iter().all(|texture| texture.pos.is_none()));
    let mut frame = runtime.latest.clone().unwrap();
    frame
        .output
        .commands
        .push(egui::OutputCommand::CopyText("old-owner".into()));
    runtime.publish(frame);
    let reclaimed = runtime.claim("local");
    assert!(reclaimed.owned);
    assert!(
        runtime
            .snapshot("remote")
            .unwrap()
            .unwrap()
            .output
            .commands
            .is_empty()
    );
    runtime.viewers.get_mut("local").unwrap().last_seen = Instant::now() - Duration::from_secs(31);
    runtime.tick();
    assert!(!runtime.known("local"));
    assert!(runtime.control("remote").owner.is_none());
    let previous = runtime.control("remote").epoch;
    runtime.claim("unknown");
    assert_eq!(runtime.control("remote").epoch, previous);
}
