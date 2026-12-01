//! In-process attachment and tab histories independent of the local session.
use super::EditorApp;
use crate::{
    dev_container::attachment::{Attachment, Request},
    settings::Settings,
};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::mpsc,
};

#[derive(Default)]
pub(super) struct AttachUi {
    open: bool,
    name: String,
    folder: String,
    containers: Vec<String>,
    listing: Option<mpsc::Receiver<Result<Vec<String>, String>>>,
    resolving: Option<mpsc::Receiver<Result<Attachment, String>>>,
    origin: Option<PathBuf>,
    error: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Tabs {
    open_files: Vec<PathBuf>,
    active_file: Option<PathBuf>,
}

pub(super) fn session_path(attachment: &Attachment) -> Result<PathBuf, String> {
    use sha2::{Digest, Sha256};
    let runtime = &attachment.runtime;
    let mut hash = Sha256::new();
    hash.update(runtime.container_id.as_bytes());
    hash.update([0]);
    hash.update(runtime.workspace_folder.as_os_str().as_encoded_bytes());
    let id: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(crate::app_paths::workspace_dir(&runtime.host_workspace)
        .map_err(|e| e.to_string())?
        .join("container-tabs")
        .join(format!("{id}.json")))
}

pub(super) fn tab_settings(settings: &Settings, path: Option<&Path>) -> Result<Settings, String> {
    let mut result = settings.clone();
    if let Some(path) = path {
        let tabs: Tabs = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| format!("Cannot read container tab history: {e}"))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Tabs::default(),
            Err(error) => return Err(format!("Cannot read container tab history: {error}")),
        };
        result.session_workspace = result.workspace.clone();
        result.open_files = tabs.open_files;
        result.active_file = tabs.active_file;
    }
    Ok(result)
}

pub(super) fn write_tabs(
    path: &Path,
    files: &[PathBuf],
    active: Option<PathBuf>,
) -> Result<(), String> {
    use std::io::Write;
    let directory = path.parent().ok_or("Missing container session directory")?;
    std::fs::create_dir_all(directory).map_err(|e| e.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(directory).map_err(|e| e.to_string())?;
    file.write_all(
        &serde_json::to_vec(&Tabs {
            open_files: files.to_vec(),
            active_file: active,
        })
        .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    file.as_file().sync_all().map_err(|e| e.to_string())?;
    file.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

fn list_containers() -> Result<Vec<String>, String> {
    let output = std::process::Command::new("docker")
        .args(["ps", "--format", "{{.Names}}"])
        .output()
        .map_err(|e| format!("Cannot list running containers: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "Cannot list running containers: {}",
            crate::logging::redaction::sanitize(&String::from_utf8_lossy(&output.stderr))
                .join("; ")
        ));
    }
    let mut names: Vec<_> = String::from_utf8(output.stdout)
        .map_err(|e| e.to_string())?
        .lines()
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
        .collect();
    names.sort();
    Ok(names)
}

impl AttachUi {
    fn refresh(&mut self, ctx: &egui::Context) {
        if self.listing.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.listing = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(list_containers());
            ctx.request_repaint();
        });
    }
}

impl EditorApp {
    pub(super) fn container_menu(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if self.dev_container.runtime().is_none() {
            if ui
                .add_enabled(
                    !self.dev_container.busy(),
                    focus_addon_support::ui_theme::control_button("Attach to container…"),
                )
                .clicked()
            {
                self.attachment_ui = AttachUi {
                    open: true,
                    origin: self.settings.workspace.clone(),
                    ..Default::default()
                };
                self.attachment_ui.refresh(ctx);
                ui.close();
            }
            ui.separator();
        }
        self.dev_container.menu(ui, ctx);
        if ctx
            .data_mut(|data| data.remove_temp::<bool>(egui::Id::new("detach_attached_container")))
            .unwrap_or(false)
        {
            if self.addons.worktree_busy() || self.addons.manager_busy() {
                self.status = "Wait for the add-on operation before detaching".into();
            } else if self.save_documents() {
                if let Some(path) = self.settings.workspace.clone() {
                    if self.switch_context(path, None, ctx) {
                        log::info!(
                            "Detached from container; restored local tab session; container left running"
                        );
                    }
                }
            }
        }
    }

    pub(super) fn poll_attachment(&mut self, ctx: &egui::Context) {
        if !self.attachment_ui.open {
            return;
        }
        if self.settings.workspace != self.attachment_ui.origin
            || self.dev_container.runtime().is_some()
        {
            self.attachment_ui = Default::default();
            return;
        }
        if let Some(receiver) = &self.attachment_ui.listing {
            let result = match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Container listing stopped; refresh to retry".into()))
                }
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                self.attachment_ui.listing = None;
                match result {
                    Ok(names) => self.attachment_ui.containers = names,
                    Err(error) => self.attachment_ui.error = Some(error),
                }
            }
        }
        if let Some(receiver) = &self.attachment_ui.resolving {
            let result = match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Container resolution stopped; retry attachment".into()))
                }
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                self.attachment_ui.resolving = None;
                match result {
                    Ok(attachment) => {
                        self.attach_resolved(attachment, ctx);
                    }
                    Err(error) => {
                        log::warn!("Container attachment failed: {error}");
                        self.attachment_ui.error = Some(error);
                    }
                }
            }
        }
    }

    pub(super) fn attach_resolved(&mut self, attachment: Attachment, ctx: &egui::Context) -> bool {
        if self.dev_container.runtime().is_some()
            || self.dev_container.busy()
            || self.addons.worktree_busy()
            || self.addons.manager_busy()
        {
            self.attachment_ui.error =
                Some("Wait for the current operation before attaching".into());
            return false;
        }
        if !self.save_documents() {
            self.attachment_ui.error =
                Some("Could not save all files. Resolve save errors before attaching.".into());
            return false;
        }
        let workspace = attachment.runtime.host_workspace.clone();
        if !self.switch_context(workspace, Some(attachment), ctx) {
            self.attachment_ui.error = Some(self.status.clone());
            return false;
        }
        self.status = "Attached to container".into();
        log::info!(
            "Container attachment ready; restored {} container file tabs",
            self.open_files.len()
        );
        true
    }

    pub(super) fn attach_dialog(&mut self, ctx: &egui::Context) {
        if !self.attachment_ui.open {
            return;
        }
        let state = &mut self.attachment_ui;
        let busy = state.resolving.is_some();
        let mut attach = false;
        let mut cancel = false;
        egui::Modal::new(egui::Id::new("attach_running_container")).show(ctx, |ui| {
            ui.set_max_width((ctx.viewport_rect().width() - 40.0).clamp(100.0, 480.0));
            ui.heading("Attach to container");
            ui.label("All open files will be saved before switching. Container file tabs are restored separately.");
            if let Some(error) = &state.error { ui.colored_label(crate::ui_theme::colors(ui).error, error); }
            ui.add_enabled_ui(!busy, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Running containers");
                    if ui.add_enabled(state.listing.is_none(), focus_addon_support::ui_theme::control_button("Refresh")).clicked() {
                        state.error = None;
                        state.refresh(ctx);
                    }
                });
                if state.listing.is_some() { ui.label("Loading containers…"); }
                egui::ComboBox::from_id_salt("running_containers").selected_text("Choose a running container").show_ui(ui, |ui| {
                    for name in &state.containers { ui.selectable_value(&mut state.name, name.clone(), name); }
                });
                ui.label("Container name or ID");
                ui.add(egui::TextEdit::singleline(&mut state.name).desired_width(ui.available_width()));
                ui.label("Absolute workspace path inside the container");
                ui.add(egui::TextEdit::singleline(&mut state.folder).hint_text("/workspaces/project").desired_width(ui.available_width()));
                attach = ui.add(focus_addon_support::ui_theme::control_button("Save all and attach")).clicked();
            });
            if busy { ui.label("Validating container workspace…"); }
            cancel = ui.add(focus_addon_support::ui_theme::control_button("Cancel")).clicked();
        });
        if cancel {
            self.attachment_ui = Default::default();
            return;
        }
        if attach {
            let request = Request {
                container: state.name.trim().into(),
                folder: PathBuf::from(state.folder.trim()),
            };
            if let Err(error) = request.validate() {
                state.error = Some(error);
                return;
            }
            state.error = None;
            let (tx, rx) = mpsc::channel();
            state.resolving = Some(rx);
            let ctx = ctx.clone();
            log::info!(
                "Resolving container attachment name={} workspace={}",
                request.container,
                request.folder.display()
            );
            std::thread::spawn(move || {
                let _ = tx.send(request.resolve());
                ctx.request_repaint();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_or_changed_workspace_discards_attachment_results() {
        let mut app = super::super::tests::test_app();
        let ctx = egui::Context::default();
        app.attachment_ui.open = true;
        app.attachment_ui.origin = Some(PathBuf::from("old-workspace"));
        let (tx, rx) = mpsc::channel();
        app.attachment_ui.resolving = Some(rx);
        tx.send(Err("stale failure".into())).unwrap();
        app.poll_attachment(&ctx);
        assert!(!app.attachment_ui.open);
        assert!(app.attachment_ui.resolving.is_none());
        assert!(app.dev_container.runtime().is_none());
    }

    #[test]
    fn dialog_supports_manual_entry_and_survives_listing_failure() {
        let mut app = super::super::tests::test_app();
        let ctx = egui::Context::default();
        app.attachment_ui.open = true;
        let (tx, rx) = mpsc::channel();
        app.attachment_ui.listing = Some(rx);
        tx.send(Err("Docker is unavailable".into())).unwrap();
        app.poll_attachment(&ctx);
        assert!(app.attachment_ui.open);
        assert!(
            app.attachment_ui
                .error
                .as_ref()
                .unwrap()
                .contains("unavailable")
        );
        for size in [egui::vec2(360.0, 640.0), egui::vec2(1000.0, 700.0)] {
            let _ = crate::test_frame(
                &ctx,
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    ..Default::default()
                },
                |_| app.attach_dialog(&ctx),
            );
        }
        app.attachment_ui.name = "typed-container".into();
        app.attachment_ui.folder = "/workspace".into();
        assert!(
            Request {
                container: app.attachment_ui.name.clone(),
                folder: app.attachment_ui.folder.clone().into()
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn histories_do_not_fall_back_to_local_tabs_and_skip_missing_files() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("file");
        std::fs::write(&file, "content").unwrap();
        let settings = Settings {
            open_files: vec![file.clone()],
            active_file: Some(file.clone()),
            ..Default::default()
        };
        let history = root.path().join("tabs.json");
        assert!(
            tab_settings(&settings, Some(&history))
                .unwrap()
                .open_files
                .is_empty()
        );
        write_tabs(
            &history,
            &[file.clone(), root.path().join("missing")],
            Some(file.clone()),
        )
        .unwrap();
        let restored = tab_settings(&settings, Some(&history)).unwrap();
        assert_eq!(
            super::super::persistence::restore_open_files(&restored).0,
            [file]
        );
        assert_eq!(settings.open_files.len(), 1);
    }
}
