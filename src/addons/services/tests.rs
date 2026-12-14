use super::*;
#[test]
fn github_issue_closure_requires_the_expected_issue_and_known_state() {
    assert_eq!(
        github_issue_response(r#"{"number":42,"state":"closed"}"#, 42),
        Ok(true)
    );
    assert_eq!(
        github_issue_response(r#"{"number":42,"state":"open"}"#, 42),
        Ok(false)
    );
    for output in [
        "invalid JSON",
        r#"{"number":41,"state":"closed"}"#,
        r#"{"number":42,"state":"unknown"}"#,
        r#"{"number":42,"state":"closed","pull_request":{}}"#,
    ] {
        assert!(github_issue_response(output, 42).is_err());
    }
}

#[test]
fn redacts_raw_and_encoded_tokens() {
    let secret = "test-private-value";
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{secret}"));
    let result = scrub(&format!("{secret} {encoded}"), Some(secret));
    assert_eq!(result, "[redacted] [redacted]");
}
#[test]
fn refuses_credential_forwarding_to_a_different_origin() {
    let manifest = Manifest {
        id: "fixture".into(),
        name: "Fixture".into(),
        version: "1".into(),
        protocol: 1,
        executable: "program".into(),
        icon: "icon.png".into(),
        description: String::new(),
        publisher: String::new(),
        target: None,
        credential: Some(focus_addon_sdk::Credential {
            origin: "https://api.github.com".into(),
            program: "gh".into(),
            environment: "GH_TOKEN".into(),
            git_origin: Some("https://github.com".into()),
            instructions: String::new(),
        }),
        ..Default::default()
    };
    let reply = execute(
        &manifest,
        None,
        None,
        Service::Http {
            method: "GET".into(),
            url: "https://other.example.invalid/".into(),
            body: None,
            credential: true,
        },
    );
    assert!(!reply.ok);
    assert!(reply.output.contains("does not match"));
    let reply = execute(
        &manifest,
        None,
        None,
        Service::Run {
            program: "other-tool".into(),
            args: vec![],
            input: None,
            credential: true,
        },
    );
    assert_eq!(reply.code, "credential_scope");
}
