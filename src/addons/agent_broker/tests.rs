use super::*;
fn addon(id: &str, category: &str, enabled: bool) -> Addon {
    Addon {
        binding: None,
        manifest: Manifest {
            id: id.into(),
            name: id.into(),
            category: category.into(),
            background_agents: true,
            agent_session_deletion: false,
            executable: "worker".into(),
            ..Default::default()
        },
        directory: "/installed".into(),
        storage: "/storage".into(),
        enabled,
        process: None,
        error: None,
        view: Default::default(),
        values: Default::default(),
        icon: None,
        working: false,
        incarnation: 2,
        surface: Default::default(),
        seed: Default::default(),
        status: String::new(),
    }
}
#[test]
fn only_explicit_background_preparation_survives_workspace_generations() {
    let mut task = Task {
        addon: "agents".into(),
        process_generation: 1,
        request: 1,
        call: ServiceCall {
            generation: 1,
            service: Service::AgentFetch {
                owner: "github".into(),
                workspace: "/original/workspace".into(),
                remote: "origin".into(),
                branch: "job".into(),
                job_id: None,
            },
        },
    };
    assert!(task.background());
    task.addon = "github".into();
    assert!(!task.background());
    task.addon = "agents".into();
    task.call.service = Service::OpenWorkspace {
        path: "/new".into(),
    };
    assert!(!task.background());
    task.call.service = Service::GithubQueue { cursor: 0 };
    assert!(!task.background());
    task.call.service = Service::AgentSession {
        assistant: "codex".into(),
        workspace: "/original/workspace".into(),
        job: "retained-job".into(),
        command: focus_addon_sdk::AgentSessionCommand::CheckRecovery {
            check: 1,
            session: Some("session-1".into()),
            cwd: "/original/workspace".into(),
            quota: true,
        },
    };
    assert!(!task.background());
}
#[test]
fn editor_routes_each_issue_queue_to_its_provider() {
    use std::{fs, os::unix::fs::PermissionsExt, thread};

    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().canonicalize().unwrap();
    assert!(
        std::process::Command::new("git")
            .arg("init")
            .arg("--quiet")
            .current_dir(&workspace)
            .status()
            .unwrap()
            .success()
    );
    let ctx = egui::Context::default();
    let mut host = Addons::default();
    host.sync(Some(&workspace), None);
    for id in ["agents", "github", "gitlab"] {
        let mut entry = addon(id, "Tools", true);
        entry.directory = workspace.join("addons").join(id);
        entry.storage = entry.directory.join("data");
        entry.incarnation = 0;
        fs::create_dir_all(&entry.directory).unwrap();
        let script = entry.directory.join("worker");
        fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, pathlib, sys
provider = pathlib.Path.cwd().name
for line in sys.stdin:
    value = json.loads(line)
    method = value.get('method')
    def send(result):
        print(json.dumps(dict(jsonrpc='2.0', id=value['id'], result=result)), flush=True)
    if method == 'initialize':
        send(dict(protocol=1))
    elif method == provider + '.agents':
        send(dict(ok=True, code='', output=provider))
    elif method == 'shutdown':
        break
    elif method is None:
        with pathlib.Path('replies').open('a') as file:
            print(json.dumps(value), file=file)
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        entry.binding = Some(Arc::new(
            packages::Binding::legacy_fixture(&entry.directory, &entry.manifest).unwrap(),
        ));
        host.entries.push(entry);
    }
    host.activate("agents".into(), &ctx);
    for (request, (provider, service)) in [
        ("github", Service::GithubQueue { cursor: 0 }),
        ("gitlab", Service::GitlabQueue { cursor: 0 }),
    ]
    .into_iter()
    .enumerate()
    {
        let request = 300 + request as u64;
        host.spawn(
            Task {
                addon: "agents".into(),
                process_generation: host.entries[0].incarnation,
                request,
                call: ServiceCall {
                    generation: host.context.generation,
                    service,
                },
            },
            &ctx,
        );
        let replies = workspace.join("addons/agents/replies");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            host.tick(&ctx, false, false);
            let file = fs::read_to_string(&replies).unwrap_or_default();
            if let Some(reply) = file
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find(|reply| reply["id"].as_u64() == Some(request))
            {
                assert_eq!(reply["result"]["output"], provider, "{reply}");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Missing queue response from {provider}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn background_session_keeps_its_harness_across_workspace_switches() {
    use focus_addon_sdk::{AgentSessionCommand, Execution};
    use std::{fs, os::unix::fs::PermissionsExt, thread};

    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().canonicalize().unwrap();
    let ctx = egui::Context::default();
    let mut host = Addons::default();
    host.sync(Some(&workspace), None);
    for id in ["agents", "opencode"] {
        let category = if id == "agents" {
            "IA Tools"
        } else {
            "IA Harness"
        };
        let mut entry = addon(id, category, true);
        entry.directory = workspace.join("addons").join(id);
        entry.storage = entry.directory.join("data");
        entry.manifest.execution = if id == "agents" {
            Execution::Host
        } else {
            Execution::Workspace
        };
        entry.manifest.panel = focus_addon_sdk::Panel::Left;
        entry.incarnation = 0;
        fs::create_dir_all(&entry.directory).unwrap();
        let script = entry.directory.join("worker");
        fs::write(&script, r#"#!/usr/bin/env python3
import json, pathlib, sys
for line in sys.stdin:
    value = json.loads(line)
    method = value.get('method')
    if method == 'initialize':
        print(json.dumps(dict(jsonrpc='2.0', id=0, result=dict(protocol=1))), flush=True)
    elif method == 'assistant.agent':
        print(json.dumps(dict(jsonrpc='2.0', id=value['id'], result=dict(ok=True, code='', output='{"events":[],"finished":null}'))), flush=True)
    elif method == 'shutdown':
        break
    elif method is None:
        with pathlib.Path('replies').open('a') as file:
            print(json.dumps(value), file=file)
"#).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        entry.binding = Some(Arc::new(
            packages::Binding::legacy_fixture(&entry.directory, &entry.manifest).unwrap(),
        ));
        host.entries.push(entry);
        host.activate(id.into(), &ctx);
    }

    let source = host.entries[0].incarnation;
    let target = host.entries[1].incarnation;
    let generation = host.context.generation;
    let request = |command, request| Task {
        addon: "agents".into(),
        process_generation: source,
        request,
        call: ServiceCall {
            generation,
            service: Service::AgentSession {
                assistant: "opencode".into(),
                workspace: workspace.clone(),
                job: "shared-job".into(),
                command,
            },
        },
    };
    let wait_for_reply = |host: &mut Addons, expected| {
        let replies = workspace.join("addons/agents/replies");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            host.tick(&ctx, false, false);
            let file = fs::read_to_string(&replies).unwrap_or_default();
            if let Some(reply) = file
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find(|reply| reply["id"].as_u64() == Some(expected))
            {
                assert_eq!(reply["result"]["ok"], true, "{reply}");
                break;
            }
            assert!(Instant::now() < deadline, "Missing reply {expected}");
            thread::sleep(Duration::from_millis(10));
        }
    };
    host.spawn(request(AgentSessionCommand::Reserve, 20), &ctx);
    wait_for_reply(&mut host, 20);

    host.retain_background_processes();
    host.sync(Some(&workspace.join("other-workspace")), None);
    assert_eq!(host.entries[0].incarnation, source);
    assert!(host.entries[1].process.is_none());
    assert!(host.agent_broker.parked.contains_key(&target));
    host.spawn(request(AgentSessionCommand::Poll, 21), &ctx);
    wait_for_reply(&mut host, 21);

    host.sync(Some(&workspace), None);
    host.activate("opencode".into(), &ctx);
    assert_eq!(host.entries[1].incarnation, target);
    assert!(!host.agent_broker.parked.contains_key(&target));
    host.spawn(request(AgentSessionCommand::Release, 22), &ctx);
    wait_for_reply(&mut host, 22);
    assert!(!host.agent_broker.has_sessions(target));
    assert!(host.entries[1].process.is_some());
}

#[test]
fn discovery_uses_category_and_preserves_disabled_harnesses_and_selection() {
    let mut host = Addons::default();
    let mut agents = addon("agents", "IA Tools", true);
    agents.seed = serde_json::json!({"harness":"custom-harness"});
    host.entries = vec![
        agents,
        addon("custom-harness", "IA Harness", false),
        addon("other", "Other", true),
    ];
    let env = host.agent_environment().unwrap();
    assert_eq!(env.selected, "custom-harness");
    assert_eq!(env.harnesses.len(), 1);
    assert!(!env.harnesses[0].enabled);
    assert_eq!(
        env.harnesses[0].executable,
        PathBuf::from("/installed/worker")
    );
    assert!(!env.sources.iter().any(|m| m.id == "custom-harness"));
}
#[test]
fn replies_from_old_processes_are_ignored_and_stale_workspaces_cannot_publish() {
    let mut host = Addons::default();
    host.context.generation = 8;
    let task = Task {
        addon: "github".into(),
        process_generation: 1,
        request: 42,
        call: ServiceCall {
            generation: 7,
            service: Service::AgentGit {
                id: "job".into(),
                operation: focus_addon_sdk::GitOperation::Commit {
                    message: "publish".into(),
                },
            },
        },
    };
    host.agent_broker.pending.insert(
        1,
        Pending {
            task,
            incarnation: 2,
            started: Instant::now(),
        },
    );
    let reply = Message::response(1, ServiceReply::success("invalid publication scope"));
    let ctx = egui::Context::default();
    assert!(!host.agent_event("agents", 1, &reply, &ctx));
    assert_eq!(host.agent_broker.pending.len(), 1);
    assert!(host.agent_event("agents", 2, &reply, &ctx));
    assert!(host.agent_broker.pending.is_empty());
    assert!(host.host_tasks.is_empty());
}
