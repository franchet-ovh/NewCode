use super::{EditorApp, test_app};
use crate::{terminal::Terminal, ui_theme};
use eframe::egui::{self, Event, Key, Modifiers};
use std::{
    io::Write,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);
impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
struct Harness {
    app: EditorApp,
    ctx: egui::Context,
    capture: Capture,
    output: std::sync::mpsc::Sender<Vec<u8>>,
    size: egui::Vec2,
}
impl Harness {
    fn new() -> Self {
        let ctx = egui::Context::default();
        ui_theme::apply(&ctx, crate::ui_theme::Appearance::Light);
        let mut app = test_app();
        let capture = Capture::default();
        let mut terminal = Terminal::spawn("exec /bin/cat", None, ctx.clone()).unwrap();
        let output = terminal.capture_output(Box::new(capture.clone()));
        app.terminals.push(Ok(terminal));
        Self {
            app,
            ctx,
            capture,
            output,
            size: egui::vec2(1000.0, 700.0),
        }
    }
    fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
        let modifiers = events
            .iter()
            .rev()
            .find_map(|event| match event {
                Event::Key { modifiers, .. } => Some(*modifiers),
                _ => None,
            })
            .unwrap_or_default();
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.size)),
            events: std::iter::once(Event::ModifiersChanged(modifiers))
                .chain(events)
                .collect(),
            ..Default::default()
        };
        eframe::App::raw_input_hook(&mut self.app, &self.ctx, &mut input);
        crate::test_frame(&self.ctx, input, |root| self.app.render(root))
    }
    fn rect(&self) -> egui::Rect {
        self.ctx
            .data(|data| data.get_temp(super::super::terminal_input::terminal_id().with("rect")))
            .unwrap()
    }
    fn click(&mut self, pos: egui::Pos2) {
        self.frame(vec![Event::PointerMoved(pos), pointer(pos, true)]);
        self.frame(vec![pointer(pos, false)]);
    }
    fn focused(&self) -> bool {
        super::super::terminal_input::focused(&self.ctx)
    }
}
fn key(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    }
}
fn pointer(pos: egui::Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: Modifiers::NONE,
    }
}

#[test]
fn terminal_captures_keys_from_first_tab_without_editor_actions() {
    let mut h = Harness::new();
    h.frame(vec![]);
    h.click(h.rect().center());
    assert!(h.focused());
    for event in [
        key(Key::Tab, Modifiers::NONE),
        key(Key::Tab, Modifiers::SHIFT),
        key(Key::Escape, Modifiers::NONE),
        key(Key::ArrowUp, Modifiers::NONE),
        key(Key::ArrowLeft, Modifiers::NONE),
    ] {
        let description = format!("{event:?}");
        h.frame(vec![event]);
        assert!(h.focused(), "terminal lost focus for {description}");
    }
    let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
    h.frame(vec![
        key(Key::F, ctrl),
        key(Key::W, ctrl),
        key(Key::S, ctrl),
    ]);
    assert!(!h.app.find_open);
    assert!(h.app.close_confirmation.is_none());
    assert_eq!(h.app.open_files.len(), 1);
    h.frame(vec![Event::Text("abc é".into())]);
    h.frame(vec![Event::Copy]);
    h.frame(vec![Event::Cut]);
    h.frame(vec![Event::Paste("pasted".into())]);
    let mut expected = b"\t\x1b[Z\x1b\x1b[A\x1b[D\x06\x17\x13abc \xc3\xa9".to_vec();
    // macOS Copy/Cut events belong to Command shortcuts; Ctrl+C/X arrive as keys.
    if !cfg!(target_os = "macos") {
        expected.extend_from_slice(b"\x03\x18");
    }
    expected.extend_from_slice(b"pasted");
    assert_eq!(*h.capture.0.lock().unwrap(), expected);
    h.frame(vec![Event::Ime(egui::ImeEvent::Commit("日本語".into()))]);
    assert!(h.capture.0.lock().unwrap().ends_with("日本語".as_bytes()));
    let sent = h.capture.0.lock().unwrap().clone();
    h.frame(vec![]);
    assert_eq!(
        *h.capture.0.lock().unwrap(),
        sent,
        "an idle frame resent input"
    );
}

#[test]
fn mac_client_preserves_terminal_control_keys() {
    let mut h = Harness::new();
    h.ctx.set_os(egui::os::OperatingSystem::Mac);
    h.frame(vec![]);
    h.click(h.rect().center());
    assert!(h.focused());
    h.frame(vec![
        key(Key::C, Modifiers::CTRL),
        key(Key::Z, Modifiers::CTRL),
        key(Key::S, Modifiers::CTRL),
    ]);
    // On a Mac client, clipboard events represent Command even on a Linux host.
    h.frame(vec![Event::Copy, Event::Cut]);
    h.frame(vec![Event::Paste("pasted".into())]);
    assert_eq!(*h.capture.0.lock().unwrap(), b"\x03\x1a\x13pasted");
}

#[test]
fn mac_editing_shortcuts_target_the_document_and_focused_find_field() {
    let mut h = Harness::new();
    h.ctx.set_os(egui::os::OperatingSystem::Mac);
    let command = Modifiers::COMMAND | Modifiers::MAC_CMD;
    let undo = key(Key::Z, command);
    let redo = key(Key::Z, command | Modifiers::SHIFT);
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("example.txt");
    std::fs::write(&path, "original").unwrap();
    assert!(h.app.open_file(path.clone()));
    h.frame(vec![]);
    let editor = h.ctx.read_response(h.app.editor_id()).unwrap().rect;
    h.click(editor.center());
    h.frame(vec![key(Key::A, command)]);
    let output = h.frame(vec![Event::Copy]);
    assert_eq!(
        output.platform_output.commands,
        [egui::OutputCommand::CopyText("original".into())]
    );
    let output = h.frame(vec![Event::Cut]);
    assert_eq!(
        output.platform_output.commands,
        [egui::OutputCommand::CopyText("original".into())]
    );
    assert!(h.app.buffer.is_empty());
    h.frame(vec![undo.clone()]);
    assert_eq!(h.app.buffer, "original");
    h.frame(vec![redo.clone()]);
    assert!(h.app.buffer.is_empty());
    h.frame(vec![Event::Paste("draft".into())]);

    h.frame(vec![key(Key::F, command)]);
    let find_id = egui::Id::new("find_in_file_query");
    assert!(h.app.find_open && h.ctx.memory(|m| m.has_focus(find_id)));
    h.frame(vec![Event::Paste("query".into())]);
    assert_eq!(h.app.find_query, "query");
    h.frame(vec![undo]);
    assert!(h.app.find_query.is_empty());
    h.frame(vec![redo]);
    assert_eq!(h.app.find_query, "query");
    h.frame(vec![key(Key::A, command)]);
    for event in [Event::Copy, Event::Cut] {
        let output = h.frame(vec![event]);
        assert_eq!(
            output.platform_output.commands,
            [egui::OutputCommand::CopyText("query".into())]
        );
    }
    assert!(h.app.find_query.is_empty());

    assert_eq!(h.app.buffer, "draft");
    h.frame(vec![key(Key::S, Modifiers::CTRL)]);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "original");
    h.frame(vec![key(Key::S, command)]);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "draft");
    assert!(!h.app.dirty);
    assert!(h.ctx.memory(|m| m.has_focus(find_id)));
}

#[test]
fn outside_click_restores_editor_shortcuts() {
    let mut h = Harness::new();
    h.frame(vec![]);
    h.click(h.rect().center());
    let editor = h
        .ctx
        .read_response(h.app.editor_id())
        .unwrap()
        .rect
        .center();
    h.click(editor);
    assert!(!h.focused());
    h.frame(vec![key(Key::F, Modifiers::CTRL | Modifiers::COMMAND)]);
    assert!(h.app.find_open);
}

#[test]
fn terminal_output_updates_input_modes_even_across_reads() {
    let mut h = Harness::new();
    h.frame(vec![]);
    h.click(h.rect().center());
    h.output.send(b"\x1b[?1;20".to_vec()).unwrap();
    h.frame(vec![]);
    h.output.send(b"04h".to_vec()).unwrap();
    h.frame(vec![
        key(Key::ArrowUp, Modifiers::NONE),
        Event::Paste("hello".into()),
    ]);
    assert_eq!(
        *h.capture.0.lock().unwrap(),
        b"\x1bOA\x1b[200~hello\x1b[201~"
    );
}

#[test]
fn clicking_editor_transfers_typing_back_to_it() {
    let mut h = Harness::new();
    h.frame(vec![]);
    h.click(h.rect().center());
    assert!(h.focused());
    let editor_id = egui::Id::new("main_editor_text");
    let pos = h.ctx.read_response(editor_id).unwrap().rect.center();
    h.click(pos);
    assert!(!h.focused());
    assert!(h.ctx.memory(|m| m.has_focus(editor_id)));
    h.frame(vec![Event::Text("typed in editor".into())]);
    assert!(h.app.buffer.contains("typed in editor"));
    assert!(h.capture.0.lock().unwrap().is_empty());
}

#[test]
fn logs_tab_preserves_process_drains_output_and_does_not_capture_keys() {
    let mut h = Harness::new();
    h.frame(vec![]);
    h.click(h.rect().center());
    let process = h.app.terminals[0].as_ref().unwrap().process_id();
    h.app.bottom_tab = super::super::logs::Tab::Logs;
    let mut raw = egui::RawInput {
        events: vec![
            Event::Text("search logs".into()),
            key(Key::Tab, Modifiers::NONE),
        ],
        ..Default::default()
    };
    h.app.route_terminal_input(&h.ctx, &mut raw);
    assert_eq!(raw.events.len(), 2);
    assert!(h.capture.0.lock().unwrap().is_empty());
    h.output.send(b"background output".to_vec()).unwrap();
    h.frame(vec![]);
    assert!(!h.focused());
    let terminal = h.app.terminals[0].as_mut().unwrap();
    assert_eq!(terminal.process_id(), process);
    assert!(
        terminal
            .view
            .visible_text()
            .unwrap()
            .contains("background output")
    );
    h.app.bottom_tab = super::super::logs::Tab::Terminal;
    h.frame(vec![]);
    h.click(h.rect().center());
    h.frame(vec![Event::Text("sent".into())]);
    assert_eq!(*h.capture.0.lock().unwrap(), b"sent");
}

#[test]
fn scrollback_stays_put_when_background_output_arrives() {
    let mut h = Harness::new();
    h.frame(vec![]);
    let lines: String = (0..100)
        .map(|number| format!("line {number}\r\n"))
        .collect();
    h.output.send(lines.into_bytes()).unwrap();
    h.frame(vec![]);
    let latest = h.app.terminals[0]
        .as_mut()
        .unwrap()
        .view
        .visible_text()
        .unwrap();
    h.frame(vec![
        Event::PointerMoved(h.rect().center()),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, 12.0),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::NONE,
        },
    ]);
    // Let egui finish smoothing this wheel gesture before comparing the viewport.
    for _ in 0..20 {
        h.frame(vec![]);
    }
    let scrolled = h.app.terminals[0]
        .as_mut()
        .unwrap()
        .view
        .visible_text()
        .unwrap();
    assert_ne!(scrolled.lines().next(), latest.lines().next());
    h.output
        .send(b"more background output\r\n".to_vec())
        .unwrap();
    h.frame(vec![]);
    let after = h.app.terminals[0]
        .as_mut()
        .unwrap()
        .view
        .visible_text()
        .unwrap();
    assert_eq!(after.lines().next(), scrolled.lines().next());
}

#[test]
fn terminal_dropdown_switches_sessions_in_desktop_and_compact_layouts() {
    use super::mobile::text_position;

    for width in [1000.0, 390.0] {
        let mut h = Harness::new();
        h.size.x = width;
        h.app
            .select_mobile_panel(super::super::mobile::MobilePanel::Terminal, &h.ctx);
        let frame = h.frame(vec![]);
        let new_button = text_position(&frame, "New terminal").unwrap();
        h.click(new_button);
        assert_eq!(h.app.terminals.len(), 2);
        assert_eq!(h.app.active_terminal, 1);
        let frame = h.frame(vec![]);
        let dropdown = text_position(&frame, "Terminal 2").unwrap();
        h.click(dropdown);
        let frame = h.frame(vec![]);
        let first = text_position(&frame, "Terminal 1").unwrap();
        h.click(first);
        assert_eq!(h.app.active_terminal, 0);
    }
}

#[test]
fn terminal_sessions_drain_background_output_and_route_input_and_restart_to_active() {
    use super::super::terminal_input::terminal_id;
    use super::mobile::text_position;

    let mut h = Harness::new();
    h.frame(vec![]);
    let widget = |ctx: &egui::Context| {
        ctx.data(|data| data.get_temp::<egui::Id>(terminal_id().with("widget")))
    };
    let first_widget = widget(&h.ctx).unwrap();
    let first_pid = h.app.terminals[0].as_ref().unwrap().process_id();
    h.click(h.rect().center());
    h.frame(vec![Event::Text("first input".into())]);
    h.app.new_terminal(&h.ctx, None, None);
    assert!(!h.focused());
    assert_eq!(widget(&h.ctx), None);
    let second = h.app.terminals[1].as_mut().unwrap();
    second.command = "exec /bin/cat".into();
    let second_pid = second.process_id().unwrap();
    let second_capture = Capture::default();
    let _output = second.capture_output(Box::new(second_capture.clone()));
    h.output.send(b"background output".to_vec()).unwrap();
    h.frame(vec![Event::Paste("unfocused".into())]);
    let second_widget = widget(&h.ctx).unwrap();
    assert_ne!(second_widget, first_widget);
    assert!(second_capture.0.lock().unwrap().is_empty());
    assert!(
        h.app.terminals[0]
            .as_mut()
            .unwrap()
            .view
            .visible_text()
            .unwrap()
            .contains("background output")
    );
    h.click(h.rect().center());
    h.frame(vec![Event::Paste("second input".into())]);
    assert_eq!(*h.capture.0.lock().unwrap(), b"first input");
    assert_eq!(*second_capture.0.lock().unwrap(), b"second input");

    h.app.restart_terminal(&h.ctx, None, None);
    assert!(!h.focused());
    assert_eq!(widget(&h.ctx), None);
    assert_eq!(h.app.active_terminal, 1);
    assert_eq!(h.app.terminals[0].as_ref().unwrap().process_id(), first_pid);
    assert_ne!(
        h.app.terminals[1].as_ref().unwrap().process_id(),
        Some(second_pid)
    );
    crate::terminal::wait_reaped(second_pid);

    let frame = h.frame(vec![]);
    assert_ne!(widget(&h.ctx).unwrap(), second_widget);
    h.click(text_position(&frame, "Terminal 2").unwrap());
    let frame = h.frame(vec![]);
    h.click(text_position(&frame, "Terminal 1").unwrap());
    assert_eq!(widget(&h.ctx), Some(first_widget));
    h.click(h.rect().center());
    h.frame(vec![Event::Text(" again".into())]);
    assert_eq!(*h.capture.0.lock().unwrap(), b"first input again");
}

#[test]
fn terminal_launch_failure_keeps_the_current_session() {
    let mut h = Harness::new();
    h.app.new_terminal(&h.ctx, None, None);
    let pid = h.app.terminals[1].as_ref().unwrap().process_id();
    let directory = tempfile::tempdir().unwrap();
    h.app
        .new_terminal(&h.ctx, Some(&directory.path().join("missing")), None);
    assert_eq!(h.app.terminals.len(), 2);
    assert_eq!(h.app.active_terminal, 1);
    assert_eq!(h.app.terminals[1].as_ref().unwrap().process_id(), pid);
    let frame = h.frame(vec![]);
    assert!(super::mobile::text_position(&frame, "Terminal failed to start").is_some());
}

#[test]
fn switching_workspace_replaces_all_owned_terminal_sessions() {
    let mut h = Harness::new();
    h.app.new_terminal(&h.ctx, None, None);
    let pids: Vec<_> = h
        .app
        .terminals
        .iter()
        .map(|session| session.as_ref().unwrap().process_id().unwrap())
        .collect();
    h.frame(vec![]);
    h.click(h.rect().center());
    assert!(h.focused());
    let workspace = tempfile::tempdir().unwrap();
    h.app.settings.workspace = Some(workspace.path().to_path_buf());
    h.frame(vec![]);
    assert!(!h.focused());
    assert_eq!(h.app.active_terminal, 0);
    assert_eq!(h.app.terminals.len(), 1);
    assert!(
        h.app.terminals[0]
            .as_ref()
            .unwrap()
            .matches_context(Some(workspace.path()), None)
    );
    for pid in pids {
        crate::terminal::wait_reaped(pid);
    }
}

#[test]
fn selecting_text_copies_with_shift_and_ctrl_c_still_interrupts() {
    let mut h = Harness::new();
    h.frame(vec![]);
    h.output.send(b"copy me".to_vec()).unwrap();
    h.frame(vec![]);
    let font = crate::terminal_fonts::font_id();
    let (width, height) = h
        .ctx
        .fonts_mut(|fonts| (fonts.glyph_width(&font, 'M'), fonts.row_height(&font)));
    let start = h.rect().min + egui::vec2(6.0 + width * 0.1, 6.0 + height * 0.5);
    let end = start + egui::vec2(width * 7.0, 0.0);
    h.frame(vec![Event::PointerMoved(start), pointer(start, true)]);
    h.frame(vec![Event::PointerMoved(end)]);
    h.frame(vec![pointer(end, false)]);
    assert_eq!(
        h.app.terminals[0]
            .as_ref()
            .unwrap()
            .view
            .selected_text()
            .as_deref()
            .map(str::trim),
        Some("copy me")
    );
    let output = h.frame(vec![
        Event::ModifiersChanged(Modifiers::CTRL | Modifiers::SHIFT),
        Event::Copy,
    ]);
    assert!(output.platform_output.commands.iter().any(
        |command| matches!(command, egui::OutputCommand::CopyText(text) if text.trim() == "copy me")
    ));
    h.ctx.set_os(egui::os::OperatingSystem::Mac);
    let output = h.frame(vec![Event::Copy]);
    assert!(output.platform_output.commands.iter().any(
        |command| matches!(command, egui::OutputCommand::CopyText(text) if text.trim() == "copy me")
    ));
    assert!(h.capture.0.lock().unwrap().is_empty());
    h.frame(vec![key(Key::C, Modifiers::CTRL)]);
    assert_eq!(*h.capture.0.lock().unwrap(), b"\x03");
}
