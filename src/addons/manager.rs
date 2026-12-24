//! Built-in addon management, with background catalog/download/install work.
use super::*;
use super::{
    catalog,
    packages::{self, InstalledRelease, Receipt, ReleaseState},
};
use crate::ui_theme as theme;
use focus_addon_sdk::{Catalog, Package};

pub(super) enum Event {
    Progress(String),
    Catalog(Catalog),
    Installed(Box<(Manifest, Receipt)>),
    Removed(String),
    Cleaned(String),
    Error(String),
    RuntimeImported(String),
}
type Inventory = BTreeMap<String, Result<Vec<InstalledRelease>, String>>;

pub(super) struct Manager {
    pub requested: bool,
    pub detail_visible: bool,
    query: String,
    pub(super) selected: Option<String>,
    release: String,
    catalog: Option<Catalog>,
    receipts: BTreeMap<String, Receipt>,
    pending: Option<mpsc::Receiver<Event>>,
    progress: String,
    error: Option<String>,
    uninstall: Option<String>,
    cleanup: Option<(String, Vec<String>)>,
    inventory: Inventory,
    inventory_pending: Option<mpsc::Receiver<Inventory>>,
    inventory_checked: Option<std::time::Instant>,
    restart: Option<String>,
    changing: Option<String>,
    settings: Option<settings::Draft>,
    log_level: Option<settings::LogLevelDraft>,
    settings_update: Option<settings::SettingsUpdate>,
    agent_parallelism: Option<(u64, String)>,
    update_checks: bool,
    update_checked: Option<std::time::Instant>,
    update_pending: Option<mpsc::Receiver<Result<Catalog, String>>>,
    update_catalog: Option<Catalog>,
    agent_install: bool,
}
impl Manager {
    fn default_version(&self, addon: &Addon) -> String {
        self.inventory
            .get(&addon.manifest.id)
            .and_then(|result| result.as_ref().ok())
            .and_then(|releases| {
                releases
                    .iter()
                    .find(|release| release.state == ReleaseState::Default)
            })
            .map_or_else(
                || addon.manifest.display_version().into_owned(),
                |release| release.version.clone(),
            )
    }
}
impl Default for Manager {
    fn default() -> Self {
        Self {
            requested: false,
            detail_visible: false,
            query: String::new(),
            selected: None,
            release: "latest".into(),
            catalog: None,
            receipts: BTreeMap::new(),
            pending: None,
            progress: String::new(),
            error: None,
            uninstall: None,
            cleanup: None,
            inventory: BTreeMap::new(),
            inventory_pending: None,
            inventory_checked: None,
            restart: None,
            changing: None,
            settings: None,
            log_level: None,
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
                        && newer(&package.version, &self.manager.default_version(addon))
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

    pub fn settings_saved(&mut self, result: Result<(), String>, log_level: bool) {
        if log_level {
            if let Some(draft) = &mut self.manager.log_level {
                draft.saved(result);
            }
        } else if self.manager.selected.as_deref() == Some("agents") {
            self.manager.error = result.err();
        } else if let Some(draft) = &mut self.manager.settings {
            draft.saved(result);
        }
    }

    pub fn manager_has_detail(&self) -> bool {
        self.manager.detail_visible && self.manager.selected.is_some()
    }

    pub fn manager_busy(&self) -> bool {
        self.manager.pending.is_some()
    }

    pub(super) fn installation_pending(&self, id: &str) -> bool {
        self.manager.changing.as_deref() == Some(id)
    }

    fn refresh_inventory(&mut self) {
        self.manager.inventory_pending = None;
        self.manager.inventory_checked = None;
    }

    fn inventory_tick(&mut self, ctx: &egui::Context) {
        const INTERVAL: Duration = Duration::from_secs(10);
        if let Some(rx) = &self.manager.inventory_pending {
            match rx.try_recv() {
                Ok(inventory) => {
                    self.manager.inventory = inventory;
                    self.manager.inventory_pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.manager.inventory_pending = None,
                Err(mpsc::TryRecvError::Empty) => (),
            }
        }
        if self.manager_busy() || (!self.manager.detail_visible && !self.manager.update_checks) {
            return;
        }
        if self.manager.inventory_pending.is_none()
            && self
                .manager
                .inventory_checked
                .is_none_or(|last| last.elapsed() >= INTERVAL)
            && let Ok(root) = crate::app_paths::data_root()
        {
            let ids: Vec<_> = self
                .entries
                .iter()
                .map(|addon| addon.manifest.id.clone())
                .collect();
            let (tx, rx) = mpsc::channel();
            self.manager.inventory_pending = Some(rx);
            self.manager.inventory_checked = Some(std::time::Instant::now());
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let inventory = ids
                    .into_iter()
                    .map(|id| {
                        let releases = packages::inventory(&root, &id);
                        (id, releases)
                    })
                    .collect();
                let _ = tx.send(inventory);
                ctx.request_repaint();
            });
        }
        ctx.request_repaint_after(INTERVAL);
    }
}
enum Action {
    Fetch,
    Local,
    Rescan,
    Install(Box<Package>, String),
    Enable(String, bool),
    Restart(String),
    Credentials(String),
    Remove(String),
    Cleanup(String, Vec<String>),
}

#[cfg(test)]
mod tests;
fn newer(candidate: &str, installed: &str) -> bool {
    match (
        semver::Version::parse(candidate),
        semver::Version::parse(installed),
    ) {
        (Ok(candidate), Ok(installed)) => candidate.cmp_precedence(&installed).is_gt(),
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
        self.refresh_inventory();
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
                    let prepared = packages::prepare_archive(
                        &root,
                        download.path(),
                        Some((&package, &release)),
                    )?;
                    packages::commit(&root, prepared)
                        .map(|installed| Event::Installed(Box::new(installed)))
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
                        addon.binding = None;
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
            Action::Restart(id) => self.restart_managed(&id),
            Action::Credentials(id) => {
                self.credentials = Some(Credentials {
                    addon: id,
                    secret: String::new(),
                    result: String::new(),
                    pending: None,
                })
            }
            Action::Remove(id) => {
                self.manager.cleanup = None;
                self.manager.uninstall = Some(id);
            }
            Action::Cleanup(id, releases) => {
                self.manager.uninstall = None;
                self.manager.cleanup = Some((id, releases));
            }
        }
    }
    pub(super) fn restart_managed(&mut self, id: &str) {
        match self.stop_managed(id, false) {
            Ok(()) => {
                self.manager.error = None;
                self.restarting.insert(id.into());
                self.refresh_inventory();
            }
            Err(error) => self.manager.error = Some(error),
        }
    }

    fn stop_managed(&mut self, id: &str, uninstall: bool) -> Result<(), String> {
        if id == "agents" && self.host_tasks.get(id).copied().unwrap_or(0) > 0 {
            return Err("Wait for the current agent Git operation to finish".into());
        }
        if let Some(addon) = self.entries.iter_mut().find(|a| a.manifest.id == id) {
            if uninstall && addon.working {
                return Err("Wait for this addon's current operations to finish".into());
            }
            addon.binding = None;
            addon.error = None;
            addon.working = false;
            if let Some(process) = addon.process.take() {
                if uninstall && addon.enabled {
                    self.manager.restart = Some(id.into());
                }
                self.retiring.insert(id.into(), process.retire());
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
            let prepared = if source
                .extension()
                .is_some_and(|extension| extension == "toml")
            {
                packages::prepare_local(&root, &source)
            } else {
                if let Some(message) = container::import(&source)? {
                    return Ok(Event::RuntimeImported(message));
                }
                packages::prepare_archive(&root, &source, None)
            }?;
            packages::commit(&root, prepared).map(|installed| Event::Installed(Box::new(installed)))
        });
    }
    pub fn manager_tick(&mut self, ctx: &egui::Context, enabled_settings: &BTreeMap<String, bool>) {
        if let Some(retry) = self.discovery_retry {
            if retry <= std::time::Instant::now() {
                self.discover(enabled_settings);
                self.refresh_inventory();
            }
            if let Some(retry) = self.discovery_retry {
                ctx.request_repaint_after(
                    retry.saturating_duration_since(std::time::Instant::now()),
                );
            }
        }
        self.update_check_tick(ctx);
        self.inventory_tick(ctx);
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
                Event::Installed(installed) => {
                    let (manifest, receipt) = *installed;
                    self.manager.changing = None;
                    self.manager.pending = None;
                    let id = manifest.id.clone();
                    let is_harness = manifest.category == "IA Harness";
                    self.refresh_inventory();
                    let display_version = manifest.display_version().into_owned();
                    let inventory = self
                        .manager
                        .inventory
                        .entry(id.clone())
                        .or_insert_with(|| Ok(Vec::new()));
                    if inventory.is_err() {
                        *inventory = Ok(Vec::new());
                    }
                    if let Ok(releases) = inventory {
                        releases.retain(|release| {
                            release.version != display_version
                                && release.state != ReleaseState::Default
                        });
                        releases.push(InstalledRelease {
                            version: display_version.clone(),
                            state: ReleaseState::Default,
                        });
                    }
                    let index = self
                        .entries
                        .iter()
                        .position(|addon| addon.manifest.id == id);
                    if index.is_none_or(|index| {
                        self.entries[index].binding.is_none()
                            && self.entries[index].process.is_none()
                    }) {
                        let entry = crate::app_paths::addons()
                            .map_err(|error| error.to_string())
                            .and_then(|root| {
                                self.installed_entry(root.join(&id), manifest, enabled_settings)
                            });
                        match entry {
                            Ok(mut addon) => {
                                if let Some(index) = index {
                                    addon.seed = std::mem::take(&mut self.entries[index].seed);
                                    self.entries[index] = addon;
                                } else {
                                    self.entries.push(addon);
                                    self.entries
                                        .sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
                                }
                            }
                            Err(error) => self.manager.error = Some(error),
                        }
                    }
                    if let Some(addon) = self.entries.iter().find(|addon| addon.manifest.id == id)
                        && addon.manifest.display_version() != display_version
                    {
                        self.manager.progress =
                            "Release installed. Restart to use it in this workspace.".into();
                    } else {
                        self.manager.progress = "Addon installed".into();
                    }
                    self.manager.receipts.insert(id.clone(), receipt);
                    if self.manager.agent_install && is_harness {
                        self.manager.selected = Some("agents".into());
                        self.manager.agent_install = false;
                    } else {
                        self.manager.selected = Some(id);
                    }
                    self.manager.detail_visible = true;
                }
                Event::Cleaned(message) => {
                    self.manager.pending = None;
                    self.manager.progress = message;
                    self.refresh_inventory();
                }
                Event::Removed(id) => {
                    self.manager.inventory.remove(&id);
                    self.refresh_inventory();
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
                        self.restarting.insert(id);
                    }
                    self.refresh_inventory();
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
        let mut rows = BTreeMap::new();
        if let Some(catalog) = &self.manager.catalog {
            for package in available(catalog) {
                rows.insert(package.id.clone(), (None, Some(package)));
            }
        }
        for addon in &self.entries {
            rows.entry(addon.manifest.id.clone()).or_default().0 = Some(addon);
        }
        let busy = self.manager_busy();
        egui::ScrollArea::vertical()
            .id_salt("addon_manager_list")
            .min_scrolled_height(0.0)
            .show(ui, |ui| {
                let mut found = false;
                for (id, (installed, remote)) in rows {
                    let searchable = format!(
                        "{id} {} {}",
                        installed
                            .map(|a| format!(
                                "{} {} {}",
                                a.manifest.name, a.manifest.description, a.manifest.category
                            ))
                            .unwrap_or_default(),
                        remote
                            .as_ref()
                            .map(|p| format!("{} {} {}", p.name, p.description, p.category))
                            .unwrap_or_default()
                    );
                    if !searchable.to_lowercase().contains(&query) {
                        continue;
                    }
                    found = true;
                    let name = installed
                        .map(|a| a.manifest.name.as_str())
                        .or_else(|| remote.as_ref().map(|p| p.name.as_str()))
                        .unwrap_or(&id);
                    let default = installed.map(|addon| self.manager.default_version(addon));
                    let mut versions = Vec::new();
                    if let (Some(addon), Some(default)) = (installed, &default) {
                        let version = addon.manifest.display_version();
                        if addon.binding.is_some() {
                            versions.push(format!("Workspace {version} · {}", state(addon)));
                        }
                        if addon.binding.is_none() {
                            versions.push(format!("Installed {default} · {}", state(addon)));
                        } else if &version != default {
                            versions.push(format!("Installed default {default}"));
                        }
                    }
                    if let Some(package) = &remote {
                        versions.push(format!("Catalog {}", package.version));
                    }
                    ui.push_id(&id, |ui| {
                        if theme::list_row(
                            ui,
                            name,
                            &versions.join(" · "),
                            self.manager.selected.as_ref() == Some(&id),
                        )
                        .clicked()
                        {
                            self.manager.selected = Some(id.clone());
                            self.manager.detail_visible = true;
                        }
                        ui.add_enabled_ui(!busy, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                if let (Some(package), Some(catalog)) =
                                    (&remote, &self.manager.catalog)
                                    && default.as_ref().is_none_or(|version| {
                                        newer(&package.version, version)
                                            || (catalog.release != "latest"
                                                && package.version != *version)
                                    })
                                    && theme::role_button(
                                        ui,
                                        if installed.is_some() {
                                            "Update"
                                        } else {
                                            "Install"
                                        },
                                        theme::ButtonRole::Primary,
                                    )
                                    .clicked()
                                {
                                    let release = package
                                        .source_release
                                        .clone()
                                        .unwrap_or_else(|| catalog.release.clone());
                                    action =
                                        Some(Action::Install(Box::new(package.clone()), release));
                                }
                                if let Some(addon) = installed
                                    && ui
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
                            });
                        });
                    });
                }
                if !found {
                    ui.label("No addons match this search.");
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
                            "Select an addon to see its details.",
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
                                state(addon),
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
                        let configured_log_level = self.log_levels.get(&id).copied();
                        if let Some(update) = settings::show_log_level(
                            ui,
                            &mut self.manager.log_level,
                            addon,
                            self.context.generation,
                            configured_log_level,
                            !manager_busy,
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
                                action = Some(Action::Install(Box::new(package.clone()), release));
                            }
                        });
                        ui.add_space(16.0);
                    }
                    if installed.is_some() {
                        ui.separator();
                        ui.strong("Installed releases");
                        match self.manager.inventory.get(&id) {
                            Some(Ok(releases)) => {
                                for release in releases {
                                    let state = match release.state {
                                        ReleaseState::Default => "Installed default",
                                        ReleaseState::InUse => "In use",
                                        ReleaseState::Unused => "Eligible for cleanup",
                                        ReleaseState::Invalid => "Invalid release",
                                    };
                                    ui.label(format!("{} · {state}", release.version));
                                }
                                if releases
                                    .iter()
                                    .any(|release| release.state == ReleaseState::Unused)
                                    && ui
                                        .add_enabled_ui(!manager_busy, |ui| {
                                            theme::role_button(
                                                ui,
                                                "Clean old releases…",
                                                theme::ButtonRole::Secondary,
                                            )
                                        })
                                        .inner
                                        .clicked()
                                {
                                    let versions = releases
                                        .iter()
                                        .filter(|release| release.state != ReleaseState::Default)
                                        .map(|release| release.version.clone())
                                        .collect();
                                    action = Some(Action::Cleanup(id.clone(), versions));
                                }
                            }
                            Some(Err(error)) => {
                                ui.label(error);
                            }
                            None => {
                                ui.spinner();
                            }
                        }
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
        if let Some((id, releases)) = self.manager.cleanup.as_ref() {
            let mut confirm = false;
            let mut cancel = false;
            egui::Window::new("Clean old addon releases")
                .collapsible(false)
                .show(ctx, |ui| {
                    ui.label(format!("Remove unused releases of {id}?"));
                    ui.label(format!("Releases to check: {}", releases.join(", ")));
                    ui.label("Workspace addon data is preserved.");
                    ui.horizontal(|ui| {
                        confirm = ui
                            .add_enabled_ui(!self.manager_busy(), |ui| {
                                theme::role_button(
                                    ui,
                                    "Clean releases",
                                    theme::ButtonRole::Destructive,
                                )
                            })
                            .inner
                            .clicked();
                        cancel = theme::role_button(ui, "Cancel", theme::ButtonRole::Secondary)
                            .clicked();
                    });
                });
            if cancel {
                self.manager.cleanup = None;
            }
            if confirm {
                let (id, releases) = self.manager.cleanup.take().unwrap();
                match crate::app_paths::data_root() {
                    Ok(root) => self.worker(ctx, "Cleaning old addon releases…", move |_| {
                        packages::cleanup(&root, &id, &releases).map(Event::Cleaned)
                    }),
                    Err(error) => self.manager.error = Some(error.to_string()),
                }
            }
        }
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
                    confirm = ui.add_enabled_ui(!self.manager_busy(), |ui| {
                        theme::role_button(ui, "Uninstall", theme::ButtonRole::Destructive)
                    }).inner.clicked();
                    cancel = ui.add(focus_addon_support::ui_theme::control_button("Cancel")).clicked();
                });
            });
        if cancel {
            self.manager.uninstall = None;
        }
        if confirm {
            let id = self.manager.uninstall.take().unwrap();
            match crate::app_paths::data_root() {
                Ok(root) => {
                    if let Err(error) = self.stop_managed(&id, true) {
                        self.manager.error = Some(error);
                        return;
                    }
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
        let agents = self.entries.iter().find(|a| a.manifest.id == "agents")?;
        let current = agents.seed["harness"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let manager_choices = ["issue_manager", "review_manager"]
            .map(|key| agents.seed[key].as_str().unwrap_or_default().to_owned());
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
                        log_level: None,
                    });
                }
            });
            ui.add_enabled_ui(!self.manager_busy(), |ui| {
                for ((key, label, options), current) in [
                    (
                        "issue_manager",
                        "Issue manager",
                        &[
                            ("", "Automatic"),
                            ("local-issues", "Local Issues"),
                            ("github", "GitHub"),
                            ("gitlab", "GitLab"),
                        ][..],
                    ),
                    (
                        "review_manager",
                        "PR/MR manager",
                        &[
                            ("", "Automatic"),
                            ("github", "GitHub"),
                            ("gitlab", "GitLab"),
                            ("none", "None"),
                        ][..],
                    ),
                ]
                .into_iter()
                .zip(&manager_choices)
                {
                    let current = current.as_str();
                    let mut selected = current;
                    egui::ComboBox::from_label(label)
                        .selected_text(
                            options
                                .iter()
                                .find(|(id, _)| *id == current)
                                .map_or(current, |(_, name)| *name),
                        )
                        .show_ui(ui, |ui| {
                            for (id, name) in options {
                                let available = id.is_empty()
                                    || *id == "none"
                                    || self.entries.iter().any(|entry| {
                                        entry.manifest.id == *id
                                            && entry.enabled
                                            && entry.error.is_none()
                                    });
                                ui.add_enabled_ui(available, |ui| {
                                    ui.selectable_value(&mut selected, id, *name)
                                });
                            }
                        });
                    if selected != current {
                        self.manager.settings_update = Some(settings::SettingsUpdate {
                            addon: "agents".into(),
                            values: BTreeMap::from([(key.into(), selected.into())]),
                            log_level: None,
                        });
                    }
                    if !current.is_empty()
                        && current != "none"
                        && !self.entries.iter().any(|entry| {
                            entry.manifest.id == current && entry.enabled && entry.error.is_none()
                        })
                    {
                        ui.label(format!(
                            "{label} is unavailable. Enable {current} or change the selection."
                        ));
                    }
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
                    self.manager.settings_update = Some(settings::SettingsUpdate { addon: "agents".into(), values: BTreeMap::from([("harness".into(), selected.clone())]), log_level: None });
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
                                action = Some(Action::Install(Box::new(package), release));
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
