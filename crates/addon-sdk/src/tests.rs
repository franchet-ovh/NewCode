use super::*;
#[test]
fn manifest_category_is_required_and_nonempty() {
    let mut value = json!({"id":"tool","name":"Tool","version":"1","protocol":1,"executable":"program","icon":"icon.png"});
    assert!(serde_json::from_value::<Manifest>(value.clone()).is_err());
    value["category"] = json!("  ");
    assert!(serde_json::from_value::<Manifest>(value.clone()).is_err());
    value["category"] = json!("IA Harness");
    assert_eq!(
        serde_json::from_value::<Manifest>(value).unwrap().category,
        "IA Harness"
    );
}
#[test]
fn manifest_text_settings_are_optional_and_round_trip() {
    let mut legacy = json!({"category":"Test","id":"fixture","name":"Fixture","version":"1","protocol":1,"executable":"program","icon":"icon.png"});
    let manifest: Manifest = serde_json::from_value(legacy.clone()).unwrap();
    assert!(manifest.settings.is_empty());
    legacy["settings"] = json!([{"key":"binary_path","label":"Binary"}]);
    let manifest: Manifest = serde_json::from_value(legacy).unwrap();
    assert_eq!(manifest.settings[0].key, "binary_path");
    assert!(manifest.settings[0].description.is_empty());
    let restored: Manifest =
        serde_json::from_value(serde_json::to_value(manifest).unwrap()).unwrap();
    assert_eq!(restored.settings[0].label, "Binary");
}

#[test]
fn editor_range_boundaries_and_legacy_protocol_compatibility() {
    for version in ["0.4.8", "0.4.9", "0.4.99"] {
        assert!(check_compatibility(Some(">=0.4.8, <0.5.0"), 1, version).is_ok());
    }
    for version in ["0.4.7", "0.5.0", "0.5.0-rc.1"] {
        assert!(check_compatibility(Some(">=0.4.8, <0.5.0"), 1, version).is_err());
    }
    assert!(check_compatibility(Some("bad range"), 1, "0.4.8").is_err());
    assert!(check_compatibility(Some("*"), 99, "0.4.8").is_err());
    assert!(check_compatibility(None, 1, "0.4.8").is_ok());
}

#[test]
fn catalog_rejects_duplicate_packages_and_unsafe_archive_names() {
    let package = Package {
        category: String::new(),
        background_agents: false,
        id: "example".into(),
        name: "Example".into(),
        description: String::new(),
        publisher: String::new(),
        version: "1.0.0".into(),
        protocol: 1,
        editor_version_req: None,
        target: "linux".into(),
        archive: "example.tar.gz".into(),
        source_release: None,
        size: 1,
        sha256: "a".repeat(64),
    };
    let mut catalog = Catalog {
        schema: 1,
        release: "v1".into(),
        editor_version: "1.0.0".into(),
        packages: vec![package.clone()],
    };
    assert!(catalog.validate().is_ok());
    catalog.packages.push(package);
    assert!(catalog.validate().is_err());
    catalog.packages.pop();
    catalog.schema = 2;
    catalog.editor_version.clear();
    assert!(catalog.validate().is_err());
    catalog.packages[0].editor_version_req = Some(">=1.0.0, <2.0.0".into());
    assert!(catalog.validate().is_ok());
    catalog.packages[0].editor_version_req = Some("invalid".into());
    assert!(catalog.validate().is_err());
    catalog.packages[0].editor_version_req = Some("*".into());
    catalog.packages[0].archive = "../bad.tar.gz".into();
    assert!(catalog.validate().is_err());
}
#[test]
fn framing_and_interleaved_events() {
    let mut wire = Vec::new();
    write_message(
        &mut wire,
        &Message::notification("context.changed", Context::default()),
    )
    .unwrap();
    write_message(
        &mut wire,
        &Message::response(1, ServiceReply::success("ok")),
    )
    .unwrap();
    let mut client = Connection::new(io::Cursor::new(wire), Vec::new());
    let reply = client
        .call(
            0,
            Service::Git {
                operation: GitOperation::Read {
                    args: vec!["status".into()],
                },
            },
        )
        .unwrap();
    assert_eq!(reply.output, "ok");
    assert_eq!(
        client.receive().unwrap().unwrap().method.as_deref(),
        Some("context.changed")
    );
}
#[test]
fn rejects_truncated_and_oversized_frames() {
    assert!(read_message(&mut io::Cursor::new(b"{")).is_err());
    assert!(read_message(&mut io::Cursor::new(vec![b' '; MAX_MESSAGE + 1])).is_err());
}

#[test]
fn worker_usage_is_optional_and_preserves_zero() {
    let old: crate::AgentWorkerEvent =
        serde_json::from_str(r#"{"message":"running","session_id":null,"result":null}"#).unwrap();
    assert!(old.usage.is_none());

    let event: crate::AgentWorkerEvent = serde_json::from_str(
        r#"{"usage":{"id":"turn-1","tokens":{"input_tokens":0,"output_tokens":null}}}"#,
    )
    .unwrap();
    let wire = serde_json::to_value(event).unwrap();
    assert_eq!(wire["usage"]["tokens"]["input_tokens"], 0);
    assert!(wire["usage"]["tokens"]["output_tokens"].is_null());
    assert!(wire["result"].is_null());
}

#[test]
fn automatic_issue_and_review_managers_preserve_forge_defaults() {
    let mut environment = AgentEnvironment {
        sources: ["github", "gitlab", "local-issues"]
            .map(|id| Manifest {
                id: id.into(),
                ..Default::default()
            })
            .into(),
        ..Default::default()
    };
    assert!(environment.issue_source_enabled("github"));
    assert!(environment.issue_source_enabled("gitlab"));
    assert!(!environment.issue_source_enabled("local-issues"));
    assert_eq!(environment.review_destination("github"), "github");
    assert_eq!(environment.review_destination("gitlab"), "gitlab");
    environment.issue_manager = "local-issues".into();
    assert!(environment.issue_source_enabled("local-issues"));
    assert!(!environment.issue_source_enabled("github"));
    assert_eq!(environment.review_destination("local-issues"), "none");
    environment.review_manager = "gitlab".into();
    assert_eq!(environment.review_destination("local-issues"), "gitlab");
}

#[test]
fn delete_agent_issue_defaults_to_regular_deletion() {
    let mut request = json!({"kind": "delete_agent_issue", "id": "job", "group": "issue"});
    assert!(matches!(
        serde_json::from_value::<Service>(request.clone()).unwrap(),
        Service::DeleteAgentIssue { force: false, .. }
    ));
    request["force"] = json!(true);
    assert!(matches!(
        serde_json::from_value::<Service>(request).unwrap(),
        Service::DeleteAgentIssue { force: true, .. }
    ));
}

#[test]
fn container_storage_is_persistent_and_isolated_by_workspace_and_addon() {
    let mut context = Context {
        storage: "/host/workspaces/first/addon-data/codex".into(),
        runtime: Some(Runtime {
            host_workspace: "/project".into(),
            container_id: "old-container".into(),
            workspace_folder: "/work".into(),
            remote_user: None,
            workspace_storage: None,
        }),
        ..Default::default()
    };
    let data = std::path::Path::new("/container/share/focus-editor");
    let expected = data.join("workspaces/first/addon-data/codex");
    assert_eq!(context.container_storage(data).unwrap(), expected);
    context.runtime.as_mut().unwrap().container_id = "replacement".into();
    assert_eq!(context.container_storage(data).unwrap(), expected);
    context.storage = "/host/workspaces/second/addon-data/codex".into();
    assert_ne!(context.container_storage(data).unwrap(), expected);
    context.runtime.as_mut().unwrap().workspace_storage = Some("/mounted".into());
    assert_eq!(
        context.container_storage(data).unwrap(),
        std::path::Path::new("/mounted/addon-data/codex")
    );
    context.storage = "/host/workspaces/second/addon-data/opencode".into();
    assert_eq!(
        context.container_storage(data).unwrap(),
        std::path::Path::new("/mounted/addon-data/opencode")
    );
    context.runtime.as_mut().unwrap().workspace_storage = Some("relative".into());
    assert!(context.container_storage(data).is_err());
    context.storage = "/unscoped/state".into();
    assert!(context.container_storage(data).is_err());
}

#[test]
fn legacy_runtime_contexts_default_to_container_local_storage() {
    let runtime: Runtime = serde_json::from_value(serde_json::json!({
        "host_workspace":"/project", "container_id":"fixture",
        "workspace_folder":"/work", "remote_user":null
    }))
    .unwrap();
    assert!(runtime.workspace_storage.is_none());
    assert!(
        serde_json::to_value(runtime)
            .unwrap()
            .get("workspace_storage")
            .is_none()
    );
}
