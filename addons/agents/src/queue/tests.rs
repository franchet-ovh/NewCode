use super::*;
use focus_addon_sdk::{AgentRecord, AssistantSession};
use serde_json::json;
use std::{cell::RefCell, sync::mpsc};

fn issue(key: &str) -> AgentRequest {
    AgentRequest {
        key: key.into(),
        assistant: "codex".into(),
        remote: "origin".into(),
        branch: String::new(),
        session: AssistantSession {
            selection: Default::default(),
            prompt: String::new(),
        },
        skill: String::new(),
        metadata: json!({}),
        retry: false,
    }
}

fn result(reply: ServiceReply) -> Receiver<ServiceReply> {
    let (sender, receiver) = mpsc::channel();
    sender.send(reply).unwrap();
    receiver
}

fn page(requests: Vec<AgentRequest>, next: Option<u16>) -> Receiver<ServiceReply> {
    result(ServiceReply::success(
        serde_json::to_string(&GithubQueuePage { requests, next }).unwrap(),
    ))
}

#[test]
fn fetches_all_pages_while_busy_then_drains_without_refetching() {
    let mut queue = Queue::default();
    let calls = RefCell::new(Vec::new());
    let host = |service| match service {
        Service::GithubQueue { cursor } => {
            calls.borrow_mut().push(format!("page {cursor}"));
            match cursor {
                0 => page(vec![issue("owner/repo#2")], Some(50)),
                50 => page(
                    vec![issue("owner/repo#1:plan"), issue("owner/repo#2")],
                    None,
                ),
                _ => panic!("Unexpected page"),
            }
        }
        Service::PrepareGithubIssue {
            request,
            recovery: None,
        } => {
            calls.borrow_mut().push(request.key.clone());
            result(ServiceReply::success(
                serde_json::to_string(&request).unwrap(),
            ))
        }
        _ => panic!("Unexpected service"),
    };
    let mut jobs = crate::jobs::Manager::default();
    let busy: AgentRecord = serde_json::from_value(json!({
        "id": "busy", "owner": "github", "status": "running", "message": "",
        "request": issue("owner/repo#9"), "workspace": "/work", "worktree": ""
    }))
    .unwrap();
    jobs.records.insert(busy.id.clone(), busy);
    assert!(queue.poll(host));
    assert!(queue.pending().is_empty());
    assert!(!queue.poll(host));
    assert_eq!(queue.pending().len(), 2);
    assert!(queue.candidate("github", host, &jobs).is_none());
    assert_eq!(*calls.borrow(), ["page 0", "page 50"]);

    jobs.records.clear();
    for key in ["owner/repo#2", "owner/repo#1:plan"] {
        assert!(queue.candidate("github", host, &jobs).is_none());
        assert_eq!(queue.candidate("github", host, &jobs).unwrap().key, key);
        queue.dispatched();
    }
    assert!(queue.pending().is_empty());
    assert_eq!(
        *calls.borrow(),
        ["page 0", "page 50", "owner/repo#2", "owner/repo#1:plan"]
    );
}

#[test]
fn incomplete_refresh_keeps_the_old_queue_visible_and_pauses_dispatch() {
    let mut queue = Queue::default();
    queue.poll(|_| page(vec![issue("old")], None));
    queue.refresh(false);
    queue.poll(|service| match service {
        Service::GithubQueue { cursor: 0 } => page(vec![issue("incomplete")], Some(1)),
        Service::GithubQueue { cursor: 1 } => {
            result(ServiceReply::error("github_queue", "Connection reset"))
        }
        _ => unreachable!(),
    });
    queue.poll(|_| unreachable!());
    assert_eq!(queue.pending().front().unwrap().key, "old");
    assert_eq!(queue.error.as_deref(), Some("Connection reset"));
    assert!(
        queue
            .candidate("github", |_| unreachable!(), &Default::default())
            .is_none()
    );
    queue.refresh(true);
    assert!(queue.pending().is_empty());
}
