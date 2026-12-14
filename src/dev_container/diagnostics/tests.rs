use super::*;
use crate::logging::redaction::redact;
#[test]
fn buildkit_failure_keeps_exit_code_but_not_command_payload() {
    let line = r#"failed to solve: process "/bin/sh -c sudo apt update && echo private" did not complete successfully: exit code: 100"#;
    let result = redact(line, &[]);
    assert!(result.contains("failed to solve"));
    assert!(result.contains("exit code: 100"));
    assert!(!result.contains("sudo apt"));
    assert!(!result.contains("private"));
    assert!(
        redact(
            "executor failed running [/bin/sh -c private]: exit code: 2",
            &[]
        )
        .contains("exit code: 2")
    );
}
#[test]
fn secrets_are_redacted_without_hiding_the_surrounding_error() {
    let result = redact("ERROR TOKEN=hidden: access denied", &[]);
    assert!(!result.contains("hidden"));
    assert!(result.contains("access denied"));
    assert!(!redact("Authorization: Bearer opaque-value", &[]).contains("opaque-value"));
    assert!(!redact("https://user:pass@example.test denied", &[]).contains("user:pass"));
    assert!(
        !redact("unexpected opaque-value denied", &["opaque-value".into()])
            .contains("opaque-value")
    );
    assert_eq!(
        redact("authentication token expired", &[]),
        "authentication token expired"
    );
    assert!(!redact("3 | >>> RUN echo private", &[]).contains("echo private"));
    assert!(!redact("4 | >>> sudo apt install private", &[]).contains("install private"));
}
#[test]
fn diagnostics_are_line_oriented_and_bounded() {
    let result = sanitize("first error\nsecond error");
    assert_eq!(result, ["first error", "second error"]);
    assert!(
        sanitize(&"a".repeat(100_000))
            .iter()
            .map(String::len)
            .sum::<usize>()
            <= 16_100
    );
    let output = bounded_stream(&format!("{}\nactual failure at end", "é".repeat(40_000)));
    assert!(output.contains("actual failure at end"));
    assert!(output.contains("truncated"));
}
#[cfg(unix)]
#[test]
fn compose_failure_keeps_both_streams_and_status_including_stdout_only_errors() {
    use std::os::unix::process::ExitStatusExt;
    let mut output = Output {
        status: std::process::ExitStatus::from_raw(1 << 8),
        stdout: b"Unable to locate package example".to_vec(),
        stderr: b"Dockerfile:3".to_vec(),
    };
    let detail = compose_failure(&output);
    assert!(detail.contains("exit status: 1"));
    assert!(detail.contains("stdout:\nUnable to locate"));
    assert!(detail.contains("stderr:\nDockerfile:3"));
    output.stderr.clear();
    assert!(compose_failure(&output).contains("Unable to locate"));
}
