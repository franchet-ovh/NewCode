use super::super::installation::load_manifest;
use super::*;
#[test]
fn update_dot_tracks_versions_and_compatibility_even_when_disabled() {
    let root = tempfile::tempdir().unwrap();
    let mut host = running_fixture(root.path());
    host.entries[0].manifest.version = "0.9.0".into();
    host.entries[0].manifest.local_build = Some("20261208T143052123456Z".into());
    host.entries[0].enabled = false;
    host.manager.update_catalog = Some(Catalog {
        schema: 2,
        release: "latest".into(),
        editor_version: String::new(),
        packages: vec![package()],
    });
    assert!(host.has_updates());
    host.open_manager();
    assert!(
        host.has_updates(),
        "Viewing updates must not dismiss the dot"
    );
    host.entries[0].manifest.version = "1.0.0".into();
    assert!(!host.has_updates());
    host.entries[0].manifest.version = "0.9.0".into();
    let catalog = host.manager.update_catalog.as_mut().unwrap();
    catalog.packages[0].editor_version_req = Some(">99.0.0".into());
    assert!(!host.has_updates());
    let catalog = host.manager.update_catalog.as_mut().unwrap();
    catalog.packages[0].editor_version_req = None;
    catalog.packages[0].target = "wrong-platform".into();
    assert!(!host.has_updates());
    host.entries.clear();
    assert!(!host.has_updates());
    assert!(!newer("0.10.0", "1.0.0"));
    assert!(newer("0.10.0", "0.9.0"));
}

#[test]
fn background_catalog_does_not_replace_selected_release() {
    let mut host = Addons::default();
    host.manager.release = "addon_fixture_1.0.0".into();
    host.manager.catalog = Some(Catalog {
        schema: 2,
        release: "selected".into(),
        editor_version: String::new(),
        packages: vec![],
    });
    let (tx, rx) = mpsc::channel();
    host.manager.update_pending = Some(rx);
    tx.send(Ok(Catalog {
        schema: 2,
        release: "latest".into(),
        editor_version: String::new(),
        packages: vec![package()],
    }))
    .unwrap();
    host.update_check_tick(&egui::Context::default());
    assert_eq!(host.manager.catalog.as_ref().unwrap().release, "selected");
    assert_eq!(
        host.manager.update_catalog.as_ref().unwrap().release,
        "latest"
    );
}

fn package() -> Package {
    Package {
        category: String::new(),
        background_agents: false,
        id: "fixture".into(),
        name: "Fixture".into(),
        description: String::new(),
        publisher: String::new(),
        version: "1.0.0".into(),
        protocol: 1,
        editor_version_req: None,
        target: packages::target().unwrap().into(),
        archive: "fixture.tar.gz".into(),
        source_release: None,
        size: 1,
        sha256: "0".repeat(64),
    }
}
fn running_fixture(root: &std::path::Path) -> Addons {
    use std::os::unix::fs::PermissionsExt;
    let directory = root.join("addons/fixture");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("addon.toml"), "category='Test'\nid='fixture'\nname='Fixture'\nversion='1'\nprotocol=1\nexecutable='program'\nicon='icon.png'\npanel='right'\n").unwrap();
    std::fs::write(directory.join("program"), "#!/bin/sh\nwhile IFS= read -r line; do\ncase \"$line\" in *initialize*) printf '%s' \"$line\" > initialize.json;; *shutdown*) exit 0;; esac\ndone\n").unwrap();
    std::fs::set_permissions(
        directory.join("program"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    std::fs::write(directory.join("icon.png"), b"fixture").unwrap();
    let manifest = load_manifest(&directory.join("addon.toml")).unwrap();
    let mut host = Addons::default();
    host.entries.push(Addon {
        manifest,
        directory,
        storage: root.join("data"),
        enabled: true,
        process: None,
        error: None,
        view: View::default(),
        values: BTreeMap::new(),
        icon: None,
        working: false,
        incarnation: 0,
        surface: Default::default(),
        seed: Default::default(),
        status: String::new(),
    });
    host.activate("fixture".into(), &egui::Context::default());
    assert!(host.entries[0].process.is_some());
    host
}

#[test]
fn update_keeps_process_stopped_until_commit_then_restarts() {
    let root = tempfile::tempdir().unwrap();
    let mut host = running_fixture(root.path());
    let ctx = egui::Context::default();
    let prepared =
        packages::prepare_local(root.path(), &host.entries[0].directory.join("addon.toml"))
            .unwrap();
    host.stop_managed("fixture").unwrap();
    host.manager.changing = Some("fixture".into());
    host.activate("fixture".into(), &ctx);
    host.tick(&ctx, false, true);
    assert!(host.entries[0].process.is_none());
    packages::commit(root.path(), prepared).unwrap();
    // Both installation failure and success must release the startup guard.
    let (tx, rx) = mpsc::channel();
    host.manager.pending = Some(rx);
    tx.send(Event::Error("simulated failure".into())).unwrap();
    host.manager_tick(&ctx, &BTreeMap::new());
    assert!(!host.installation_pending("fixture"));
    assert!(host.entries[0].process.is_some());
    assert_eq!(host.manager.error.as_deref(), Some("simulated failure"));
}

#[test]
fn saved_settings_reach_the_addon_only_after_restart() {
    let root = tempfile::tempdir().unwrap();
    let mut host = running_fixture(root.path());
    let started = host.entries[0].process.as_ref().unwrap().started;
    let state = serde_json::json!({"binary_path":"/container tools/opencode","autostart":false});
    host.apply_settings(
        &BTreeMap::new(),
        &[("fixture".into(), state.clone())].into(),
    );
    assert_eq!(host.entries[0].process.as_ref().unwrap().started, started);
    assert_eq!(host.entries[0].seed, state);
    host.manager_action(
        Action::Restart("fixture".into()),
        &egui::Context::default(),
        &mut BTreeMap::new(),
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while host.entries[0].process.is_none() && std::time::Instant::now() < deadline {
        host.tick(&egui::Context::default(), false, true);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_ne!(host.entries[0].process.as_ref().unwrap().started, started);
    let path = host.entries[0].directory.join("initialize.json");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let message: serde_json::Value = loop {
        if let Some(message) = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .filter(|message| message["params"]["context"]["state"] == state)
        {
            break message;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "No initialize message captured"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(message["params"]["context"]["state"], state);
}

#[test]
fn busy_update_is_queued_without_stopping_current_tasks() {
    let root = tempfile::tempdir().unwrap();
    let mut host = running_fixture(root.path());
    let ctx = egui::Context::default();
    let prepared =
        packages::prepare_local(root.path(), &host.entries[0].directory.join("addon.toml"))
            .unwrap();
    host.entries[0].working = true;
    let (tx, rx) = mpsc::channel();
    host.manager.pending = Some(rx);
    tx.send(Event::Prepared(prepared)).unwrap();
    host.manager_tick(&ctx, &BTreeMap::new());
    assert!(host.manager_busy());
    assert!(host.manager.queued.is_some());
    assert!(host.entries[0].process.is_some());
    host.manager_tick(&ctx, &BTreeMap::new());
    assert!(host.manager.queued.is_some());
    host.entries[0].working = false;
    host.host_tasks.insert("fixture".into(), 1);
    assert!(host.upgrade_busy("fixture"));
    assert!(host.ready_upgrade().is_none());
    host.action("fixture", "new-task".into());
    assert!(!host.entries[0].working);
    host.host_tasks.clear();
    assert!(host.ready_upgrade().is_some());
    assert!(!host.manager_busy());
}

#[test]
fn incompatible_packages_cannot_be_selected_for_installation() {
    let mut p = package();
    let mut catalog = Catalog {
        schema: 1,
        release: "v1".into(),
        editor_version: env!("CARGO_PKG_VERSION").into(),
        packages: vec![p.clone()],
    };
    assert!(compatibility(&catalog, &p).is_none());
    p.protocol = 99;
    assert!(compatibility(&catalog, &p).is_some());
    p.protocol = 1;
    p.target = "other-platform".into();
    assert!(compatibility(&catalog, &p).is_some());
    p = package();
    catalog.editor_version = "99.0.0".into();
    assert!(compatibility(&catalog, &p).is_some());
}
#[test]
fn install_choices_hide_incompatible_and_foreign_packages() {
    let mut p = package();
    p.editor_version_req = Some(format!("={}", env!("CARGO_PKG_VERSION")));
    let mut catalog = Catalog {
        schema: 2,
        release: "latest".into(),
        editor_version: String::new(),
        packages: vec![p.clone()],
    };
    assert_eq!(available(&catalog).len(), 1);
    for bad in [
        Package {
            protocol: 99,
            ..p.clone()
        },
        Package {
            target: "foreign-platform".into(),
            ..p.clone()
        },
        Package {
            editor_version_req: Some(">99.0.0".into()),
            ..p.clone()
        },
    ] {
        catalog.packages = vec![bad];
        assert!(available(&catalog).is_empty());
    }
}

#[test]
fn disconnected_worker_releases_manager_controls() {
    let mut host = Addons::default();
    let (sender, receiver) = mpsc::channel();
    host.manager.pending = Some(receiver);
    drop(sender);
    host.manager_tick(&egui::Context::default(), &BTreeMap::new());
    assert!(host.manager.pending.is_none());
    assert!(host.manager.error.as_deref().unwrap().contains("stopped"));
}
#[test]
fn manager_empty_and_filtered_lists_fit_narrow_panels() {
    fn text(shape: &egui::Shape, expected: &str) -> bool {
        match shape {
            egui::Shape::Text(t) => t.galley.job.text == expected,
            egui::Shape::Vec(shapes) => shapes.iter().any(|s| text(s, expected)),
            _ => false,
        }
    }
    let mut host = Addons::default();
    host.manager.catalog = Some(Catalog {
        schema: 1,
        release: "v1".into(),
        editor_version: env!("CARGO_PKG_VERSION").into(),
        packages: vec![package()],
    });
    host.manager.installed = false;
    host.manager.detail_visible = true;
    host.manager.selected = Some("fixture".into());
    let ctx = egui::Context::default();
    let mut disabled = BTreeMap::new();
    for (width, installed, query, expected) in [
        (150.0, false, "fixture", "Fixture\n1.0.0"),
        (
            260.0,
            false,
            "absent",
            "No compatible addons match this editor, platform, and search.",
        ),
        (500.0, true, "", "No installed addons match this search."),
    ] {
        host.manager.installed = installed;
        host.manager.query = query.into();
        let output = crate::test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 700.0),
                )),
                ..Default::default()
            },
            |ui| {
                egui::Panel::left("manager-test")
                    .exact_size(width)
                    .show(ui, |ui| {
                        let available = ui.available_width();
                        host.manager_sidebar(ui, &mut disabled);
                        assert!(
                            ui.min_rect().width() <= available + 1.0,
                            "available={available} used={:?}",
                            ui.min_rect()
                        );
                    });
                egui::CentralPanel::default().show(ui, |ui| {
                    assert!(host.manager_central(ui, &mut disabled));
                });
            },
        );
        assert!(output.shapes.iter().any(|s| text(&s.shape, expected)));
    }
}
