//! Built-in addon management, with background catalog/download/install work.
use super::*;
use super::{
    catalog,
    packages::{self, Prepared, Receipt},
};
use crate::ui_theme as theme;
use focus_addon_sdk::{Catalog, Package};

pub(super) enum Event {
    Progress(String),
    Catalog(Catalog),
    Prepared(Prepared),
    Installed(Manifest, Receipt),
    Removed(String),
    Error(String),
    RuntimeImported(String),
}
pub(super) struct Manager {
    pub requested: bool,
    pub detail_visible: bool,
    installed: bool,
    query: String,
    pub(super) selected: Option<String>,
    release: String,
    catalog: Option<Catalog>,
    receipts: BTreeMap<String, Receipt>,
    pending: Option<mpsc::Receiver<Event>>,
    progress: String,
    error: Option<String>,
    uninstall: Option<String>,
    restart: Option<String>,
    queued: Option<Prepared>,
    changing: Option<String>,
    settings: Option<settings::Draft>,
    settings_update: Option<settings::SettingsUpdate>,
    agent_parallelism: Option<(u64, String)>,
    update_checks: bool,
    update_checked: Option<std::time::Instant>,
    update_pending: Option<mpsc::Receiver<Result<Catalog, String>>>,
    update_catalog: Option<Catalog>,
    agent_install: bool,
}
impl Default for Manager {
    fn default() -> Self {
        Self {
            requested: false,
            detail_visible: false,
            installed: true,
            query: String::new(),
            selected: None,
            release: "latest".into(),
            catalog: None,
            receipts: BTreeMap::new(),
            pending: None,
            progress: String::new(),
            error: None,
            uninstall: None,
            restart: None,
            queued: None,
            changing: None,
            settings: None,
            settings_update: None,
            agent_parallelism: None,
            update_checks: false,
            update_checked: None,
            update_pending: None,
            update_catalog: None,
            agent_install: false,
        }
    }
}
impl Addons {
    pub fn enable_update_checks(&mut self) {
        self.manager.update_checks = !cfg!(test);
    }

    pub fn has_updates(&self) -> bool {
        self.manager.update_catalog.as_ref().is_some_and(|catalog| {
            available(catalog).iter().any(|package| {
                self.entries.iter().any(|addon| {
                    addon.manifest.id == package.id
                        && newer(&package.version, &addon.manifest.version)
                })
            })
        })
    }

    fn update_check_tick(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.manager.update_pending {
            match rx.try_recv() {
                Ok(result) => {
                    match result {
                        Ok(catalog) => {
                            // Never replace a release explicitly selected in the manager.
                            if self.manager.release == "latest" && !self.manager_busy() {
                                self.manager.catalog = Some(catalog.clone());
                            }
                            self.manager.update_catalog = Some(catalog);
                        }
                        Err(error) => log::warn!("Addon update check failed: {error}"),
                    }
                    self.manager.update_pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.manager.update_pending = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.manager.update_checks
            && self.manager.update_pending.is_none()
            && self
                .manager
                .update_checked
                .is_none_or(|t| t.elapsed() >= crate::updates::INTERVAL)
        {
            self.manager.update_checked = Some(std::time::Instant::now());
            let (tx, rx) = mpsc::channel();
            self.manager.update_pending = Some(rx);
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(catalog::fetch("latest"));
                ctx.request_repaint();
            });
        }
        if self.manager.update_checks {
            let remaining = self
                .manager
                .update_checked
                .map(|t| crate::updates::INTERVAL.saturating_sub(t.elapsed()))
                .unwrap_or(crate::updates::INTERVAL);
            ctx.request_repaint_after(remaining.max(std::time::Duration::from_secs(1)));
        }
    }

    pub fn take_settings_update(&mut self) -> Option<settings::SettingsUpdate> {
        self.manager.settings_update.take()
    }

    pub fn settings_saved(&mut self, result: Result<(), String>) {
        if self.manager.selected.as_deref() == Some("agents") {
            self.manager.error = result.err();
        } else if let Some(draft) = &mut self.manager.settings {
            draft.saved(result);
        }
    }

    pub fn manager_has_detail(&self) -> bool {
        self.manager.detail_visible && self.manager.selected.is_some()
    }

    pub fn manager_busy(&self) -> bool {
        self.manager.pending.is_some() || self.manager.queued.is_some()
    }

    pub(super) fn installation_pending(&self, id: &str) -> bool {
        self.manager.changing.as_deref() == Some(id)
            || self
                .manager
                .queued
                .as_ref()
                .is_some_and(|p| p.manifest.id == id)
    }

    fn ready_upgrade(&mut self) -> Option<Prepared> {
        if self
            .manager
            .queued
            .as_ref()
            .is_some_and(|p| !self.upgrade_busy(&p.manifest.id))
        {
            self.manager.queued.take()
        } else {
            None
        }
    }

    fn upgrade_busy(&self, id: &str) -> bool {
        self.entries
            .iter()
            .any(|a| a.manifest.id == id && a.working)
            || self.host_tasks.get(id).copied().unwrap_or(0) > 0
            || self.confirm.as_ref().is_some_and(|task| task.addon == id)
            || self.assistant_pending(id)
    }
}
enum Action {
    Fetch,
    Local,
    Rescan,
    Install(Package, String),
    Enable(String, bool),
    Restart(String),
    Credentials(String),
    Remove(String),
}

#[cfg(test)]
mod tests {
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
        let state =
            serde_json::json!({"binary_path":"/container tools/opencode","autostart":false});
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
}
fn newer(candidate: &str, installed: &str) -> bool {
    match (
        semver::Version::parse(candidate),
        semver::Version::parse(installed),
    ) {
        (Ok(candidate), Ok(installed)) => candidate > installed,
        _ => false,
    }
}

fn compatibility(catalog: &Catalog, package: &Package) -> Option<String> {
    if catalog.schema == 1 && catalog.editor_version != env!("CARGO_PKG_VERSION") {
        Some(format!(
            "Requires editor {}; this editor is {}",
            catalog.editor_version,
            env!("CARGO_PKG_VERSION")
        ))
    } else if let Err(reason) = focus_addon_sdk::check_compatibility(
        package.editor_version_req.as_deref(),
        package.protocol,
        env!("CARGO_PKG_VERSION"),
    ) {
        Some(reason)
    } else if Some(package.target.as_str()) != packages::target() {
        Some(format!("Not built for this platform ({})", package.target))
    } else {
        None
    }
}
fn available(catalog: &Catalog) -> Vec<Package> {
    let mut map = BTreeMap::new();
    for p in &catalog.packages {
        if compatibility(catalog, p).is_some() {
            continue;
        }
        if !map.contains_key(&p.id) || Some(p.target.as_str()) == packages::target() {
            map.insert(p.id.clone(), p.clone());
        }
    }
    map.into_values().collect()
}
fn state(addon: &Addon) -> &'static str {
    if addon.error.is_some() {
        "Error"
    } else if !addon.enabled {
        "Disabled"
    } else if addon.working {
        "Working"
    } else if addon.process.as_ref().is_some_and(|p| p.ready) {
        "Running"
    } else if addon.process.is_some() {
        "Starting"
    } else {
        "Stopped"
    }
}

impl Addons {
    pub fn dismiss_manager_detail(&mut self) {
        self.manager.detail_visible = false;
    }

    pub fn open_manager(&mut self) {
        if self.manager.release == "latest"
            && !self.manager_busy()
            && let Some(catalog) = &self.manager.update_catalog
        {
            self.manager.catalog = Some(catalog.clone());
        }
        self.manager.requested = true;
        self.manager.detail_visible = true;
        if let Ok(root) = crate::app_paths::data_root() {
            self.manager.receipts = self
                .entries
                .iter()
                .filter_map(|a| {
                    packages::receipt(&root, &a.manifest.id).map(|r| (a.manifest.id.clone(), r))
                })
                .collect();
        }
    }
    pub fn take_manager_request(&mut self) -> bool {
        std::mem::take(&mut self.manager.requested)
    }
    fn worker(
        &mut self,
        ctx: &egui::Context,
        label: &str,
        job: impl FnOnce(mpsc::Sender<Event>) -> Result<Event, String> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        self.manager.pending = Some(rx);
        self.manager.progress = label.into();
        self.manager.error = None;
        let ctx = ctx.clone();
        let operation = label.to_owned();
        log::info!("Addon manager started: {operation}");
        std::thread::spawn(move || {
            let result = job(tx.clone()).unwrap_or_else(|error| {
                log::warn!("Addon manager failed ({operation}): {error}");
                Event::Error(error)
            });
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }
    fn manager_action(
        &mut self,
        action: Action,
        ctx: &egui::Context,
        enabled_settings: &mut BTreeMap<String, bool>,
    ) {
        if self.manager_busy() {
            return;
        }
        match action {
            Action::Rescan => {
                self.discover(enabled_settings);
                self.open_manager();
                self.manager.requested = false;
            }
            Action::Fetch => {
                let tag = self.manager.release.clone();
                self.worker(ctx, "Loading release catalog…", move |_| {
                    catalog::fetch(&tag).map(Event::Catalog)
                });
            }
            Action::Local => {
                crate::file_picker::request(ctx, crate::file_picker::Purpose::Addon, None)
            }
            Action::Install(package, release) => {
                let root = match crate::app_paths::data_root() {
                    Ok(p) => p,
                    Err(e) => {
                        self.manager.error = Some(e.to_string());
                        return;
                    }
                };
                self.worker(ctx, "Downloading addon…", move |tx| {
                    let download = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
                    catalog::download(&release, &package, download.path(), |text| {
                        let _ = tx.send(Event::Progress(text));
                    })?;
                    let _ = tx.send(Event::Progress("Checking archive and checksum…".into()));
                    packages::prepare_archive(&root, download.path(), Some((&package, &release)))
                        .map(Event::Prepared)
                });
            }
            Action::Enable(id, enabled) => {
                if id == "agents"
                    && !enabled
                    && self.host_tasks.get("agents").copied().unwrap_or(0) > 0
                {
                    self.manager.error =
                        Some("Wait for the current agent Git operation to finish".into());
                    return;
                }
                enabled_settings.insert(id.clone(), enabled);
                if let Some(addon) = self.entries.iter_mut().find(|a| a.manifest.id == id) {
                    addon.enabled = enabled;
                    if !enabled {
                        if let Some(process) = addon.process.take() {
                            self.retiring.insert(id.clone(), process.retire());
                        }
                        addon.working = false;
                    }
                }
                if !enabled && self.active.as_ref() == Some(&id) {
                    self.active = None;
                    self.detail = false;
                }
            }
            Action::Restart(id) => {
                if id == "agents" && self.host_tasks.get("agents").copied().unwrap_or(0) > 0 {
                    self.manager.error =
                        Some("Wait for the current agent Git operation to finish".into());
                    return;
                }
                if let Some(addon) = self.entries.iter_mut().find(|a| a.manifest.id == id) {
                    if let Some(process) = addon.process.take() {
                        self.retiring.insert(id.clone(), process.retire());
                    }
                    addon.error = None;
                    addon.working = false;
                }
                self.activate(id, ctx);
            }
            Action::Credentials(id) => {
                self.credentials = Some(Credentials {
                    addon: id,
                    secret: String::new(),
                    result: String::new(),
                    pending: None,
                })
            }
            Action::Remove(id) => self.manager.uninstall = Some(id),
        }
    }
    fn stop_managed(&mut self, id: &str) -> Result<(), String> {
        if id == "agents" && self.host_tasks.get(id).copied().unwrap_or(0) > 0 {
            return Err("Wait for the current agent Git operation to finish".into());
        }
        if let Some(addon) = self.entries.iter_mut().find(|a| a.manifest.id == id) {
            if addon.working {
                return Err("Wait for this addon's current operation to finish before changing its installation".into());
            }
            if let Some(process) = addon.process.take() {
                if addon.enabled {
                    self.manager.restart = Some(id.into());
                }
                if process.is_container() {
                    self.retiring.insert(id.into(), process.retire());
                } else {
                    process.stop_now();
                }
            }
        }
        Ok(())
    }
    pub(crate) fn install_local(&mut self, ctx: &egui::Context, source: std::path::PathBuf) {
        if self.manager_busy() {
            return;
        }
        let root = match crate::app_paths::data_root() {
            Ok(path) => path,
            Err(error) => {
                self.manager.error = Some(error.to_string());
                return;
            }
        };
        self.worker(ctx, "Validating local addon…", move |_| {
            if source
                .extension()
                .is_some_and(|extension| extension == "toml")
            {
                packages::prepare_local(&root, &source)
            } else {
                if let Some(message) = container::import(&source)? {
                    return Ok(Event::RuntimeImported(message));
                }
                packages::prepare_archive(&root, &source, None)
            }
            .map(Event::Prepared)
        });
    }
    pub fn manager_tick(&mut self, ctx: &egui::Context, enabled_settings: &BTreeMap<String, bool>) {
        self.update_check_tick(ctx);
        let mut events = Vec::new();
        if let Some(receiver) = &self.manager.pending {
            loop {
                match receiver.try_recv() {
                    Ok(event) => events.push(event),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if events
                            .iter()
                            .all(|event| matches!(event, Event::Progress(_)))
                        {
                            events.push(Event::Error(
                                "The addon task stopped before completing. Retry the operation."
                                    .into(),
                            ));
                        }
                        break;
                    }
                }
            }
        }
        if let Some(prepared) = self.ready_upgrade() {
            events.push(Event::Prepared(prepared));
        }
        for event in events {
            match event {
                Event::RuntimeImported(message) => {
                    self.manager.progress = message;
                    self.manager.pending = None;
                }
                Event::Progress(text) => self.manager.progress = text,
                Event::Catalog(catalog) => {
                    if catalog.release == "latest" {
                        self.manager.update_catalog = Some(catalog.clone());
                    }
                    self.manager.catalog = Some(catalog);
                    self.manager.pending = None;
                    self.manager.progress = "Catalog ready".into();
                }
                Event::Prepared(prepared) => {
                    let id = prepared.manifest.id.clone();
                    if self.upgrade_busy(&id) {
                        self.manager.pending = None;
                        self.manager.progress = "Waiting for addon tasks to finish…".into();
                        self.manager.queued = Some(prepared);
                        continue;
                    }
                    let root = match crate::app_paths::data_root() {
                        Ok(root) => root,
                        Err(e) => {
                            self.manager.pending = None;
                            self.manager.error = Some(e.to_string());
                            continue;
                        }
                    };
                    if let Err(error) = self.stop_managed(&id) {
                        self.manager.pending = None;
                        self.manager.error = Some(error);
                        continue;
                    }
                    self.manager.changing = Some(id);
                    let retirement = self.retiring.remove(&prepared.manifest.id);
                    self.worker(ctx, "Installing addon…", move |_| {
                        if let Some(done) = retirement {
                            done.recv().map_err(|_| "Addon retirement failed")?;
                        }
                        packages::commit(&root, prepared).map(|(m, r)| Event::Installed(m, r))
                    });
                }
                Event::Installed(manifest, receipt) => {
                    self.manager.changing = None;
                    self.manager.pending = None;
                    let id = manifest.id.clone();
                    let is_harness = manifest.category == "IA Harness";
                    if let Ok(root) = crate::app_paths::data_root() {
                        let storage = match self.addon_storage(&id) {
                            Ok(storage) => storage,
                            Err(error) => {
                                self.manager.error = Some(error);
                                continue;
                            }
                        };
                        let seed = self
                            .entries
                            .iter()
                            .find(|a| a.manifest.id == id)
                            .map(|a| a.seed.clone())
                            .unwrap_or_default();
                        self.entries.retain(|a| a.manifest.id != id);
                        self.entries.push(Addon {
                            directory: root.join("addons").join(&id),
                            storage,
                            enabled: !self.suppressed.contains(&id)
                                && enabled_settings
                                    .get(&id)
                                    .copied()
                                    .unwrap_or(manifest.enabled_by_default),
                            manifest,
                            error: None,
                            process: None,
                            view: View::default(),
                            values: BTreeMap::new(),
                            icon: None,
                            working: false,
                            incarnation: 0,
                            surface: Default::default(),
                            seed,
                            status: String::new(),
                        });
                        self.entries
                            .sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
                    }
                    self.manager.receipts.insert(id.clone(), receipt);
                    if self.manager.agent_install && is_harness {
                        self.manager.selected = Some("agents".into());
                        self.manager.agent_install = false;
                    } else {
                        self.manager.selected = Some(id);
                    }
                    self.manager.detail_visible = true;
                    self.manager.installed = true;
                    self.manager.progress = "Addon installed".into();
                    if let Some(id) = self.manager.restart.take() {
                        self.activate(id, ctx);
                    }
                }
                Event::Removed(id) => {
                    self.manager.changing = None;
                    self.manager.pending = None;
                    self.manager.restart = None;
                    self.entries.retain(|a| a.manifest.id != id);
                    self.manager.receipts.remove(&id);
                    if self.active.as_ref() == Some(&id) {
                        self.active = None;
                        self.detail = false;
                    }
                    self.manager.selected = None;
                    self.manager.progress = "Addon uninstalled".into();
                }
                Event::Error(error) => {
                    self.manager.changing = None;
                    self.manager.pending = None;
                    self.manager.error = Some(error);
                    if let Some(id) = self.manager.restart.take() {
                        self.activate(id, ctx);
                    }
                }
            }
        }
        if self.manager_busy() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
    pub fn manager_sidebar(
        &mut self,
        ui: &mut egui::Ui,
        enabled_settings: &mut BTreeMap<String, bool>,
    ) {
        // With an on-screen keyboard, controls and results must scroll together.
        if ui.available_height() < 350.0 {
            egui::ScrollArea::vertical()
                .id_salt("addon_manager_compact")
                .min_scrolled_height(0.0)
                .auto_shrink([false, false])
                .show(ui, |ui| self.manager_sidebar_content(ui, enabled_settings));
        } else {
            self.manager_sidebar_content(ui, enabled_settings);
        }
    }

    fn manager_sidebar_content(
        &mut self,
        ui: &mut egui::Ui,
        enabled_settings: &mut BTreeMap<String, bool>,
    ) {
        theme::panel_header(ui, "Addons");
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.manager.installed, true, "Installed");
            ui.selectable_value(&mut self.manager.installed, false, "Browse catalog");
        });
        theme::text_field(
            ui,
            "addon_search",
            "Find an addon",
            &mut self.manager.query,
            false,
            "Search addons…",
            "",
        );
        ui.add_enabled_ui(!self.manager_busy(), |ui| {
            ui.horizontal_wrapped(|ui| {
                if theme::role_button(ui, "Install local…", theme::ButtonRole::Secondary).clicked()
                {
                    action = Some(Action::Local);
                }
                if theme::role_button(ui, "Refresh", theme::ButtonRole::Secondary).clicked() {
                    action = Some(Action::Fetch);
                }
            });
            ui.collapsing("Options", |ui| {
                theme::text_field(
                    ui,
                    "addon_release",
                    "Release tag",
                    &mut self.manager.release,
                    false,
                    "latest",
                    "Choose a release, or use latest.",
                );
                if theme::role_button(ui, "Rescan installed", theme::ButtonRole::Quiet).clicked() {
                    action = Some(Action::Rescan);
                }
            });
        });
        if self.manager_busy() {
            ui.spinner();
        }
        if !self.manager.progress.is_empty() {
            theme::text(ui, &self.manager.progress, focus_addon_sdk::TextRole::Muted);
        }
        if let Some(error) = &self.manager.error {
            theme::text(ui, error, focus_addon_sdk::TextRole::Error);
        }
        if let Some(notice) = &self.notice {
            theme::text(ui, notice, focus_addon_sdk::TextRole::Error);
        }
        ui.separator();
        let query = self.manager.query.to_lowercase();
        let rows: Vec<(String, String, String)> = if self.manager.installed {
            self.entries
                .iter()
                .filter(|a| {
                    format!(
                        "{} {} {} {}",
                        a.manifest.id, a.manifest.name, a.manifest.description, a.manifest.category
                    )
                    .to_lowercase()
                    .contains(&query)
                })
                .map(|a| {
                    (
                        a.manifest.id.clone(),
                        a.manifest.name.clone(),
                        format!(
                            "{} · {} · {}",
                            a.manifest.category,
                            a.manifest.display_version(),
                            state(a)
                        ),
                    )
                })
                .collect()
        } else {
            self.manager
                .catalog
                .as_ref()
                .map(|c| {
                    available(c)
                        .into_iter()
                        .filter(|p| {
                            format!("{} {} {}", p.id, p.name, p.description)
                                .to_lowercase()
                                .contains(&query)
                        })
                        .map(|p| (p.id, p.name, p.version))
                        .collect()
                })
                .unwrap_or_default()
        };
        egui::ScrollArea::vertical()
            .id_salt("addon_manager_list")
            .min_scrolled_height(0.0)
            .show(ui, |ui| {
                if rows.is_empty() {
                    ui.label(if self.manager.installed {
                        "No installed addons match this search."
                    } else {
                        if self.manager.catalog.is_some() {
                            "No compatible addons match this editor, platform, and search."
                        } else {
                            "Refresh a release catalog to browse available addons."
                        }
                    });
                }
                for (id, name, detail) in rows {
                    if theme::list_row(
                        ui,
                        &name,
                        &detail,
                        self.manager.selected.as_ref() == Some(&id),
                    )
                    .clicked()
                    {
                        self.manager.selected = Some(id);
                        self.manager.detail_visible = true;
                    }
                }
            });
        if let Some(action) = action {
            self.manager_action(action, ui.ctx(), enabled_settings);
        }
    }
    pub fn manager_central(
        &mut self,
        ui: &mut egui::Ui,
        enabled_settings: &mut BTreeMap<String, bool>,
    ) -> bool {
        if !self.manager.detail_visible {
            return false;
        }
        let mut action = if self.manager.selected.as_deref() == Some("agents") {
            self.agents_setup(ui)
        } else {
            None
        };
        let mut back = false;
        let manager_busy = self.manager_busy();
        egui::ScrollArea::vertical()
            .id_salt("addon_manager_details")
            .show(ui, |ui| {
                egui::Frame::new().inner_margin(20).show(ui, |ui| {
                    let Some(id) = self.manager.selected.clone() else {
                        theme::empty_state(
                            ui,
                            "Manage addons",
                            "Select an installed addon, or browse the catalog to find a package.",
                        );
                        return;
                    };
                    let installed = self.entries.iter().find(|a| a.manifest.id == id);
                    let remote = self
                        .manager
                        .catalog
                        .as_ref()
                        .and_then(|c| available(c).into_iter().find(|p| p.id == id));
                    ui.horizontal_wrapped(|ui| {
                        ui.heading(
                            installed
                                .map(|a| a.manifest.name.as_str())
                                .or_else(|| remote.as_ref().map(|p| p.name.as_str()))
                                .unwrap_or(&id),
                        );
                        back = theme::role_button(ui, "Back to editor", theme::ButtonRole::Quiet)
                            .clicked();
                    });
                    theme::text(ui, &id, focus_addon_sdk::TextRole::Muted);
                    ui.add_space(16.0);
                    if let Some(addon) = installed {
                        theme::card(ui, |ui| {
                            let c = theme::colors(ui);
                            theme::badge(
                                ui,
                                &state(addon),
                                if addon.enabled { c.success } else { c.muted },
                                if addon.enabled {
                                    c.success_soft
                                } else {
                                    c.chrome
                                },
                            );
                            ui.add(egui::Label::new(&addon.manifest.description).wrap());
                            theme::text(
                                ui,
                                &format!(
                                    "Version {} · {}",
                                    addon.manifest.display_version(),
                                    addon.manifest.publisher
                                ),
                                focus_addon_sdk::TextRole::Muted,
                            );
                            if let Some(receipt) = self.manager.receipts.get(&id) {
                                theme::text(
                                    ui,
                                    &format!(
                                        "Source: {} · release {}",
                                        receipt.source,
                                        receipt.release.as_deref().unwrap_or("local")
                                    ),
                                    focus_addon_sdk::TextRole::Muted,
                                );
                            } else {
                                theme::text(
                                    ui,
                                    "Source: local installation",
                                    focus_addon_sdk::TextRole::Muted,
                                );
                            }
                            if let Some(error) = &addon.error {
                                theme::text(ui, error, focus_addon_sdk::TextRole::Error);
                            }
                            ui.add_enabled_ui(!manager_busy, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    if theme::role_button(
                                        ui,
                                        if addon.enabled { "Disable" } else { "Enable" },
                                        theme::ButtonRole::Secondary,
                                    )
                                    .clicked()
                                    {
                                        action = Some(Action::Enable(id.clone(), !addon.enabled));
                                    }
                                    if ui
                                        .add_enabled_ui(addon.enabled, |ui| {
                                            theme::role_button(
                                                ui,
                                                "Restart",
                                                theme::ButtonRole::Secondary,
                                            )
                                        })
                                        .inner
                                        .clicked()
                                    {
                                        action = Some(Action::Restart(id.clone()));
                                    }
                                    if addon.manifest.credential.is_some()
                                        && theme::role_button(
                                            ui,
                                            "Manage connection…",
                                            theme::ButtonRole::Secondary,
                                        )
                                        .clicked()
                                    {
                                        action = Some(Action::Credentials(id.clone()));
                                    }
                                });
                            });
                        });
                        ui.add_space(16.0);
                        if self.context.workspace.is_none() && !addon.manifest.settings.is_empty() {
                            ui.label("Open a workspace to configure this addon.");
                        }
                        if let Some(update) = settings::show(
                            ui,
                            &mut self.manager.settings,
                            addon,
                            self.context.generation,
                            self.context.workspace.is_some() && !manager_busy,
                            self.context.runtime.is_some(),
                        ) {
                            self.manager.settings_update = Some(update);
                        }
                    }
                    if let (Some(catalog), Some(package)) = (&self.manager.catalog, remote) {
                        theme::card(ui, |ui| {
                            ui.strong("Available package");
                            ui.add(egui::Label::new(&package.description).wrap());
                            theme::text(
                                ui,
                                &format!(
                                    "Version {} · release {} · {}",
                                    package.version,
                                    package
                                        .source_release
                                        .as_deref()
                                        .unwrap_or(&catalog.release),
                                    package.target
                                ),
                                focus_addon_sdk::TextRole::Muted,
                            );
                            if !package.publisher.is_empty() {
                                ui.label(format!("Publisher: {}", package.publisher));
                            }
                            if let Some(requirement) = &package.editor_version_req {
                                ui.label(format!("Supported editors: {requirement}"));
                            }
                            let reason = compatibility(catalog, &package);
                            if let Some(reason) = &reason {
                                theme::text(ui, reason, focus_addon_sdk::TextRole::Warning);
                            }
                            if ui
                                .add_enabled_ui(reason.is_none() && !self.manager_busy(), |ui| {
                                    theme::role_button(
                                        ui,
                                        if installed.is_some() {
                                            "Update / install selected release"
                                        } else {
                                            "Install addon"
                                        },
                                        theme::ButtonRole::Primary,
                                    )
                                })
                                .inner
                                .clicked()
                            {
                                let release = package
                                    .source_release
                                    .clone()
                                    .unwrap_or_else(|| catalog.release.clone());
                                action = Some(Action::Install(package.clone(), release));
                            }
                        });
                        ui.add_space(16.0);
                    }
                    if let Some(addon) = installed {
                        ui.separator();
                        ui.strong("Remove addon");
                        theme::text(
                            ui,
                            "Uninstalling preserves workspace addon data and stored credentials.",
                            focus_addon_sdk::TextRole::Muted,
                        );
                        if ui
                            .add_enabled_ui(!self.manager_busy() && !addon.working, |ui| {
                                theme::role_button(ui, "Uninstall…", theme::ButtonRole::Destructive)
                            })
                            .inner
                            .clicked()
                        {
                            action = Some(Action::Remove(id.clone()));
                        }
                    }
                    ui.collapsing("Storage locations", |ui| {
                        if let Ok(root) = crate::app_paths::data_root() {
                            ui.label(format!(
                                "Installation: {}",
                                root.join("addons").join(&id).display()
                            ));
                        }
                        if let Ok(storage) = self.addon_storage(&id) {
                            ui.label(format!("Data: {}", storage.display()));
                        }
                    });
                });
            });
        if back {
            self.manager.detail_visible = false;
        }
        if let Some(action) = action {
            self.manager_action(action, ui.ctx(), enabled_settings);
        }
        true
    }
    pub fn manager_dialog(&mut self, ctx: &egui::Context) {
        let Some(id) = &self.manager.uninstall else {
            return;
        };
        let mut confirm = false;
        let mut cancel = false;
        egui::Window::new("Uninstall addon")
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(format!("Uninstall {id}? Its process will stop."));
                ui.label("Workspace addon data is preserved.");
                ui.label("Credentials remain in the OS keyring. Use Credentials → Forget before uninstalling to remove a stored token.");
                ui.horizontal(|ui| {
                    confirm = theme::role_button(ui, "Uninstall", theme::ButtonRole::Destructive).clicked();
                    cancel = ui.add(focus_addon_support::ui_theme::control_button("Cancel")).clicked();
                });
            });
        if cancel {
            self.manager.uninstall = None;
        }
        if confirm {
            let id = self.manager.uninstall.take().unwrap();
            if let Err(error) = self.stop_managed(&id) {
                self.manager.error = Some(error);
                return;
            }
            match crate::app_paths::data_root() {
                Ok(root) => {
                    self.manager.changing = Some(id.clone());
                    let retirement = self.retiring.remove(&id);
                    self.worker(ctx, "Uninstalling addon…", move |_| {
                        if let Some(done) = retirement {
                            done.recv().map_err(|_| "Addon retirement failed")?;
                        }
                        packages::uninstall(&root, &id)?;
                        Ok(Event::Removed(id))
                    });
                }
                Err(e) => self.manager.error = Some(e.to_string()),
            }
        }
    }
}

impl Addons {
    fn agents_setup(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut action = None;
        let Some(agents) = self.entries.iter().find(|a| a.manifest.id == "agents") else {
            return None;
        };
        let current = agents.seed["harness"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let mut selected = current.clone();
        let saved_limit = self.max_parallel_agent_tasks().map_or(1, |n| n.get());
        let (generation, task_limit) = self
            .manager
            .agent_parallelism
            .get_or_insert_with(|| (self.context.generation, saved_limit.to_string()));
        if *generation != self.context.generation {
            *generation = self.context.generation;
            *task_limit = saved_limit.to_string();
        }
        let mut task_limit = task_limit.clone();
        theme::card(ui, |ui| {
            ui.strong("Agents settings");
            if self.context.workspace.is_none() {
                ui.label("Open a workspace to configure Agents.");
                return;
            }
            ui.add_enabled_ui(!self.manager_busy(), |ui| {
                theme::text_field(
                    ui,
                    "agents_max_parallel_tasks",
                    "Maximum parallel tasks",
                    &mut task_limit,
                    false,
                    "1",
                    "Applies immediately. Running tasks finish normally when the limit is lowered.",
                );
                if ui.button("Save task limit").clicked() {
                    self.manager.settings_update = Some(settings::SettingsUpdate {
                        addon: "agents".into(),
                        values: BTreeMap::from([("max_parallel_tasks".into(), task_limit.clone())]),
                    });
                }
            });
            ui.strong("IA Harness");
            ui.label("Choose the harness for new background jobs in this workspace. Existing jobs keep their harness when retried.");
            ui.add_enabled_ui(!self.manager_busy(), |ui| {
                egui::ComboBox::from_id_salt("agents_harness")
                    .selected_text(if selected.is_empty() { "Select an IA Harness" } else { &selected })
                    .show_ui(ui, |ui| {
                        for entry in self.entries.iter().filter(|a| a.manifest.category == "IA Harness") {
                            let label = format!("{}{}", entry.manifest.name, if !entry.manifest.background_agents { " (update required for background jobs)" } else if !entry.enabled { " (disabled)" } else { "" });
                            ui.add_enabled_ui(entry.manifest.background_agents, |ui| { ui.selectable_value(&mut selected, entry.manifest.id.clone(), label); });
                        }
                    });
                if selected != current {
                    self.manager.settings_update = Some(settings::SettingsUpdate { addon: "agents".into(), values: BTreeMap::from([("harness".into(), selected.clone())]) });
                }
                if let Some(entry) = self.entries.iter().find(|a| a.manifest.id == selected) {
                    if !entry.enabled && ui.button(format!("Enable {}", entry.manifest.name)).clicked() { action = Some(Action::Enable(selected.clone(), true)); }
                    if let Some(error) = &entry.error { ui.label(error); }
                    ui.label("Authenticate and connect the harness in its own panel before dispatching jobs.");
                } else if !current.is_empty() { ui.label("The selected harness is no longer installed. Reinstall it or choose another harness."); }
                if !self.entries.iter().any(|a| a.manifest.category == "IA Harness" && a.manifest.background_agents) {
                    ui.label("No compatible IA Harness is installed. Install one to run Agents.");
                    if let Some(catalog) = &self.manager.catalog {
                        for package in available(catalog).into_iter().filter(|p| p.category == "IA Harness" || p.category.is_empty() && matches!(p.id.as_str(), "codex" | "opencode")) {
                            if ui.button(format!("Install {}", package.name)).clicked() {
                                self.manager.agent_install = true;
                                let release = package.source_release.clone().unwrap_or_else(|| catalog.release.clone());
                                action = Some(Action::Install(package, release));
                            }
                        }
                    }
                    if ui.button("Refresh harness catalog").clicked() { self.manager.agent_install = true; action = Some(Action::Fetch); }
                    if ui.button("Install local harness…").clicked() { self.manager.agent_install = true; action = Some(Action::Local); }
                }
            });
        });
        self.manager.agent_parallelism = Some((self.context.generation, task_limit));
        action
    }
}
