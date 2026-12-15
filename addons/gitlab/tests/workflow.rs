use focus_addon_sdk::{
    Action, Context, GitOperation, GithubQueuePage, Message, PROTOCOL_VERSION, Service,
    ServiceCall, ServiceReply, read_message, write_message,
};
use serde_json::{Value, json};
use std::{
    io::BufReader,
    path::PathBuf,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

const ORIGIN: &str = "https://gitlab.example.test:8443";
const PROJECT: &str = "/projects/group%2Fsubgroup%2Fproject";
const IID: u64 = 7;

struct Fixture {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    storage: PathBuf,
    branch: String,
    pushed: bool,
    mr: bool,
    fork: bool,
    pipeline: &'static str,
    writes: Vec<(String, String, Value)>,
    jobs: Vec<Value>,
    labels: Vec<String>,
    notes: Vec<Value>,
    repairs: Vec<Value>,
}

impl Fixture {
    fn new() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_focus-addon-gitlab"))
            .env("FOCUS_GITLAB_ORIGIN", ORIGIN)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let storage = std::env::temp_dir().join(format!("focus-gitlab-fixture-{}", child.id()));
        let mut fixture = Self {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
            storage: storage.clone(),
            branch: "main".into(),
            pushed: false,
            mr: false,
            fork: false,
            pipeline: "success",
            writes: Vec::new(),
            jobs: Vec::new(),
            labels: vec!["ai:ready".into()],
            notes: Vec::new(),
            repairs: Vec::new(),
        };
        let context = Context {
            generation: 1,
            workspace: Some(storage.clone()),
            storage,
            ..Default::default()
        };
        fixture.send(Message::request(
            101,
            "initialize",
            json!({"protocol":PROTOCOL_VERSION,"context":context}),
        ));
        let view = fixture.view();
        assert_eq!(view["title"], "GitLab");
        assert!(view.to_string().contains("Update the documentation"));
        fixture
    }

    fn send(&mut self, message: Message) {
        write_message(&mut self.input, &message).unwrap();
    }

    fn next(&mut self) -> Message {
        loop {
            let message = read_message(&mut self.output)
                .unwrap()
                .expect("GitLab process stopped");
            if message.method.as_deref() != Some("host.call") {
                return message;
            }
            let call: ServiceCall = serde_json::from_value(message.params.unwrap()).unwrap();
            assert_eq!(call.generation, 1);
            let result = self.service(call.service);
            self.send(Message::response(message.id.unwrap(), result));
        }
    }

    fn view(&mut self) -> Value {
        loop {
            let message = self.next();
            if message.method.as_deref() == Some("view.update") {
                let view = message.params.unwrap();
                if view["busy"] != true {
                    return view;
                }
            }
        }
    }

    fn action(&mut self, id: &str, values: Value) -> Value {
        self.send(Message::notification(
            "action",
            Action {
                generation: 1,
                id: id.into(),
                values: serde_json::from_value(values).unwrap(),
            },
        ));
        self.view()
    }

    fn queue_call(&mut self, service: Service) -> ServiceReply {
        self.queue_call_at(1, service)
    }

    fn queue_call_at(&mut self, generation: u64, service: Service) -> ServiceReply {
        self.send(Message::request(
            102,
            "gitlab.agents",
            ServiceCall {
                generation,
                service,
            },
        ));
        loop {
            let message = self.next();
            if message.method.is_none() && message.id == Some(102) {
                self.view(); // Consume the view following the queue response.
                return serde_json::from_value(message.result.unwrap()).unwrap();
            }
        }
    }

    fn service(&mut self, service: Service) -> ServiceReply {
        match service {
            Service::Git {
                operation: GitOperation::Read { args },
            } => {
                match args
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .as_slice()
                {
                    ["remote"] => ServiceReply::success("origin"),
                    ["remote", "get-url", ..] => {
                        ServiceReply::success(format!("{ORIGIN}/group/subgroup/project.git"))
                    }
                    ["rev-parse", "--abbrev-ref", "HEAD"] => ServiceReply::success(&self.branch),
                    ["log", ..] => ServiceReply::success("Update the documentation"),
                    ["check-ref-format", ..] => ServiceReply::success(""),
                    _ => panic!("Unexpected Git read {args:?}"),
                }
            }
            Service::Git {
                operation: GitOperation::Fetch { .. },
            } => ServiceReply::success(""),
            Service::Git {
                operation: GitOperation::Checkout { branch, .. },
            } => {
                self.branch = branch;
                ServiceReply::success("")
            }
            Service::Git {
                operation: GitOperation::Push { branch, .. },
            } => {
                assert_eq!(branch, self.branch);
                self.pushed = true;
                ServiceReply::success("")
            }
            Service::Agents => ServiceReply::success(json!(self.jobs).to_string()),
            Service::AgentUpdate { id, status, pr_url, .. } => {
                let job = self.jobs.iter_mut().find(|job| job["id"] == id).unwrap();
                job["status"] = json!(status);
                job["pr_url"] = json!(pr_url);
                ServiceReply::success("")
            }
            Service::StartAgent { request } => {
                let request = json!(request);
                self.repairs.push(request.clone());
                ServiceReply::success(json!({
                    "id":"repair-job","owner":"gitlab","workspace":self.storage,"worktree":self.storage,
                    "request":request,"status":"preparing","message":""
                }).to_string())
            }
            Service::AgentHarness => ServiceReply::success("codex"),
            Service::Assistants => ServiceReply::success(
                json!([{
                    "id":"codex","name":"Codex","enabled":true,"capabilities":{
                        "ready":true,"status":"Ready","models":[{"id":"fixture","label":"Fixture","reasoning":[]}],
                        "modes":[{"id":"default","label":"Default"},{"id":"plan","label":"Plan"}],
                        "default_model":"fixture","default_mode":"default"
                    }
                }])
                .to_string(),
            ),
            Service::Http {
                method,
                url,
                body,
                credential,
            } => {
                assert!(credential);
                let path = url
                    .strip_prefix(&format!("{ORIGIN}/api/v4{PROJECT}"))
                    .expect(&url);
                let (route, query) = path.split_once('?').unwrap_or((path, ""));
                let body = body.unwrap_or_default();
                if method != "GET" {
                    self.writes
                        .push((method.clone(), route.into(), body.clone()));
                }
                let issue = json!({"id":990,"iid":IID,"state":"opened","title":"Update the documentation",
                    "description":"Write the missing example","labels":self.labels,"web_url":format!("{ORIGIN}/group/subgroup/project/-/issues/{IID}")});
                let mr = json!({"id":503,"iid":IID,"state":"opened","title":"Update the documentation","description":"Closes #7",
                    "source_branch":self.branch,"target_branch":"main","sha":"abc123",
                    "source_project_id":if self.fork {22} else {21},"target_project_id":21,
                    "web_url": format!("{ORIGIN}/group/subgroup/project/-/merge_requests/{IID}"),
                    "detailed_merge_status":if self.pipeline == "failed" { "ci_must_pass" } else { "mergeable" },
                    "head_pipeline":{"id":100,"status":self.pipeline,"sha":"abc123"}});
                let value = match (method.as_str(), route) {
                    ("GET", "") => {
                        json!({"id":21,"default_branch":"main","merge_trains_enabled":true})
                    }
                    ("GET", "/issues") => {
                        assert!(query.contains("state=opened"));
                        assert!(query.contains("scope=all"));
                        if query.contains("ai%3Avalidated") && !self.labels.iter().any(|label| label == "ai:validated") {
                            json!([])
                        } else {
                            json!([issue])
                        }
                    }
                    ("GET", "/issues/7") => issue,
                    ("GET", label) if label.starts_with("/labels/") => json!({"id":3}),
                    ("GET", "/issues/7/notes") => json!(self.notes),
                    ("POST", "/issues/7/notes") => {
                        let note = json!({"id":700, "body":body["body"],"system":false,"author":{"id":12}});
                        self.notes.push(note.clone());
                        note
                    }
                    ("PUT", "/issues/7") => {
                        let added = body["add_labels"].as_str().unwrap();
                        self.labels.extend(added.split(',').map(str::to_owned));
                        issue
                    }
                    ("GET", "/issues/7/resource_label_events") => json!([
                        {"id":401,"action":"add","label":{"name":"ai:ready"},"user":{"id":17}}
                    ]),
                    ("GET", "/repository/branches/main") => json!({"commit":{"id":"bcd456"}}),
                    ("GET", "/repository/branches/issue-7") => {
                        return ServiceReply::error("http", "HTTP 404");
                    }
                    ("POST", "/repository/branches") => {
                        assert_eq!(body, json!({"branch":"issue-7","ref":"bcd456"}));
                        json!({})
                    }
                    ("GET", "/merge_requests") => {
                        if query.contains("source_branch=") {
                            assert!(
                                query.contains("source_branch=issue-7")
                                    || query.contains("source_branch=ai%2Fissue-7")
                            );
                        }
                        if self.mr { json!([mr]) } else { json!([]) }
                    }
                    ("GET", "/issues/7/related_merge_requests") => json!([]),
                    ("POST", "/merge_requests") => {
                        assert!(self.pushed);
                        assert_eq!(body["source_branch"], "issue-7");
                        assert_eq!(body["target_branch"], "main");
                        assert!(body["description"].as_str().unwrap().contains("Closes #7"));
                        self.mr = true;
                        mr
                    }
                    ("GET", "/merge_requests/7") => mr,
                    ("GET", "/pipelines/100/jobs") => json!([{"id":85,"name":"test","failure_reason":"script_failure"}]),
                    ("GET", "/jobs/85/trace") => return ServiceReply::success("Fixture test failure details"),
                    ("GET", "/merge_trains/merge_requests/7") => {
                        return ServiceReply::error("http", "HTTP 404");
                    }
                    ("POST", "/merge_trains/merge_requests/7") => {
                        assert_eq!(
                            body,
                            json!({"sha":"abc123","auto_merge":true,"squash":true})
                        );
                        json!({"status":"idle"})
                    }
                    _ => panic!("Unexpected GitLab request {method} {url}"),
                };
                ServiceReply::success(value.to_string())
            }
            _ => panic!("Unexpected service {service:?}"),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.storage);
    }
}

#[test]
fn nested_project_issue_branch_and_sha_guarded_merge_train() {
    let mut fixture = Fixture::new();
    let issue = fixture.action("item:7", json!({}));
    assert!(issue.to_string().contains("Write the missing example"));
    fixture.action("branch", json!({"branch":"issue-7","base":"main"}));
    assert_eq!(fixture.branch, "issue-7");
    fixture.action("new_pr", json!({}));
    let created = fixture.action(
        "create_pr",
        json!({"title":"Update the documentation","body":"Example","base":"main"}),
    );
    assert!(fixture.mr);
    assert!(created.to_string().contains("/-/merge_requests/7"));
    fixture.fork = true;
    fixture.action("merge", json!({}));
    assert_eq!(fixture.writes.len(), 2);
    fixture.fork = false;
    fixture.pipeline = "failed";
    fixture.action("merge", json!({}));
    assert_eq!(fixture.writes.len(), 2);
    fixture.pipeline = "success";
    fixture.action("merge", json!({}));
    assert_eq!(fixture.writes.len(), 3);
}

#[test]
fn plans_are_read_only_and_keyed_by_instance_project_and_iid() {
    let mut fixture = Fixture::new();
    let reply = fixture.queue_call(Service::GitlabQueue { cursor: 50 });
    let page: GithubQueuePage = serde_json::from_str(&reply.result().unwrap()).unwrap();
    let request = page.requests.into_iter().next().unwrap();
    assert_eq!(
        request.key,
        format!("{ORIGIN}/group/subgroup/project#7:plan")
    );
    assert_eq!(request.session.selection.mode, "plan");
    assert!(request.branch.is_empty());
    let reply = fixture.queue_call(Service::PrepareGitlabIssue {
        request,
        recovery: None,
    });
    let prepared: Value = serde_json::from_str(&reply.result().unwrap()).unwrap();
    assert_eq!(prepared["metadata"]["workflow_launcher"], 17);
    assert!(fixture.writes.is_empty());
    fixture.jobs.push(json!({
        "id":"plan-job", "owner":"gitlab", "workspace":fixture.storage, "worktree": "",
        "request":prepared, "status":"completed", "message":"",
        "result":{"status":"ready","summary":"","tests":[],"title":"Plan","body":"Add a runnable example",
            "selection":{"model":"fixture","mode":"default","reasoning":null}}
    }));
    fixture.send(Message::notification("tick", json!({"visible":false})));
    fixture.view();
    assert_eq!(fixture.jobs[0]["status"], "planned");
    assert_eq!(fixture.notes.len(), 1);
    assert!(
        fixture.notes[0]["body"]
            .as_str()
            .unwrap()
            .contains("Add a runnable example")
    );

    fixture.labels.push("ai:validated".into());
    let reply = fixture.queue_call(Service::GitlabQueue { cursor: 0 });
    let page: GithubQueuePage = serde_json::from_str(&reply.result().unwrap()).unwrap();
    let request = page.requests.into_iter().next().unwrap();
    assert_eq!(request.key, format!("{ORIGIN}/group/subgroup/project#7"));
    assert_eq!(request.session.selection.mode, "default");
    assert!(request.session.prompt.contains("Add a runnable example"));
}

#[test]
fn failed_pipeline_starts_a_bounded_repair_for_the_tracked_head() {
    let mut fixture = Fixture::new();
    let reply = fixture.queue_call(Service::GitlabQueue { cursor: 50 });
    let page: GithubQueuePage = serde_json::from_str(&reply.result().unwrap()).unwrap();
    let mut request = page.requests.into_iter().next().unwrap();
    request.key = request.key.strip_suffix(":plan").unwrap().into();
    request.branch = "issue-7".into();
    request.metadata["phase"] = json!("implementation");
    request.metadata["pr_number"] = json!(7);
    fixture.branch = request.branch.clone();
    fixture
        .labels
        .extend(["ai:validated".into(), "ai:automerge".into()]);
    fixture.pipeline = "failed";
    fixture.jobs.push(json!({
        "id":"implementation-job", "owner":"gitlab", "workspace":fixture.storage, "worktree":fixture.storage,
        "request":request, "status":"published", "message":"",
        "pr_url": format!("{ORIGIN}/group/subgroup/project/-/merge_requests/{IID}")
    }));
    fixture.send(Message::notification("tick", json!({"visible":false})));
    fixture.view();

    assert_eq!(fixture.repairs.len(), 1);
    let request = &fixture.repairs[0];
    assert_eq!(request["metadata"]["expected_head"], "abc123");
    assert_eq!(request["metadata"]["pr_node_id"], "503");
    assert_eq!(request["metadata"]["repair_attempts"], 1);
    assert!(
        request["session"]["prompt"]
            .as_str()
            .unwrap()
            .contains("Fixture test failure details")
    );
    assert!(
        !fixture
            .writes
            .iter()
            .any(|(_, path, _)| path.contains("/merge"))
    );
}

#[test]
fn queue_rejects_stale_generation_and_other_addons_services() {
    let mut fixture = Fixture::new();
    let stale = fixture.queue_call_at(0, Service::GitlabQueue { cursor: 50 });
    assert_eq!(stale.code, "github_queue");
    assert_eq!(stale.result().unwrap_err(), "Workspace changed");

    let foreign = fixture.queue_call(Service::GithubQueue { cursor: 50 });
    assert_eq!(foreign.code, "github_queue");
    assert!(foreign.result().is_err());
    assert!(fixture.writes.is_empty());
}
