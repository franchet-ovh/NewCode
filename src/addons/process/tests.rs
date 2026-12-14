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
