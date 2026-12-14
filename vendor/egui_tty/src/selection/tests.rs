use super::*;
use libghostty_vt::TerminalOptions;

const CELL_WIDTH: f32 = 8.0;
const CELL_HEIGHT: f32 = 16.0;

fn terminal_showing(text: &str) -> Terminal<'static, 'static> {
    let mut terminal = Terminal::new(TerminalOptions {
        cols: 40,
        rows: 5,
        max_scrollback: 100,
    })
    .expect("expected a terminal");
    terminal.vt_write(text.as_bytes());
    terminal
}

/// A point some fraction of the way across a cell, in the surface pixels the gesture
/// measures in. The fraction matters: a cell joins the selection only once the pointer
/// is over more of it than not, which is the rule every other terminal follows.
fn at(cell: Cell, across: f32) -> (f32, f32) {
    (
        f32::from(cell.x) * CELL_WIDTH + CELL_WIDTH * across,
        f32::from(cell.y) * CELL_HEIGHT + CELL_HEIGHT / 2.0,
    )
}

fn cell(x: u16, y: u16) -> Cell {
    Cell { x, y }
}

/// Sweep from one cell to another: press against the near edge of the first cell and let
/// go against the far edge of the last, which is what the hand does.
fn drag_across(terminal: &Terminal<'_, '_>, from: Cell, to: Cell) -> Pointer {
    let forward = (to.y, to.x) >= (from.y, from.x);
    let (from_at, to_at) = if forward {
        (at(from, 0.25), at(to, 0.75))
    } else {
        (at(from, 0.75), at(to, 0.25))
    };

    let mut pointer = Pointer::new().expect("expected a gesture");
    pointer
        .press(terminal, from, from_at, Duration::from_secs(1))
        .expect("expected the press to land");
    pointer
        .drag(
            terminal,
            to,
            to_at,
            geometry(40, CELL_WIDTH, 0.0, CELL_HEIGHT * 5.0),
            false,
        )
        .expect("expected the drag to land");
    pointer.release(terminal).expect("expected the release");
    pointer
}

#[test]
fn dragging_across_a_line_selects_what_the_pointer_swept() {
    let terminal = terminal_showing("hello world");
    drag_across(&terminal, cell(0, 0), cell(4, 0));

    assert_eq!(selected_text(&terminal).as_deref(), Some("hello"));
}

#[test]
fn a_selection_can_run_backwards_and_over_more_than_one_row() {
    let terminal = terminal_showing("first line\r\nsecond line");
    // Started on the second row and dragged back up to the first.
    drag_across(&terminal, cell(5, 1), cell(0, 0));

    let selected = selected_text(&terminal).expect("expected a selection");
    assert!(selected.starts_with("first line"), "got {selected:?}");
    assert!(
        selected.contains("second"),
        "a selection that started below has to reach back over the row break, got {selected:?}"
    );
}

/// A press and release on one spot is a click. It clears any selection rather than
/// making a one-cell one, which is what lets a click through to open a link.
#[test]
fn a_click_that_never_moved_selects_nothing() {
    let terminal = terminal_showing("hello world");
    drag_across(&terminal, cell(0, 0), cell(4, 0));
    assert!(selected_text(&terminal).is_some(), "something is selected");

    let mut pointer = Pointer::new().expect("expected a gesture");
    pointer
        .press(
            &terminal,
            cell(2, 0),
            at(cell(2, 0), 0.5),
            Duration::from_secs(2),
        )
        .expect("expected the press to land");
    assert!(!pointer.dragged(&terminal), "the pointer never moved");
    pointer.release(&terminal).expect("expected the release");

    assert_eq!(selected_text(&terminal), None, "the click cleared it");
}

#[test]
fn a_drag_is_recognised_as_one() {
    let terminal = terminal_showing("hello world");
    let pointer = drag_across(&terminal, cell(0, 0), cell(4, 0));

    assert!(pointer.dragged(&terminal), "the pointer swept four cells");
    assert!(!pointer.dragging, "and the release ended the gesture");
}

#[test]
fn nothing_selected_means_nothing_to_copy() {
    let terminal = terminal_showing("hello world");

    assert_eq!(selected_text(&terminal), None);
}

/// A program that turned bracketed paste on is told where the paste begins and ends, so
/// it can refuse to run it. One that did not gets carriage returns instead of newlines,
/// which is what a keyboard would have sent.
#[test]
fn paste_is_bracketed_only_when_the_program_asked_for_it() {
    let plain = terminal_showing("");
    let encoded = encode_paste(&plain, "one\ntwo").expect("expected an encoding");
    assert_eq!(encoded, b"one\rtwo");

    let bracketed = terminal_showing("\x1b[?2004h");
    let encoded = encode_paste(&bracketed, "one\ntwo").expect("expected an encoding");
    assert_eq!(encoded, b"\x1b[200~one\ntwo\x1b[201~");
}

/// A paste far bigger than the first guess at a buffer still goes through whole.
#[test]
fn a_long_paste_is_not_truncated() {
    let terminal = terminal_showing("");
    let long = "x".repeat(9_000);
    let encoded = encode_paste(&terminal, &long).expect("expected an encoding");

    assert_eq!(encoded.len(), long.len());
}
