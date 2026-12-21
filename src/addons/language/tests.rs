use super::*;
use focus_addon_sdk::language::Language;
use serde_json::json;
use std::{fs, os::unix::fs::PermissionsExt, thread};

const ADDON: &str = r#"#!/usr/bin/env python3
import json, sys
state = {}
def emit(method, params):
 print(json.dumps(dict(jsonrpc='2.0',method=method,params=params)),flush=True)
def lsp(message):
 emit('lsp.message',dict(generation=state['generation'],session=state['session'],message=dict(jsonrpc='2.0',**message)))
for line in sys.stdin:
 v=json.loads(line); p=v.get('params',{}); m=v.get('method')
 if m=='initialize': print(json.dumps(dict(jsonrpc='2.0',id=v['id'],result=dict(protocol=1,language=1))),flush=True)
 elif m=='lsp.start':
  state=p
  emit('lsp.started',dict(generation=p['generation'],session=p['session'],settings={}))
 elif m=='lsp.message':
  q=p['message']; method=q.get('method')
  if method=='initialize': lsp(dict(id=q['id'],result=dict(capabilities=dict(textDocumentSync=2,documentSymbolProvider=True,completionProvider={},documentFormattingProvider=True))))
  elif method=='textDocument/didOpen':
   d=q['params']['textDocument']
   lsp(dict(method='textDocument/publishDiagnostics',params=dict(uri=d['uri'],version=d['version'],diagnostics=[dict(range=dict(start=dict(line=0,character=0),end=dict(line=0,character=2)),severity=1,source='fixture',message='wrong type')])))
  elif method=='textDocument/documentSymbol': lsp(dict(id=q['id'],result=[]))
  elif method=='textDocument/completion': lsp(dict(id=q['id'],result=[dict(label='print')]))
  elif method=='textDocument/formatting': lsp(dict(id=q['id'],result=[dict(range=dict(start=dict(line=0,character=0),end=dict(line=0,character=2)),newText='print()')]))
 elif m=='lsp.stop': emit('lsp.stopped',p)
 elif m=='shutdown': break
"#;
fn fixture() -> (tempfile::TempDir, Addons, egui::Context, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("addons/fixture");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("program"), ADDON).unwrap();
    fs::set_permissions(directory.join("program"), fs::Permissions::from_mode(0o755)).unwrap();
    let storage = root.path().join("storage");
    fs::create_dir_all(&storage).unwrap();
    let path = root.path().join("file.py");
    fs::write(&path, "pr").unwrap();
    let mut host = Addons::default();
    host.sync(Some(root.path()), None);
    host.entries.push(Addon {
        binding: None,
        manifest: Manifest {
            id: "fixture".into(),
            name: "Fixture".into(),
            protocol: 1,
            executable: "program".into(),
            languages: vec![Language {
                id: "python".into(),
                extensions: vec!["py".into()],
            }],
            ..Default::default()
        },
        directory,
        storage,
        enabled: true,
        process: None,
        error: None,
        view: Default::default(),
        values: Default::default(),
        icon: None,
        working: false,
        incarnation: 0,
        surface: Default::default(),
        seed: Default::default(),
        status: String::new(),
    });
    let entry = &mut host.entries[0];
    entry.binding = Some(Arc::new(
        packages::Binding::legacy_fixture(&entry.directory, &entry.manifest).unwrap(),
    ));
    (root, host, egui::Context::default(), path)
}
fn wait(host: &mut Addons, ctx: &egui::Context, path: &Path, predicate: impl Fn(&Addons) -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        host.tick(ctx, false, false);
        host.update_language(
            path,
            "pr",
            2,
            vec![(path.into(), "pr", false)],
            &lsp::Config::default(),
            false,
            false,
            ctx,
        );
        if predicate(host) {
            return;
        }
        assert!(
            Instant::now() < until,
            "Language fixture timed out: {:?}",
            host.entries[0].error
        );
        thread::sleep(Duration::from_millis(5));
    }
}
#[test]
fn addon_bridge_routes_features_and_waits_for_cleanup_before_restart() {
    let (_root, mut host, ctx, path) = fixture();
    host.active = Some("unrelated".into());
    wait(&mut host, &ctx, &path, |h| {
        h.language.as_ref().is_some_and(|p| {
            p.output.symbol_status == lsp::SymbolStatus::Ready && !p.diagnostics.is_empty()
        })
    });
    assert_eq!(host.active.as_deref(), Some("unrelated"));
    let old_session = host.language.as_ref().unwrap().session;
    host.language.as_mut().unwrap().complete();
    host.flush_language();
    wait(&mut host, &ctx, &path, |h| {
        !h.language.as_ref().unwrap().completions.is_empty()
    });
    host.language.as_mut().unwrap().accept_completion(0);
    let edit = host.language.as_mut().unwrap().changes.pop_front().unwrap();
    assert_eq!(edit.after, "print");
    host.language.as_mut().unwrap().format(4, true);
    host.flush_language();
    wait(&mut host, &ctx, &path, |h| {
        !h.language.as_ref().unwrap().changes.is_empty()
    });
    assert_eq!(
        host.language
            .as_mut()
            .unwrap()
            .changes
            .pop_front()
            .unwrap()
            .after,
        "print()"
    );
    let output = host.update_language(
        &path,
        "pr",
        2,
        vec![(path.clone(), "pr", false)],
        &lsp::Config::default(),
        false,
        true,
        &ctx,
    );
    assert!(output.status.contains("Stopping"));
    assert!(host.language.is_none());
    assert!(host.language_retiring.is_some());
    wait(&mut host, &ctx, &path, |h| {
        h.language
            .as_ref()
            .is_some_and(|p| p.output.symbol_status == lsp::SymbolStatus::Ready)
    });
    assert!(host.language.as_ref().unwrap().session > old_session);
    let incarnation = host.entries[0].incarnation;
    let p = host.language.as_ref().unwrap();
    let message = Message::notification(
        "lsp.status",
        json!({"generation":p.generation,"session":p.session,"status":"obsolete","failed":true}),
    );
    host.language_event("fixture", incarnation + 1, message);
    assert_eq!(
        host.language.as_ref().unwrap().output.symbol_status,
        lsp::SymbolStatus::Ready
    );
    host.entries[0].enabled = false;
    host.poll_language();
    assert!(host.language.is_none());
    assert_eq!(fs::read_to_string(path).unwrap(), "pr");
}
#[test]
fn absent_or_disabled_addons_never_launch_a_fallback_server() {
    let (_root, mut host, ctx, path) = fixture();
    host.entries[0].enabled = false;
    let output = host.update_language(
        &path,
        "pr",
        2,
        vec![],
        &lsp::Config::default(),
        false,
        false,
        &ctx,
    );
    assert!(output.status.contains("Install"));
    assert!(host.entries[0].process.is_none());
    assert!(host.language.is_none());
    host.entries[0].enabled = true;
    let config = lsp::Config {
        enabled: false,
        ..Default::default()
    };
    let output = host.update_language(&path, "pr", 2, vec![], &config, false, false, &ctx);
    assert_eq!(output.status, "LSP disabled");
    assert!(host.entries[0].process.is_none());
}
