use super::*;
#[test]
fn unicode_edits_are_atomic_and_reject_overlap() {
    let edits = json!([{"range":{"start":{"line":0,"character":2},"end":{"line":0,"character":3}},"newText":"ok"}]);
    assert_eq!(apply_edits("🦀x", &edits).unwrap(), "🦀ok");
    assert!(apply_edits("🦀x", &json!([edits[0], edits[0]])).is_err());
    assert!(apply_edits("🦀x",&json!([{"range":{"start":{"line":0,"character":1},"end":{"line":0,"character":2}},"newText":"bad"}])).is_err());
}
#[test]
fn completion_applies_additional_imports_and_positions_caret() {
    let items = json!([{"label":"print","textEdit":{"range":{"start":{"line":1,"character":0},"end":{"line":1,"character":2}},"newText":"print"},"additionalTextEdits":[{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":0}},"newText":"import os\n"}]}]);
    let result = completion_items(&items, "# hi\npr", 7);
    assert_eq!(result.len(), 1);
    assert_eq!(
        apply_edits("# hi\npr", &result[0].edits).unwrap(),
        "import os\n# hi\nprint"
    );
    assert_eq!(result[0].cursor, 20);
}
fn new_provider(runtime: Option<focus_addon_sdk::Runtime>) -> Provider {
    Provider::new(
        "fixture".into(),
        4,
        Start {
            generation: 7,
            session: 9,
            language: "python".into(),
            context: Context {
                generation: 7,
                workspace: Some("/workspace".into()),
                runtime,
                ..Default::default()
            },
            command: None,
            args: vec![],
        },
    )
}
fn provider() -> Provider {
    provider_with_symbol_capability(json!(true))
}
fn provider_with_symbol_capability(capability: Value) -> Provider {
    let mut p = new_provider(None);
    p.update(
        Path::new("/workspace/a.py"),
        2,
        vec![
            ("/workspace/a.py".into(), "pr".into(), false),
            ("/workspace/b.py".into(), "unsaved = 1".into(), true),
        ],
    );
    p.event(Message::notification(
        "lsp.started",
        json!({"generation":7,"session":9,"settings":{}}),
    ));
    p.receive(json!({"jsonrpc":"2.0","id":1,"result":{"capabilities":{"positionEncoding":"utf-16","textDocumentSync":{"change":2,"save":true},"completionProvider":{},"documentFormattingProvider":true,"documentSymbolProvider":capability}}}));
    p.tick();
    p
}
fn wire(p: &mut Provider) -> Vec<Value> {
    std::mem::take(&mut p.outgoing)
        .into_iter()
        .filter(|m| m.method.as_deref() == Some("lsp.message"))
        .map(|m| m.params.unwrap()["message"].clone())
        .collect()
}
fn response(p: &mut Provider, method: &str, result: Value) {
    let messages = wire(p);
    let id = messages
        .iter()
        .rev()
        .find(|m| m["method"] == method)
        .unwrap()["id"]
        .clone();
    p.receive(json!({"jsonrpc":"2.0","id":id,"result":result}));
}
#[test]
fn navigation_flushes_unsaved_buffers_and_maps_container_locations() {
    let mut p = new_provider(Some(focus_addon_sdk::Runtime {
        host_workspace: "/workspace".into(),
        container_id: "fixture".into(),
        workspace_folder: "/container/project".into(),
        remote_user: None,
    }));
    p.event(Message::notification(
        "lsp.started",
        json!({"generation":7,"session":9,"settings":{}}),
    ));
    let initialize = wire(&mut p).pop().unwrap();
    assert_eq!(
        initialize["params"]["workspaceFolders"][0]["uri"],
        "file:///container/project/"
    );
    p.receive(json!({"id":initialize["id"],"result":{"capabilities":{
        "textDocumentSync":1, "definitionProvider":true,
        "referencesProvider":{}, "typeDefinitionProvider":{}
    }}}));
    let source = Path::new("/workspace/a.py");
    let documents = |source_text, target_text| {
        vec![
            (source.to_path_buf(), source_text, true),
            ("/workspace/b.py".into(), target_text, true),
        ]
    };
    p.update(
        source,
        0,
        documents("from b import make", "def make(): pass"),
    );
    p.tick();
    wire(&mut p);
    p.update(
        source,
        3,
        documents("🦀 make()", "def make(): return Greeter()"),
    );
    p.navigate(NavigationAction::Definition).unwrap();
    let wire_messages = wire(&mut p);
    let request = wire_messages.last().unwrap();
    assert_eq!(request["method"], "textDocument/definition");
    assert_eq!(
        request["params"]["textDocument"]["uri"],
        "file:///container/project/a.py"
    );
    assert_eq!(request["params"]["position"]["character"], 4);
    let changes = &wire_messages[..wire_messages.len() - 1];
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[0]["method"], "textDocument/didChange");
    assert_eq!(
        changes[0]["params"]["contentChanges"][0]["text"],
        "🦀 make()"
    );
    assert_eq!(
        changes[1]["params"]["contentChanges"][0]["text"],
        "def make(): return Greeter()"
    );
    let position = json!({"line":3,"character":4});
    let link = json!({
        "targetUri":"file:///container/project/b.py",
        "targetRange":{"start":{"line":3,"character":0}},
        "targetSelectionRange":{"start":position}
    });
    p.receive(json!({"id":request["id"],"result":[link, link, {
        "uri":"file:///outside/project/b.py","range":{"start":position}
    }]}));
    let result = p.navigation.take().unwrap().locations.unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].path, Path::new("/workspace/b.py"));
    assert_eq!(result[0].position.character, 4);

    p.navigate(NavigationAction::References).unwrap();
    let references = wire(&mut p).pop().unwrap();
    assert_eq!(references["method"], "textDocument/references");
    assert_eq!(references["params"]["context"]["includeDeclaration"], false);
    p.update(
        source,
        3,
        documents("🦀 make()", "def make(): return object()"),
    );
    p.receive(json!({"id":references["id"],"result":[link]}));
    assert!(p.navigation.is_none());

    p.navigate(NavigationAction::TypeDefinition).unwrap();
    response(
        &mut p,
        "textDocument/typeDefinition",
        json!({
            "uri":"file:///container/project/a.py","range":{"start":position}
        }),
    );
    assert_eq!(
        p.navigation.take().unwrap().locations.unwrap()[0].path,
        source
    );
    p.capabilities["typeDefinitionProvider"] = json!(false);
    assert!(p.navigate(NavigationAction::TypeDefinition).is_err());
    assert!(wire(&mut p).is_empty());
}

#[test]
fn server_status_distinguishes_startup_ready_without_diagnostics_and_failure() {
    let mut p = new_provider(None);
    p.update(
        Path::new("/workspace/a.py"),
        0,
        vec![("/workspace/a.py".into(), "pr", false)],
    );
    p.activity -= Duration::from_secs(120);
    assert_eq!(p.output.server, ServerState::Starting);
    assert!(!p.idle());
    p.event(Message::notification(
        "lsp.started",
        json!({"generation":7,"session":9,"settings":{}}),
    ));
    p.receive(json!({"id":1,"result":{"capabilities":{"textDocumentSync":1}}}));
    assert_eq!(p.output.server, ServerState::Ready);
    assert!(!p.idle());
    assert!(p.active_diagnostics("pr").is_empty());
    p.event(Message::notification(
        "lsp.status",
        json!({"generation":7,"session":9,"failed":true,"status":"Cannot use Python interpreter python3"}),
    ));
    assert_eq!(p.output.server, ServerState::Failed);
    assert!(p.output.status.contains("python3"));
    p.activity -= Duration::from_secs(120);
    assert!(!p.idle());
    assert!(p.navigate(NavigationAction::Definition).is_err());
}
#[test]
fn open_buffers_sync_incrementally_and_saves_do_not_poll() {
    let mut p = provider();
    let initial = wire(&mut p);
    assert_eq!(
        initial
            .iter()
            .filter(|m| m["method"] == "textDocument/didOpen")
            .count(),
        2
    );
    assert!(
        initial
            .iter()
            .any(|m| m["params"]["textDocument"]["text"] == "unsaved = 1")
    );
    p.update(
        Path::new("/workspace/a.py"),
        3,
        vec![
            ("/workspace/a.py".into(), "pri".into(), true),
            ("/workspace/b.py".into(), "unsaved = 1".into(), true),
        ],
    );
    p.complete();
    let changed = wire(&mut p);
    let change = changed
        .iter()
        .find(|m| m["method"] == "textDocument/didChange")
        .unwrap();
    assert_eq!(change["params"]["contentChanges"][0]["text"], "i");
    assert!(change["params"]["contentChanges"][0]["range"].is_object());
    p.saved(Path::new("/workspace/a.py"));
    p.tick();
    assert!(
        wire(&mut p)
            .iter()
            .any(|m| m["method"] == "textDocument/didSave")
    );
    p.tick();
    assert!(wire(&mut p).is_empty());
}
#[test]
fn late_completion_cannot_edit_a_new_snapshot_or_closed_document() {
    let mut p = provider();
    wire(&mut p);
    p.complete();
    let id = wire(&mut p)
        .iter()
        .find(|m| m["method"] == "textDocument/completion")
        .unwrap()["id"]
        .clone();
    p.update(
        Path::new("/workspace/a.py"),
        2,
        vec![("/workspace/a.py".into(), "xx".into(), true)],
    );
    p.receive(json!({"jsonrpc":"2.0","id":id,"result":[{"label":"print"}]}));
    assert!(p.completions.is_empty());
    p.complete();
    p.update(
        Path::new("/workspace/b.py"),
        0,
        vec![("/workspace/b.py".into(), "".into(), false)],
    );
    assert!(
        p.pending
            .values()
            .all(|q| q.uri != "file:///workspace/a.py")
    );
}
#[test]
fn diagnostics_replace_clear_and_reject_obsolete_generations() {
    let mut p = provider();
    let diagnostic = json!({"uri":"file:///workspace/a.py","version":1,"diagnostics":[{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":2}},"severity":1,"source":"mypy","message":"wrong type"}]});
    p.diagnose(&diagnostic);
    assert_eq!(
        p.diagnostics[Path::new("/workspace/a.py")][0].offsets,
        Some((0, 2))
    );
    p.event(Message::notification("lsp.message",json!({"generation":6,"session":9,"message":{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":"file:///workspace/a.py","diagnostics":[]}}})));
    assert_eq!(p.diagnostics[Path::new("/workspace/a.py")].len(), 1);
    p.update(
        Path::new("/workspace/a.py"),
        3,
        vec![("/workspace/a.py".into(), "pri".into(), true)],
    );
    assert!(!p.diagnostics.contains_key(Path::new("/workspace/a.py")));
    p.diagnose(&diagnostic);
    assert!(!p.diagnostics.contains_key(Path::new("/workspace/a.py")));
    p.complete();
    let mut current = diagnostic.clone();
    current["version"] = json!(p.output.version);
    p.diagnose(&current);
    assert_eq!(p.diagnostics[Path::new("/workspace/a.py")].len(), 1);
    current.as_object_mut().unwrap().remove("version");
    current["diagnostics"][0]["message"] = json!("unsaved lint");
    p.diagnose(&current);
    assert_eq!(p.active_diagnostics("pri")[0].offsets, Some((0, 2)));
    assert_eq!(p.active_diagnostics("pri")[0].message, "unsaved lint");
    p.diagnose(&json!({"uri":"file:///workspace/a.py","diagnostics":[]}));
    assert!(!p.diagnostics.contains_key(Path::new("/workspace/a.py")));
}
#[test]
fn formatting_is_versioned_and_never_writes_to_disk() {
    let mut p = provider();
    wire(&mut p);
    p.format(4, true);
    response(
        &mut p,
        "textDocument/formatting",
        json!([{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":2}},"newText":"print()"}]),
    );
    let edit = p.changes.pop_front().unwrap();
    assert_eq!(&*edit.before, "pr");
    assert_eq!(edit.after, "print()");
    p.format(4, true);
    let id = wire(&mut p)
        .iter()
        .find(|m| m["method"] == "textDocument/formatting")
        .unwrap()["id"]
        .clone();
    p.update(
        Path::new("/workspace/a.py"),
        3,
        vec![("/workspace/a.py".into(), "new".into(), true)],
    );
    p.receive(json!({"jsonrpc":"2.0","id":id,"result":[]}));
    assert!(p.changes.is_empty());
}
#[test]
fn formatting_uses_effective_indentation_options() {
    let mut p = provider();
    wire(&mut p);
    p.format(6, false);
    let messages = wire(&mut p);
    let request = messages
        .iter()
        .find(|m| m["method"] == "textDocument/formatting")
        .unwrap();
    assert_eq!(
        request["params"]["options"],
        json!({"tabSize":6,"insertSpaces":false})
    );
}
#[test]
fn idle_activity_and_symbol_switching_follow_user_events() {
    let mut p = provider();
    p.activity = Instant::now() - Duration::from_secs(121);
    p.update(
        Path::new("/workspace/a.py"),
        2,
        vec![
            ("/workspace/a.py".into(), "pr".into(), false),
            ("/workspace/b.py".into(), "unsaved = 1".into(), true),
        ],
    );
    assert!(p.idle());
    p.activate();
    assert!(!p.idle());
    p.update(
        Path::new("/workspace/b.py"),
        0,
        vec![
            ("/workspace/a.py".into(), "pr".into(), false),
            ("/workspace/b.py".into(), "unsaved = 1".into(), true),
        ],
    );
    p.tick();
    wire(&mut p);
    p.update(
        Path::new("/workspace/a.py"),
        2,
        vec![
            ("/workspace/a.py".into(), "pr".into(), false),
            ("/workspace/b.py".into(), "unsaved = 1".into(), true),
        ],
    );
    p.tick();
    assert!(
        wire(&mut p)
            .iter()
            .any(|m| m["method"] == "textDocument/documentSymbol"
                && m["params"]["textDocument"]["uri"] == "file:///workspace/a.py")
    );
}

#[test]
fn outline_refreshes_unsaved_content_and_ignores_obsolete_replies() {
    let mut p = provider_with_symbol_capability(json!({}));
    let path = Path::new("/workspace/a.py");
    let other = Path::new("/workspace/b.py");
    let update = |p: &mut Provider, active: &Path, text: &str| {
        p.update(
            active,
            0,
            vec![
                (path.into(), text, true),
                (other.into(), "unsaved = 1", true),
            ],
        );
        p.tick();
    };
    let result = |name| {
        let range = json!({"start":{"line":0,"character":0},"end":{"line":0,"character":1}});
        json!([{"name":name,"kind":13,"range":range,"selectionRange":range}])
    };
    let revision = p.pending_symbol_request().unwrap();
    wire(&mut p);
    update(&mut p, other, "pr");
    let other_request = p.pending_symbol_request().unwrap();
    update(&mut p, path, "pr");
    let current = p.pending_symbol_request().unwrap();
    for (generation, session, id) in [
        (7, 9, revision),
        (7, 9, other_request),
        (6, 9, current),
        (7, 8, current),
    ] {
        p.event(Message::notification(
            "lsp.message",
            json!({"generation":generation,"session":session,"message":{"id":id,"result":result("stale")}}),
        ));
        assert_eq!(p.output.symbol_status, SymbolStatus::Loading);
    }

    wire(&mut p);
    update(&mut p, path, "after = 2");
    let messages = wire(&mut p);
    assert!(
        messages
            .iter()
            .any(|m| m["method"] == "$/cancelRequest" && m["params"]["id"] == current)
    );
    assert!(p.pending_symbol_request().is_none());
    p.receive(json!({"id":current,"result":result("before")}));
    assert!(p.output.symbols.is_empty());

    p.documents.get_mut(&p.active).unwrap().changed = Instant::now() - Duration::from_secs(1);
    p.tick();
    let messages = wire(&mut p);
    let change = messages
        .iter()
        .position(|m| m["method"] == "textDocument/didChange")
        .unwrap();
    let symbols = messages
        .iter()
        .position(|m| m["method"] == "textDocument/documentSymbol")
        .unwrap();
    assert!(change < symbols);
    assert_eq!(
        messages[change]["params"]["contentChanges"][0]["text"],
        "after = 2"
    );
    p.receive(json!({"id":messages[symbols]["id"],"result":result("after")}));
    assert_eq!(
        p.outline(path, "after = 2").unwrap().symbols[0].name,
        "after"
    );
    assert!(p.outline(path, "newer = 1").is_none());
    assert!(p.outline(other, "unsaved = 1").is_none());

    update(&mut p, other, "after = 2");
    response(&mut p, "textDocument/documentSymbol", Value::Null);
    assert_eq!(p.output.symbol_status, SymbolStatus::Ready);
    assert!(p.output.symbols.is_empty());
}

#[test]
fn outline_is_unavailable_without_symbol_capability() {
    let mut p = provider_with_symbol_capability(json!(false));
    assert_eq!(p.output.symbol_status, SymbolStatus::Unsupported);
    assert!(p.pending_symbol_request().is_none());
    assert!(
        !wire(&mut p)
            .iter()
            .any(|m| m["method"] == "textDocument/documentSymbol")
    );
}
#[test]
fn container_uris_never_leak_host_paths_or_escape_the_mount() {
    let mut p = provider();
    p.context.runtime = Some(focus_addon_sdk::Runtime {
        host_workspace: "/workspace".into(),
        container_id: "test".into(),
        workspace_folder: "/code".into(),
        remote_user: None,
    });
    assert_eq!(
        p.uri(Path::new("/workspace/a.py")).unwrap(),
        "file:///code/a.py"
    );
    assert_eq!(
        p.path("file:///code/a.py").unwrap(),
        Path::new("/workspace/a.py")
    );
    assert!(p.path("file:///code/../etc/passwd").is_none());
    assert!(p.uri(Path::new("/outside/a.py")).is_none());
}
#[test]
fn idle_deadlines_do_not_request_continuous_repaints_and_failures_stop_once() {
    let mut p = provider();
    response(&mut p, "textDocument/documentSymbol", json!([]));
    assert!(p.next_wake() > Duration::from_secs(10));
    p.update(
        Path::new("/workspace/a.py"),
        3,
        vec![("/workspace/a.py".into(), "pri".into(), true)],
    );
    assert!(p.next_wake() <= Duration::from_millis(500));
    p.fail("server failed");
    p.fail("server still failed");
    assert_eq!(
        p.outgoing
            .iter()
            .filter(|m| m.method.as_deref() == Some("lsp.stop"))
            .count(),
        1
    );
    assert!(p.diagnostics.is_empty());
}
#[test]
fn provider_owns_namespaces_and_initialization_options_for_any_language() {
    let mut p = provider();
    wire(&mut p);
    p.language = "another-language".into();
    p.event(Message::notification("lsp.started",json!({"generation":7,"session":9,"settings":{"another":{"answer":42}},"initialization_options":{"startup":"custom"}})));
    let messages = wire(&mut p);
    let initialize = messages
        .iter()
        .find(|m| m["method"] == "initialize")
        .unwrap();
    assert_eq!(
        initialize["params"]["initializationOptions"],
        json!({"startup":"custom"})
    );
    p.receive(json!({"jsonrpc":"2.0","id":77,"method":"workspace/configuration","params":{"items":[{"section":"another.answer"},{"section":"another"},{"section":"missing"}]}}));
    let messages = wire(&mut p);
    assert_eq!(messages[0]["result"], json!([42,{"answer":42},null]));
}
