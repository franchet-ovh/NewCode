use super::*;
use libghostty_vt::TerminalOptions;

fn terminal_showing(lines: &[&str]) -> Terminal<'static, 'static> {
    let mut terminal = Terminal::new(TerminalOptions {
        cols: 40,
        rows: 4,
        max_scrollback: 200,
    })
    .expect("expected a terminal");
    for line in lines {
        terminal.vt_write(line.as_bytes());
        terminal.vt_write(b"\r\n");
    }
    terminal
}

#[test]
fn a_match_is_found_with_the_row_and_column_it_sits_at() {
    let terminal = terminal_showing(&["hello world", "nothing here"]);
    let found = find_all(&terminal, "world");

    assert_eq!(found.len(), 1);
    assert_eq!(found[0].column, 6);
    assert_eq!(found[0].width, 5);
}

#[test]
fn case_is_not_what_a_search_is_about() {
    let terminal = terminal_showing(&["Cargo.toml"]);

    assert_eq!(find_all(&terminal, "cargo").len(), 1);
    assert_eq!(find_all(&terminal, "CARGO").len(), 1);
}

#[test]
fn every_occurrence_on_a_row_is_its_own_match() {
    let terminal = terminal_showing(&["one two one two one"]);
    let found = find_all(&terminal, "one");

    assert_eq!(found.len(), 3);
    assert_eq!(
        found.iter().map(|found| found.column).collect::<Vec<_>>(),
        vec![0, 8, 16]
    );
}

/// The point of searching a shell: what has scrolled off the top is still findable, and
/// the row it comes back with counts from the top of the scrollback.
#[test]
fn a_match_that_scrolled_off_the_screen_is_still_found() {
    let mut lines: Vec<String> = (0..40)
        .map(|index| format!("filler line {index}"))
        .collect();
    lines.insert(3, "the needle is here".to_string());
    let borrowed: Vec<&str> = lines.iter().map(String::as_str).collect();
    let terminal = terminal_showing(&borrowed);

    let found = find_all(&terminal, "needle");
    assert_eq!(found.len(), 1, "the scrollback is searched too");
    assert_eq!(found[0].row, 3, "and the row counts from the top of it");
}

#[test]
fn showing_a_match_scrolls_to_it_and_selects_it() {
    let mut lines: Vec<String> = (0..40)
        .map(|index| format!("filler line {index}"))
        .collect();
    lines.insert(3, "the needle is here".to_string());
    let borrowed: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut terminal = terminal_showing(&borrowed);

    let found = find_all(&terminal, "needle");
    show(&mut terminal, found[0], 4).expect("expected the match to be shown");

    let selected = crate::selection::selected_text(&terminal).expect("showing a match selects it");
    assert_eq!(selected, "needle");
}

#[test]
fn an_empty_query_finds_nothing_rather_than_everything() {
    let terminal = terminal_showing(&["hello world"]);

    assert!(find_all(&terminal, "").is_empty());
}

#[test]
fn a_query_that_is_not_there_finds_nothing() {
    let terminal = terminal_showing(&["hello world"]);

    assert!(find_all(&terminal, "absent").is_empty());
}
