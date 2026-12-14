//! Workspace search, Unicode-aware matching, Find navigation, and highlighting.

use super::EditorApp;
use crate::ui_theme::{self as theme, Icon};
use eframe::egui::{
    self,
    text::{LayoutJob, LayoutSection},
};
use std::{
    fs,
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

const PAGE_SIZE: usize = 100;
const PREVIEW_SIZE: usize = 240;

struct FileMatches {
    path: PathBuf,
    lines: Vec<(usize, String)>,
    end: usize, // Exclusive offset in the complete list of matching lines.
}

#[derive(Default)]
struct SearchResults {
    files: Vec<FileMatches>,
    len: usize,
}

impl SearchResults {
    fn page(&self, page: usize) -> impl Iterator<Item = (&Path, &[(usize, String)])> {
        let start = page * PAGE_SIZE;
        let end = start + PAGE_SIZE;
        let first = self.files.partition_point(|file| file.end <= start);
        self.files[first..].iter().map_while(move |file| {
            let file_start = file.end - file.lines.len();
            (file_start < end).then(|| {
                let from = start.saturating_sub(file_start);
                let to = end.min(file.end) - file_start;
                (file.path.as_path(), &file.lines[from..to])
            })
        })
    }
}

struct SearchRequest {
    root: PathBuf,
    query: String,
}

struct SearchScan {
    cancelled: Arc<AtomicBool>,
    result: mpsc::Receiver<SearchResults>,
    query: String,
}

impl Drop for SearchScan {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct WorkspaceSearch {
    active: Option<SearchScan>,
    pending: Option<SearchRequest>,
    results: SearchResults,
    page: usize,
}

impl WorkspaceSearch {
    pub(super) fn invalidate(&mut self) {
        // Keep the receiver until the cancelled scan stops reading.
        if let Some(scan) = &self.active {
            scan.cancelled.store(true, Ordering::Relaxed);
        }
        self.pending = None;
        self.results = SearchResults::default();
        self.page = 0;
    }

    fn searching(&self) -> bool {
        self.pending.is_some()
            || self
                .active
                .as_ref()
                .is_some_and(|scan| !scan.cancelled.load(Ordering::Relaxed))
    }

    fn start_pending(&mut self, ctx: &egui::Context) -> io::Result<()> {
        if self.active.is_some() {
            return Ok(());
        }
        let Some(request) = self.pending.take() else {
            return Ok(());
        };
        let (sender, result) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let query = request.query.clone();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("workspace-search".into())
            .spawn(move || {
                let results =
                    std::panic::catch_unwind(|| scan_workspace(&request, &worker_cancelled));
                if let Ok(results) = results {
                    let _ = sender.send(results);
                }
                drop(sender);
                ctx.request_repaint();
            })?;
        self.active = Some(SearchScan {
            cancelled,
            result,
            query,
        });
        Ok(())
    }

    fn poll(&mut self, ctx: &egui::Context) -> Option<String> {
        let scan = self.active.as_ref()?;
        let completed = match scan.result.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return None,
            result => result,
        };
        let scan = self.active.take().unwrap();
        if let Err(error) = self.start_pending(ctx) {
            log::warn!("Could not start workspace search: {error}");
            return Some("Workspace search failed".into());
        }
        if scan.cancelled.load(Ordering::Relaxed) {
            return None;
        }
        let Ok(results) = completed else {
            return Some("Workspace search failed".into());
        };
        let status = if results.len == 0 {
            format!("No matches for ‘{}’", scan.query)
        } else {
            format!(
                "Found {} matching lines in {} files",
                results.len,
                results.files.len()
            )
        };
        self.results = results;
        Some(status)
    }
}

fn scan_workspace(request: &SearchRequest, cancelled: &AtomicBool) -> SearchResults {
    let query = request.query.to_lowercase();
    let mut files = Vec::new();
    let mut directories = vec![request.root.clone()];
    while let Some(dir) = directories.pop() {
        if cancelled.load(Ordering::Relaxed) {
            return SearchResults::default();
        }
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries {
            if cancelled.load(Ordering::Relaxed) {
                return SearchResults::default();
            }
            let Ok(entry) = entry else { continue };
            if entry.file_name() == ".git" {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                directories.push(entry.path());
            } else if kind.is_file() {
                let path = entry.path();
                if let Ok(lines) = match_file(&path, &query, cancelled)
                    && !lines.is_empty()
                {
                    files.push(FileMatches {
                        path,
                        lines,
                        end: 0,
                    });
                }
            }
        }
    }
    if cancelled.load(Ordering::Relaxed) {
        return SearchResults::default();
    }
    files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    let mut len = 0;
    for file in &mut files {
        len += file.lines.len();
        file.end = len;
    }
    SearchResults { files, len }
}

fn match_file(
    path: &Path,
    query: &str,
    cancelled: &AtomicBool,
) -> io::Result<Vec<(usize, String)>> {
    let mut reader = BufReader::new(fs::File::open(path)?);
    let mut matches = Vec::new();
    let mut line = String::new();
    let mut line_number = 0;
    while !cancelled.load(Ordering::Relaxed) && reader.read_line(&mut line)? != 0 {
        line_number += 1;
        let content = line.lines().next().unwrap_or_default();
        if content.to_lowercase().contains(query) {
            let content = content.trim();
            let preview = match content.char_indices().nth(PREVIEW_SIZE) {
                Some((end, _)) => {
                    let mut preview = content[..end].to_owned();
                    preview.pop();
                    preview.push('…');
                    preview
                }
                None => content.to_owned(),
            };
            matches.push((line_number, preview));
        }
        line.clear();
    }
    Ok(matches)
}

fn find_ranges(text: &str, query: &str) -> Vec<(usize, usize)> {
    let needle = query.to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut folded = String::new();
    let mut original_char = Vec::new();
    for (index, ch) in text.chars().enumerate() {
        for lower in ch.to_lowercase() {
            folded.push(lower);
            original_char.push(index);
        }
    }
    folded
        .match_indices(&needle)
        .filter_map(|(byte, _)| {
            let start_folded = folded[..byte].chars().count();
            let end_folded = start_folded + needle.chars().count();
            let start = *original_char.get(start_folded)?;
            let end = original_char.get(end_folded.saturating_sub(1))? + 1;
            Some((start, end))
        })
        .collect()
}

pub(super) fn highlight_find_matches(
    job: &mut LayoutJob,
    text: &str,
    query: &str,
    active_match: Option<usize>,
    colors: theme::Colors,
) {
    let matches = find_ranges(text, query);
    if matches.is_empty() {
        return;
    }
    let char_bytes: Vec<usize> = text
        .char_indices()
        .map(|(byte, _)| byte)
        .chain(std::iter::once(text.len()))
        .collect();
    let byte_matches: Vec<(usize, usize)> = matches
        .iter()
        .filter_map(|(start, end)| Some((*char_bytes.get(*start)?, *char_bytes.get(*end)?)))
        .collect();
    let active_bytes = active_match.and_then(|index| byte_matches.get(index).copied());
    let original_sections = std::mem::take(&mut job.sections);
    for section in original_sections {
        let section_start = section.byte_range.start.0;
        let section_end = section.byte_range.end.0;
        let mut boundaries = vec![section_start, section_end];
        for (start, end) in &byte_matches {
            if *start < section_end && *end > section_start {
                boundaries.push((*start).max(section_start));
                boundaries.push((*end).min(section_end));
            }
        }
        boundaries.sort_unstable();
        boundaries.dedup();
        for pair in boundaries.windows(2) {
            let start = pair[0];
            let end = pair[1];
            if start == end {
                continue;
            }
            let mut part = section.clone();
            part.byte_range = start.into()..end.into();
            if let Some((active_start, active_end)) = active_bytes
                && start >= active_start
                && end <= active_end
            {
                part.format.background = colors.accent_soft;
            } else if byte_matches
                .iter()
                .any(|(match_start, match_end)| start >= *match_start && end <= *match_end)
            {
                part.format.background = colors.warning_soft;
            }
            job.sections.push(LayoutSection {
                leading_space: part.leading_space,
                byte_range: part.byte_range,
                format: part.format,
            });
        }
    }
}

impl EditorApp {
    fn search_workspace(&mut self, ctx: &egui::Context) {
        log::debug!("Workspace search requested");
        self.workspace_search.invalidate();
        let query = self.search_query.trim();
        if query.is_empty() {
            self.status = "Enter text to search for".into();
            return;
        }
        let Some(root) = self.settings.workspace.clone() else {
            self.status = "Choose a workspace before searching".into();
            return;
        };
        self.workspace_search.pending = Some(SearchRequest {
            root,
            query: query.to_owned(),
        });
        if let Err(error) = self.workspace_search.start_pending(ctx) {
            log::warn!("Could not start workspace search: {error}");
            self.status = "Workspace search failed".into();
        }
    }

    pub(super) fn poll_workspace_search(&mut self, ctx: &egui::Context) {
        if let Some(status) = self.workspace_search.poll(ctx) {
            self.status = status;
        }
    }

    pub(super) fn open_search_result(&mut self, path: PathBuf, line_number: usize) {
        log::debug!(
            "Open search result path={} line={line_number}",
            path.display()
        );
        if self.open_file(path) {
            self.pending_editor_cursor = Some(
                self.buffer
                    .split_inclusive('\n')
                    .take(line_number.saturating_sub(1))
                    .map(|line| line.chars().count())
                    .sum(),
            );
        }
    }

    pub(super) fn navigate_find(&mut self, ctx: &egui::Context, reverse: bool) {
        log::debug!("Navigate find reverse={reverse}");
        let matches = find_ranges(&self.buffer, &self.find_query);
        if matches.is_empty() {
            self.find_active = None;
            self.status = if self.find_query.is_empty() {
                "Enter text to find in this file".into()
            } else {
                "No matches in this file".into()
            };
            return;
        }
        let index = match self.find_active {
            Some(current) if reverse => (current + matches.len() - 1) % matches.len(),
            Some(current) => (current + 1) % matches.len(),
            None if reverse => matches.len() - 1,
            None => 0,
        };
        self.find_active = Some(index);
        self.pending_editor_cursor = Some(matches[index].0);
        ctx.memory_mut(|memory| memory.request_focus(egui::Id::new("find_in_file_query")));
    }
    pub(super) fn search_panel(&mut self, ui: &mut egui::Ui) {
        let mut run_search = false;
        ui.horizontal(|ui| {
            let response = ui.add(
                focus_addon_support::ui_theme::singleline(&mut self.search_query)
                    .hint_text("Search in project…")
                    .desired_width(
                        (ui.available_width()
                            - ui.spacing().interact_size.y
                            - ui.spacing().item_spacing.x)
                            .max(40.0),
                    ),
            );
            if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                run_search = true;
            }
            if theme::action_button(ui, Icon::Search, "", focus_addon_sdk::ButtonRole::Secondary)
                .on_hover_text("Search project · Enter")
                .clicked()
            {
                run_search = true;
            }
        });
        if run_search {
            self.search_workspace(ui.ctx());
        }
        let search = &mut self.workspace_search;
        if search.searching() {
            ui.label("Searching…");
            return;
        }
        let page_count = search.results.len.div_ceil(PAGE_SIZE);
        if page_count > 1 {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(search.page > 0, egui::Button::new("Previous"))
                    .clicked()
                {
                    search.page -= 1;
                }
                ui.label(format!("Page {} of {page_count}", search.page + 1));
                if ui
                    .add_enabled(search.page + 1 < page_count, egui::Button::new("Next"))
                    .clicked()
                {
                    search.page += 1;
                }
            });
        }
        let mut open_result = None;
        egui::ScrollArea::vertical()
            .id_salt(("workspace_search_results", search.page))
            .show(ui, |ui| {
                if search.results.len == 0 {
                    ui.vertical_centered(|ui| {
                        ui.add_space(12.0);
                        theme::empty_art(ui, Icon::Search, theme::colors(ui).accent);
                        ui.strong("Find across your project");
                        ui.label("Search saved file contents in the current workspace.");
                    });
                }
                for (path, lines) in search.results.page(search.page) {
                    let label = path
                        .strip_prefix(self.settings.workspace.as_deref().unwrap_or(Path::new("")))
                        .unwrap_or(path)
                        .display()
                        .to_string();
                    ui.add(egui::Label::new(theme::file_text(ui, path, &label)).wrap())
                        .on_hover_text(path.display().to_string());
                    for (line, preview) in lines {
                        let result = ui.selectable_label(
                            false,
                            egui::RichText::new(format!("{line:>4}  {preview}"))
                                .monospace()
                                .size(12.0)
                                .color(theme::colors(ui).muted),
                        );
                        if result.clicked() {
                            open_result = Some((path.to_owned(), *line));
                        }
                    }
                    ui.add_space(4.0);
                }
            });
        if let Some((path, line)) = open_result {
            self.open_search_result(path, line);
        }
    }
    pub(super) fn find_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, opened_find: bool) {
        if self.find_open {
            let matches = find_ranges(&self.buffer, &self.find_query);
            let mut query_changed = false;
            let mut navigate = None;
            let mut close_find = false;
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("Find").strong());
                let query = ui.add(
                    focus_addon_support::ui_theme::singleline(&mut self.find_query)
                        .id(egui::Id::new("find_in_file_query"))
                        .hint_text("Search in this file")
                        .desired_width(210.0),
                );
                if opened_find {
                    query.request_focus();
                }
                query_changed = query.changed();
                if query.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                    navigate = Some(ui.input(|input| input.modifiers.shift));
                }
                if ui
                    .add(focus_addon_support::ui_theme::control_button("↑"))
                    .on_hover_text("Previous match")
                    .clicked()
                {
                    navigate = Some(true);
                }
                if ui
                    .add(focus_addon_support::ui_theme::control_button("↓"))
                    .on_hover_text("Next match")
                    .clicked()
                {
                    navigate = Some(false);
                }
                ui.label(format!(
                    "{} / {}",
                    self.find_active.map(|index| index + 1).unwrap_or(0),
                    matches.len()
                ));
                close_find = ui
                    .add(focus_addon_support::ui_theme::control_button("×"))
                    .on_hover_text("Close find")
                    .clicked();
            });
            if query_changed || self.find_query_snapshot != self.find_query {
                self.find_query_snapshot = self.find_query.clone();
                self.find_active = None;
            }
            if let Some(reverse) = navigate {
                self.navigate_find(ctx, reverse);
            }
            if close_find {
                self.find_open = false;
                self.find_query.clear();
                self.find_query_snapshot.clear();
                self.find_active = None;
            }
            if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                self.find_open = false;
                self.find_active = None;
            }
        }
    }
}

#[cfg(test)]
mod workspace_search_tests;
