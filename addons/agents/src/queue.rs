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
        self.poll_with_interval(REFRESH_INTERVAL, request)
    }

    pub fn poll_with_interval(
        &mut self,
        interval: Duration,
        request: impl Fn(Service) -> Receiver<ServiceReply>,
    ) -> bool {
        let now = Instant::now();
        let mut refreshed = false;
        if self.scan.is_none()
            && self.preparing.is_none()
            && self.prepared.is_none()
            && self.next_refresh.is_none_or(|due| now >= due)
        {
            self.next_refresh = Some(now + interval);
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
                Ok(Some(request)) => {
                    if owner == "local-issues"
                        && request.metadata["phase"] == "implementation"
                        && request.remote.is_empty()
                        && let Some(provider) = request.metadata["review_manager"]
                            .as_str()
                            .and_then(focus_addon_sdk::ReviewProvider::from_id)
                    {
                        self.preparing = Some(request_service(Service::PrepareLocalReview {
                            provider,
                            request,
                        }));
                        return None;
                    }
                    self.prepared = Some(request);
                }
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
mod tests;
