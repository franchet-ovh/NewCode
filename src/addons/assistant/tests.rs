use super::*;
use focus_addon_sdk::{AssistantChoice, AssistantModel, AssistantSession};
use std::{fs, os::unix::fs::PermissionsExt, thread};

fn fixture() -> (tempfile::TempDir, Addons, egui::Context) {
    let root = tempfile::tempdir().unwrap();
    let mut host = Addons::default();
    host.context.workspace = Some(root.path().to_path_buf());
    host.context.generation = 1;
    host.generation.store(1, Ordering::SeqCst);
    for id in ["github", "codex"] {
        let directory = root.path().join("addons").join(id);
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("program"),
            r#"#!/usr/bin/env python3
import json, pathlib, sys
for line in sys.stdin:
    value = json.loads(line)
    method = value.get('method')
    def send(v):
        print(json.dumps(dict(jsonrpc='2.0', **v)), flush=True)
    if method == 'initialize':
        send(dict(id=value['id'], result=dict(protocol=1)))
    elif method == 'assistant.start':
        pathlib.Path('launch.json').write_text(json.dumps(value))
        send(dict(id=value['id'], result=dict(ok=True, code='', output='starting')))
    elif method == 'shutdown':
        break
    elif 'method' not in value:
        with open('replies.jsonl', 'a') as output:
            output.write(json.dumps(value) + '\n')
"#,
        )
        .unwrap();
        fs::set_permissions(directory.join("program"), fs::Permissions::from_mode(0o755)).unwrap();
        host.entries.push(Addon {
            binding: None,
            manifest: Manifest {
                id: id.into(),
                name: id.into(),
                category: if id == "github" {
                    "Source Control"
                } else {
                    "IA Harness"
                }
                .into(),
                executable: "program".into(),
                panel: if id == "github" {
                    focus_addon_sdk::Panel::Left
                } else {
                    focus_addon_sdk::Panel::Right
                },
                ..Default::default()
            },
            directory: directory.clone(),
            storage: directory.join("data"),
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
        let entry = host.entries.last_mut().unwrap();
        entry.binding = Some(Arc::new(
            packages::Binding::legacy_fixture(&entry.directory, &entry.manifest).unwrap(),
        ));
    }
    let ctx = egui::Context::default();
    host.activate("github".into(), &ctx);
    host.activate("codex".into(), &ctx);
    wait(&mut host, &ctx, |host| {
        host.entries
            .iter()
            .all(|a| a.process.as_ref().is_some_and(|p| p.ready))
    });
    let incarnation = host.entries[1].incarnation;
    let caps = AssistantCapabilities {
        ready: true,
        status: "Ready".into(),
        models: vec![AssistantModel {
            id: "model".into(),
            reasoning: vec!["high".into()],
            ..Default::default()
        }],
        modes: vec![AssistantChoice {
            id: "plan".into(),
            label: "Plan".into(),
        }],
        ..Default::default()
    };
    host.assistant_event(
        "codex".into(),
        incarnation,
        Message::notification(
            "assistant.capabilities",
            json!({"generation":1,"capabilities":caps}),
        ),
    );
    (root, host, ctx)
}
fn wait(host: &mut Addons, ctx: &egui::Context, mut predicate: impl FnMut(&Addons) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !predicate(host) {
        assert!(Instant::now() < deadline, "Addon fixture did not respond");
        host.tick(ctx, false, false);
        thread::sleep(Duration::from_millis(10));
    }
}
fn request(host: &Addons, id: u64) -> Task {
    let selection = host.installed_assistants()[0]
        .capabilities
        .as_ref()
        .unwrap()
        .preferred();
    Task {
        addon: "github".into(),
        process_generation: host.entries[0].incarnation,
        request: id,
        call: ServiceCall {
            generation: 1,
            service: Service::StartAssistant {
                addon: "codex".into(),
                session: AssistantSession {
                    selection,
                    prompt: "Issue #42".into(),
                },
            },
        },
    }
}
fn reply(root: &Path, id: u64) -> Option<ServiceReply> {
    fs::read_to_string(root.join("addons/github/replies.jsonl"))
        .ok()?
        .lines()
        .filter_map(|line| serde_json::from_str::<Message>(line).ok())
        .find(|m| m.id == Some(id))
        .and_then(|m| serde_json::from_value(m.result?).ok())
}
#[test]
fn host_routes_session_to_selected_addon_and_reveals_its_tab() {
    let (root, mut host, ctx) = fixture();
    host.assistant_service(request(&host, 42), &ctx);
    wait(&mut host, &ctx, |_| reply(root.path(), 42).is_some());
    assert!(reply(root.path(), 42).unwrap().ok);
    assert_eq!(host.assistants.reveal.as_deref(), Some("codex"));
    let launch: serde_json::Value =
        serde_json::from_slice(&fs::read(root.path().join("addons/codex/launch.json")).unwrap())
            .unwrap();
    assert_eq!(launch["params"]["session"]["selection"]["mode"], "plan");
    assert_eq!(
        launch["params"]["session"]["selection"]["reasoning"],
        "high"
    );
    assert_eq!(launch["params"]["session"]["prompt"], "Issue #42");
}
#[test]
fn stale_context_and_process_catalogs_cannot_replace_current_capabilities() {
    let (_root, mut host, _) = fixture();
    let incarnation = host.entries[1].incarnation;
    for (generation, process) in [(0, incarnation), (1, incarnation + 1)] {
        host.assistant_event(
            "codex".into(),
            process,
            Message::notification(
                "assistant.capabilities",
                json!({"generation":generation,"capabilities":AssistantCapabilities::default()}),
            ),
        );
    }
    assert!(
        host.installed_assistants()[0]
            .capabilities
            .as_ref()
            .unwrap()
            .ready
    );
}
#[test]
fn stale_launch_is_rejected_and_disabled_addons_receive_no_prompt() {
    let (root, mut host, ctx) = fixture();
    let mut stale = request(&host, 1);
    stale.call.generation = 0;
    host.spawn(stale, &ctx);
    host.entries[1].enabled = false;
    host.assistant_service(request(&host, 2), &ctx);
    wait(&mut host, &ctx, |_| {
        reply(root.path(), 1).is_some() && reply(root.path(), 2).is_some()
    });
    assert_eq!(reply(root.path(), 1).unwrap().code, "context");
    assert!(!reply(root.path(), 2).unwrap().ok);
    assert!(!root.path().join("addons/codex/launch.json").exists());
}
