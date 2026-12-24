//! Application state and pane orchestration. Feature implementations live in sibling modules.
use crate::{settings::Settings, terminal::Terminal, ui_theme as theme};
use creation::NewEntry;
use deletion::Deletion;
use eframe::egui;
use persistence::restore_open_files;
use search::WorkspaceSearch;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use text_view::EditorLayoutCache;

mod addons;
mod clipboard;
mod close_dialog;
mod column_selection;
mod container_attach;
mod creation;
mod deletion;
mod disk_changes;
mod document_paths;
mod document_preview;
mod documents;
mod explorer;
mod image_viewer;
mod indentation;
mod language;
mod layout;
mod logs;
mod mobile;
mod navigation;
mod persistence;
mod search;
mod shell;
pub(crate) mod shortcuts;
mod sidebar;
mod source_edit;
mod source_history;
mod status;
mod tab_layout;
mod tabs;
mod terminal_input;
mod text_view;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarMode {
    Explorer,
    Search,
    Git,
    Addon,
    AddonManager,
    Settings,
}

pub(crate) struct EditorApp {
    indentation: indentation::State,
    navigation: navigation::Navigation,
    explorer_cache: HashMap<PathBuf, Vec<explorer::TreeEntry>>,
    disk_changes: disk_changes::DiskChanges,
    settings: Settings,
    settings_path: PathBuf,
    pending_workspace: Option<PathBuf>,
    attachment_ui: container_attach::AttachUi,
    container_tabs: Option<PathBuf>,
    open_files: Vec<PathBuf>,
    active_file: Option<PathBuf>,
    preview_file: Option<PathBuf>,
    unsaved_files: HashMap<PathBuf, String>,
    document_ids: HashMap<PathBuf, egui::Id>,
    next_document_id: u64,
    document_previews: document_preview::Previews,
    images: image_viewer::Images,
    buffer: String,
    columns: Option<column_selection::ColumnSelection>,
    column_drag: Option<egui::Vec2>,
    source_history: HashMap<egui::Id, source_history::SourceHistory>,
    dirty: bool,
    terminals: Vec<Result<Terminal, String>>,
    active_terminal: usize,
    new_terminal_error: Option<String>,
    bottom_tab: logs::Tab,
    logs: logs::Logs,
    dev_container: crate::dev_container::DevContainer,
    creation: Option<NewEntry>,
    deletion: Option<Deletion>,
    rename_target: Option<PathBuf>,
    rename_text: String,
    status: String,
    sidebar_mode: SidebarMode,
    mobile: mobile::MobileState,
    // The active layout is fixed for all rendering passes of a frame.
    panels: bool,
    panels_launch_override: bool,
    git_ui: crate::git_ui::GitUi,
    addons: crate::addons::Addons,
    updates: crate::updates::Updates,
    log_preferences: crate::logging::Preferences,
    log_preferences_path: PathBuf,
    search_query: String,
    workspace_search: WorkspaceSearch,
    pending_editor_cursor: Option<usize>,
    find_open: bool,
    find_query: String,
    find_query_snapshot: String,
    find_active: Option<usize>,
    close_confirmation: Option<PathBuf>,
    close_queue: std::collections::VecDeque<PathBuf>,
    open_file_filter: String,
    reveal_active_tab: bool,
    editor_layout_cache: Arc<Mutex<EditorLayoutCache>>,
}

impl EditorApp {
    pub(crate) fn new(ctx: &egui::Context, arguments: &crate::logging::Arguments) -> Self {
        ctx.memory_mut(|memory| *memory = Default::default());
        crate::logging::session::attach(ctx);
        let directory_argument = arguments.workspace.as_deref().filter(|p| p.is_dir());
        let log_preferences_path = crate::logging::config::path().unwrap_or_default();
        let log_preferences = crate::logging::config::load(&log_preferences_path);
        let (settings, settings_path) = crate::settings::load_workspace(directory_argument)
            .unwrap_or_else(|error| {
                log::warn!("{error}");
                // Keep attachment intent even if settings become unreadable after preflight.
                (
                    Settings {
                        workspace: arguments
                            .attachment
                            .as_ref()
                            .map(|attachment| attachment.runtime.host_workspace.clone()),
                        ..Default::default()
                    },
                    PathBuf::new(),
                )
            });
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(crate::launch::window_title(
            settings.workspace.as_deref(),
        )));
        log::info!(
            "Workspace initialized selected={}",
            settings.workspace.is_some()
        );
        let cwd = settings.workspace.as_deref();
        let dev_container = arguments
            .attachment
            .clone()
            .map(crate::dev_container::DevContainer::attached)
            .unwrap_or_default();
        let terminal = Self::spawn_terminal(ctx, "", cwd, dev_container.runtime());
        theme::apply(ctx, settings.appearance);
        let container_tabs = arguments.attachment.as_ref().and_then(|attachment| {
            container_attach::session_path(attachment)
                .map_err(|error| log::warn!("{error}"))
                .ok()
        });
        let tabs = container_attach::tab_settings(&settings, container_tabs.as_deref())
            .unwrap_or_else(|error| {
                log::warn!("{error}");
                let mut empty = settings.clone();
                empty.open_files.clear();
                empty.active_file = None;
                empty
            });
        let mut addons = crate::addons::Addons::default();
        addons.set_log_levels(&log_preferences.addons);
        addons.sync(settings.workspace.as_deref(), dev_container.runtime());
        addons.set_workspace_storage(settings.workspace.as_deref());
        addons.discover(&settings.addon_enabled);
        addons.suppressed = arguments.disabled_addons.clone();
        addons.apply_settings(&settings.addon_enabled, &settings.addon_state);
        addons.enable_update_checks();
        let (open_files, active_file, buffer) =
            restore_open_files(&tabs, addons.image_viewer_enabled());
        let next_document_id = open_files.len() as u64;
        let document_ids = open_files
            .iter()
            .enumerate()
            .map(|(index, path)| {
                (
                    path.clone(),
                    egui::Id::new(("document_editor", index as u64 + 1)),
                )
            })
            .collect();
        let panels = arguments.panels || settings.layout == crate::settings::Layout::Panels;
        let mut app = Self {
            indentation: indentation::State::load(),
            navigation: Default::default(),
            explorer_cache: Default::default(),
            disk_changes: Default::default(),
            settings,
            settings_path,
            pending_workspace: None,
            attachment_ui: Default::default(),
            container_tabs,
            open_files,
            active_file,
            preview_file: None,
            unsaved_files: HashMap::new(),
            document_ids,
            next_document_id,
            document_previews: Default::default(),
            images: Default::default(),
            buffer,
            columns: None,
            column_drag: None,
            source_history: Default::default(),
            dirty: false,
            terminals: vec![terminal],
            active_terminal: 0,
            new_terminal_error: None,
            bottom_tab: Default::default(),
            logs: Default::default(),
            dev_container,
            creation: None,
            deletion: None,
            rename_target: None,
            rename_text: String::new(),
            status: "Ready".into(),
            sidebar_mode: SidebarMode::Explorer,
            mobile: Default::default(),
            panels,
            panels_launch_override: arguments.panels,
            git_ui: crate::git_ui::GitUi::default(),
            addons,
            updates: crate::updates::Updates::new(),
            log_preferences,
            log_preferences_path,
            search_query: String::new(),
            workspace_search: Default::default(),
            pending_editor_cursor: None,
            find_open: false,
            find_query: String::new(),
            find_query_snapshot: String::new(),
            find_active: None,
            close_confirmation: None,
            close_queue: Default::default(),
            open_file_filter: String::new(),
            reveal_active_tab: true,
            editor_layout_cache: Arc::new(Mutex::new(EditorLayoutCache::default())),
        };
        app.restore_image_tabs();
        app.initialize_disk_changes();
        app
    }

    fn worktree_busy(&self) -> bool {
        self.addons.worktree_busy() || self.git_ui.worktree_busy()
    }

    pub(crate) fn has_unsaved_changes(&self) -> bool {
        self.open_files.iter().any(|path| self.file_is_dirty(path))
    }

    pub(crate) fn window_title(&self) -> String {
        let mut title = crate::launch::window_title(self.settings.workspace.as_deref());
        if self.dev_container.runtime().is_some() {
            title.push_str(" — Devcontainer");
        }
        title
    }
    pub(crate) fn workspace(&self) -> Option<std::path::PathBuf> {
        self.settings.workspace.clone()
    }

    pub(crate) fn task_summary(&self) -> Option<focus_addon_sdk::AgentTaskSummary> {
        self.addons.task_summary()
    }

    pub(crate) fn save_documents(&mut self) -> bool {
        let paths: Vec<_> = self
            .open_files
            .iter()
            .filter(|path| self.file_is_dirty(path))
            .cloned()
            .collect();
        paths.iter().all(|path| self.save_document(path))
    }

    pub(crate) fn render(&mut self, root: &mut egui::Ui) {
        let context = root.ctx().clone();
        let ctx = &context;
        if ctx.current_pass_index() == 0 {
            self.apply_workspace_layout(ctx);
        }
        self.indentation_dialog(ctx);
        if let Some((purpose, path)) = crate::file_picker::take(ctx) {
            match purpose {
                crate::file_picker::Purpose::Workspace => self.request_workspace(path),
                crate::file_picker::Purpose::Move(source) => {
                    if let Err(error) = std::fs::rename(&source, &path) {
                        self.status = format!("Move failed: {error}");
                    } else {
                        self.update_open_path(&source, &path);
                    }
                }
                crate::file_picker::Purpose::Addon => self.addons.install_local(ctx, path),
            }
        }
        self.poll_attachment(ctx);
        self.poll_workspace_search(ctx);
        self.dev_container
            .sync_workspace(self.settings.workspace.as_deref());
        if self.dev_container.tick() {
            let cwd = self.settings.workspace.clone();
            self.reset_terminals(
                ctx,
                cwd.as_deref(),
                self.dev_container.runtime().cloned().as_ref(),
            );
            self.status = self
                .dev_container
                .label()
                .map(|name| format!("Connected to {name}"))
                .unwrap_or_else(|| "Using local workspace".into());
        }
        let cwd = self.settings.workspace.clone();
        let runtime = self.dev_container.runtime().cloned();
        if self
            .terminals
            .iter()
            .filter_map(|session| session.as_ref().ok())
            .any(|terminal| !terminal.matches_context(cwd.as_deref(), runtime.as_ref()))
        {
            self.reset_terminals(ctx, cwd.as_deref(), runtime.as_ref());
        }
        let save_path = if self.text_document_active()
            && !self.terminal_focused(ctx)
            && shortcuts::consume(ctx, shortcuts::SAVE)
        {
            self.active_file.clone()
        } else {
            None
        };
        let opened_find = self.editor_shortcuts(ctx);
        self.update_addons(ctx);
        if !self.addons.image_viewer_enabled() {
            self.images.invalidate();
        }
        self.updates.tick(ctx);
        self.update_window_title(ctx);
        // Hidden panels still own live processes and asynchronous work.
        self.poll_terminals(ctx);
        self.git_ui
            .background_tick(self.settings.workspace.as_deref(), runtime.as_ref(), ctx);
        self.cancel_creation_for_workspace_change();
        self.refresh_indentation();
        let compact = self.single_panel_layout(ctx.viewport_rect().width());
        if compact {
            self.mobile_layout(root, opened_find);
        } else {
            if self.mobile.was_compact
                && self.sidebar_mode == SidebarMode::Settings
                && let Some(id) = ctx.memory(|memory| memory.focused())
            {
                ctx.memory_mut(|memory| memory.surrender_focus(id));
            }
            self.mobile.drawer_open = false;
            self.toolbar(root);
            self.status_bar(root);
            let cwd = self.settings.workspace.clone();
            let runtime = self.dev_container.runtime().cloned();
            self.activity_bar(root);
            self.sidebar(root);
            self.addons.right_panel(
                root,
                &mut self.settings.right_width,
                &mut self.settings.selected_right_addon,
            );
            self.shell_panel(root, cwd.as_deref(), runtime.as_ref());
            self.document_panel(root, opened_find);
        }
        self.mobile.was_compact = compact;
        self.prepare_panel_input(ctx, self.mobile.was_compact);
        if let Some(path) = save_path {
            self.save_document(&path);
        }
        self.poll_disk_changes(ctx);
        self.update_navigation(ctx);
        if !self.disk_changes.has_conflict() {
            self.language_navigation_ui(ctx);
            self.attach_dialog(ctx);
            self.rename_dialog(ctx);
            self.close_dialog(ctx);
            if !self.disk_changes.has_conflict() {
                self.workspace_switch_dialog(ctx);
            }
            self.addon_dialogs(ctx);
            self.deletion_dialog(ctx);
            crate::file_picker::show(ctx);
        }
        self.disk_change_dialog(ctx);
        if self.sidebar_mode == SidebarMode::Git && !self.disk_changes.has_conflict() {
            let mut dirty: Vec<_> = self.unsaved_files.keys().cloned().collect();
            if self.dirty {
                dirty.extend(self.active_file.iter().cloned());
            }
            self.git_ui.confirm_worktree(ctx, &dirty);
        }
        self.cancel_unfocused_creation(ctx);
    }
}
impl eframe::App for EditorApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.apply_workspace_layout(ctx);
        let compact = self.single_panel_layout(
            raw.screen_rect
                .unwrap_or_else(|| ctx.viewport_rect())
                .width(),
        );
        self.prepare_panel_input(ctx, compact);
        let host_shortcuts = self.document_shortcuts();
        self.addons.route_input(raw, host_shortcuts);
        self.route_terminal_input(ctx, raw);
    }
    fn persist_egui_memory(&self) -> bool {
        false
    }
    fn save(&mut self, _storage: &mut dyn eframe::Storage) {
        self.save_settings();
    }
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.render(ui);
    }
}

impl Drop for EditorApp {
    fn drop(&mut self) {
        self.navigation.client.shutdown();
    }
}
