//! Bounded, line-oriented diagnostics with targeted credential/command redaction.
use crate::logging::redaction::sanitize;
use std::process::Output;

pub(super) fn failure(operation: &str, detail: &str) {
    for line in sanitize(detail) {
        log::warn!(target: "focus_editor::dev_container", "Dev Container {operation} failed: {line}");
    }
}

/// Keep both streams and their tails: the actual build error often follows progress.
pub(super) fn compose_failure(output: &Output) -> String {
    let mut detail = format!("Docker Compose failed ({})", output.status);
    for (name, bytes) in [
        ("stdout", output.stdout.as_slice()),
        ("stderr", output.stderr.as_slice()),
    ] {
        let text = String::from_utf8_lossy(bytes);
        if !text.trim().is_empty() {
            detail.push_str(&format!("\n{name}:\n{}", bounded_stream(text.trim())));
        }
    }
    detail
}
fn bounded_stream(text: &str) -> String {
    if text.len() <= 6000 {
        return text.into();
    }
    let mut head = 1000;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - 5000;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}\n[output truncated]\n{}", &text[..head], &text[tail..])
}

#[cfg(test)]
mod tests;
