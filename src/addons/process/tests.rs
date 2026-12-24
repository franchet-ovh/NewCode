use super::*;
use std::os::unix::fs::PermissionsExt;
#[test]
fn retirement_drains_full_ui_queues_and_saves_the_final_snapshot_before_unlocking() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("addons/fixture");
    std::fs::create_dir_all(&directory).unwrap();
    let program = directory.join("program");
    std::fs::write(&program, "#!/bin/sh\nIFS= read -r init\ni=0\nwhile [ $i -lt 300 ]; do printf '%s\\n' '{\"method\":\"panel.status\",\"jsonrpc\":\"2.0\",\"params\":{\"generation\":7,\"state\":\"busy\"}}'; i=$((i+1)); done\nwhile IFS= read -r line; do case \"$line\" in *shutdown*) printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"method\":\"state.changed\",\"params\":{\"generation\":7,\"state\":{\"draft\":\"final unsent draft\"}}}'; exit 0;; esac; done\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let manifest = Manifest {
        id: "fixture".into(),
        executable: "program".into(),
        ..Default::default()
    };
    let context = Context {
        generation: 7,
        storage: root.path().join("data"),
        ..Default::default()
    };
    let process =
        Process::start(&directory, &manifest, &context, &egui::Context::default()).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    process
        .retire()
        .recv_timeout(Duration::from_secs(4))
        .unwrap();
    assert_eq!(
        super::super::persistence::load(&context)["draft"],
        "final unsent draft"
    );
    super::super::packages::Lease::acquire(directory.parent().unwrap(), "fixture", false).unwrap();
}

#[test]
fn restarted_addons_receive_their_selected_log_level() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("addons/fixture");
    std::fs::create_dir_all(&directory).unwrap();
    let program = directory.join("program");
    std::fs::write(
        &program,
        "#!/bin/sh\nprintf '%s' \"$FOCUS_ADDON_LOG_LEVEL\" > level.txt\nwhile IFS= read -r line; do case \"$line\" in *shutdown*) exit 0;; esac; done\n",
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let manifest = Manifest {
        id: "fixture".into(),
        executable: "program".into(),
        ..Default::default()
    };
    let context = Context {
        generation: 1,
        storage: root.path().join("data"),
        ..Default::default()
    };
    let ctx = egui::Context::default();
    for level in [crate::logging::Level::Debug, crate::logging::Level::Warn] {
        let binding =
            super::super::packages::Binding::legacy_fixture(&directory, &manifest).unwrap();
        let process = Process::start_bound(Arc::new(binding), &context, &ctx, level).unwrap();
        let expected = level.environment_name();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if std::fs::read_to_string(directory.join("level.txt"))
                .ok()
                .as_deref()
                == Some(expected.as_str())
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Addon did not receive selected log level"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        process.stop_now();
    }
}
