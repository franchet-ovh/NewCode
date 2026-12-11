use focus_addon_sdk::{AgentRequest, GithubQueuePage, Service, ServiceReply};
use focus_addon_support::agent;
use std::{
    collections::{BTreeSet, VecDeque},
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

const REFRESH_INTERVAL: Duration = Duration::from_secs(300);
const ADMISSION_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(crate) struct Queue {
    pending: VecDeque<AgentRequest>,
    scan: Option<Scan>,
    preparing: Option<Receiver<ServiceReply>>,
    prepared: Option<AgentRequest>,
    next_refresh: Option<Instant>,
    next_admission: Option<Instant>,
    current: bool,
    pub error: Option<String>,
}

struct Scan {
    page: Receiver<ServiceReply>,
    requests: VecDeque<AgentRequest>,
    seen: BTreeSet<String>,
}

impl Queue {
    pub fn refresh(&mut self, invalidate: bool) {
        self.next_refresh = None;
        if invalidate {
            *self = Self::default();
        }
    }

    pub fn pending(&self) -> &VecDeque<AgentRequest> {
        &self.pending
    }

    pub fn poll(&mut self, request: impl Fn(Service) -> Receiver<ServiceReply>) -> bool {
        let now = Instant::now();
        let mut refreshed = false;
        if self.scan.is_none() && self.next_refresh.is_none_or(|due| now >= due) {
            self.next_refresh = Some(now + REFRESH_INTERVAL);
            self.current = false;
            self.preparing = None;
            self.prepared = None;
            self.scan = Some(Scan {
                page: request(Service::GithubQueue { cursor: 0 }),
                requests: VecDeque::new(),
                seen: BTreeSet::new(),
            });
            refreshed = true;
        }
        if let Some(scan) = &mut self.scan
            && let Some(result) = receive(&scan.page, |text| {
                serde_json::from_str::<GithubQueuePage>(text)
            })
        {
            match result {
                Ok(page) => {
                    scan.requests.extend(
                        page.requests
                            .into_iter()
                            .filter(|request| scan.seen.insert(request.key.clone())),
                    );
                    if let Some(cursor) = page.next {
                        scan.page = request(Service::GithubQueue { cursor });
                    } else {
                        self.pending = std::mem::take(&mut scan.requests);
                        self.scan = None;
                        self.current = true;
                        self.error = None;
                    }
                }
                Err(error) => {
                    self.scan = None;
                    self.error = Some(error);
                }
            }
        }
        refreshed
    }

    pub fn candidate(
        &mut self,
        owner: &str,
        request_service: impl Fn(Service) -> Receiver<ServiceReply>,
        jobs: &crate::jobs::Manager,
    ) -> Option<AgentRequest> {
        if !self.current || !jobs.has_worker_capacity() {
            return None;
        }
        if let Some(receiver) = &self.preparing {
            match receive(receiver, |text| {
                serde_json::from_str::<Option<AgentRequest>>(text)
            })? {
                Ok(Some(request)) => self.prepared = Some(request),
                Ok(None) => {
                    self.pending.pop_front();
                }
                Err(error) => {
                    self.error = Some(error);
                    self.current = false;
                }
            }
            self.preparing = None;
        }
        if !self.current || self.next_admission.is_some_and(|due| Instant::now() < due) {
            return None;
        }
        if self.prepared.as_ref().is_some_and(|request| {
            jobs.records
                .contains_key(&agent::job_id(owner, &request.key))
        }) {
            self.dispatched();
        }
        if let Some(request) = &self.prepared {
            return Some(request.clone());
        }
        self.pending.retain(|request| {
            !jobs
                .records
                .contains_key(&agent::job_id(owner, &request.key))
        });
        if let Some(request) = self.pending.front() {
            self.preparing = Some(request_service(Service::PrepareGithubIssue {
                request: request.clone(),
                recovery: None,
            }));
        }
        None
    }

    pub fn dispatched(&mut self) {
        self.prepared = None;
        self.pending.pop_front();
        self.error = None;
    }

    pub fn defer_admission(&mut self) {
        self.next_admission = Some(Instant::now() + ADMISSION_INTERVAL);
    }

    pub fn dispatch_failed(&mut self, error: String) {
        self.error = Some(error);
        self.current = false;
    }
}

pub(crate) fn receive<T>(
    receiver: &Receiver<ServiceReply>,
    parse: impl FnOnce(&str) -> serde_json::Result<T>,
) -> Option<Result<T, String>> {
    match receiver.try_recv() {
        Ok(reply) => Some(
            reply
                .result()
                .and_then(|output| parse(&output).map_err(|error| error.to_string())),
        ),
        Err(TryRecvError::Disconnected) => Some(Err("Host service closed".into())),
        Err(TryRecvError::Empty) => None,
    }
}

#[cfg(test)]
mod tests {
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
}
