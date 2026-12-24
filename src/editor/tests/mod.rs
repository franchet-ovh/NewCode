use super::{EditorApp, SidebarMode, text_view::EditorLayoutCache};
use crate::settings::Settings;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
mod attachment;
mod explorer;
mod geometry;
mod indentation;
mod layout;
mod mobile;
mod persistence;

pub(super) fn test_app() -> EditorApp {
    EditorApp {
        indentation: Default::default(),
        navigation: Default::default(),
        explorer_cache: Default::default(),
        disk_changes: Default::default(),
        settings: Settings::default(),
        pending_workspace: None,
        attachment_ui: Default::default(),
        container_tabs: None,
        settings_path: PathBuf::from("/tmp/focus-layout-test-unused.toml"),
        open_files: vec![PathBuf::from(
            "a_very_long_source_file_name_for_layout_testing.rs",
        )],
        active_file: Some(PathBuf::from(
            "a_very_long_source_file_name_for_layout_testing.rs",
        )),
        preview_file: None,
        unsaved_files: Default::default(),
        document_ids: Default::default(),
        next_document_id: 0,
        document_previews: Default::default(),
        images: Default::default(),
        buffer: "fn main() {\n    println!(\"Hello\");\n}\n".into(),
        columns: None,
        column_drag: None,
        source_history: Default::default(),
        dirty: true,
        terminals: Vec::new(),
        active_terminal: 0,
        new_terminal_error: None,
        bottom_tab: Default::default(),
        logs: Default::default(),
        dev_container: Default::default(),
        creation: None,
        deletion: None,
        rename_target: None,
        rename_text: String::new(),
        status: "Ready".into(),
        sidebar_mode: SidebarMode::Explorer,
        mobile: Default::default(),
        panels: false,
        panels_launch_override: false,
        git_ui: crate::git_ui::GitUi::default(),
        addons: crate::addons::Addons::default(),
        updates: Default::default(),
        log_preferences: Default::default(),
        log_preferences_path: PathBuf::from("/tmp/focus-logging-test-unused.toml"),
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
    }
}

mod terminal;

mod preview;

mod addons;

mod diff;
