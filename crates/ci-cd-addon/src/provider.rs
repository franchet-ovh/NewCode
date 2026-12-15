use crate::Host;
use focus_addon_sdk::{AgentRequest, Service, ServiceReply};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    pub remote: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instance: String,
    pub owner: String,
    pub name: String,
}

impl Repo {
    pub fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }

    pub fn scope(&self) -> String {
        if self.instance.is_empty() {
            self.slug()
        } else {
            format!("{}/{}", self.instance, self.slug())
        }
    }

    pub fn issue_key(&self, number: u64) -> String {
        format!("{}#{number}", self.scope())
    }
}

#[derive(Default)]
#[cfg_attr(test, derive(Deserialize))]
#[cfg_attr(test, serde(default))]
pub struct Repository {
    pub default_branch: String,
    pub preferred_base: String,
    pub deletes_merged_branches: bool,
}

#[derive(Clone, Default)]
#[cfg_attr(test, derive(Deserialize))]
#[cfg_attr(test, serde(default))]
pub struct Label {
    pub name: String,
    pub color: Option<[u8; 3]>,
}

impl Label {
    pub fn from_hex(name: String, hex: &str) -> Self {
        let color = (hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| u32::from_str_radix(hex, 16).ok())
            .flatten()
            .map(|rgb| {
                let [_, r, g, b] = rgb.to_be_bytes();
                [r, g, b]
            });
        Self { name, color }
    }
}

#[derive(Clone, Default)]
#[cfg_attr(test, derive(Deserialize))]
#[cfg_attr(test, serde(default))]
pub struct Item {
    pub number: Option<u64>,
    pub id: Option<String>,
    pub url: Option<String>,
    pub title: String,
    pub body: Option<String>,
    pub author: String,
    pub state: String,
    pub labels: Option<Vec<Label>>,
    pub source: Revision,
    pub target: Revision,
    pub draft: Option<bool>,
    pub merged: bool,
    pub cleanup_ready: bool,
    pub conflicts: bool,
}

impl Item {
    pub fn is_open(&self) -> bool {
        self.state == "open"
    }

    pub fn in_repository(&self, repo: &Repo) -> bool {
        let slug = repo.slug();
        self.source.belongs_to(&slug) && self.target.belongs_to(&slug)
    }
}

#[derive(Clone, Default)]
#[cfg_attr(test, derive(Deserialize))]
#[cfg_attr(test, serde(default))]
pub struct Revision {
    pub branch: Option<String>,
    pub sha: Option<String>,
    pub repository: Option<String>,
}

impl Revision {
    pub fn belongs_to(&self, slug: &str) -> bool {
        self.repository
            .as_ref()
            .is_some_and(|name| name.eq_ignore_ascii_case(slug))
    }
}

#[cfg_attr(test, derive(Deserialize))]
pub struct Branch {
    pub sha: Option<String>,
    pub message: Option<String>,
}

#[derive(Clone, Copy)]
pub enum ItemKind {
    Issue,
    Review,
}
impl ItemKind {
    pub(crate) fn for_review(review: bool) -> Self {
        if review { Self::Review } else { Self::Issue }
    }
}

pub const QUEUE_PAGE_SIZE: usize = 20;

pub enum Listing<'a> {
    Updated(ItemKind),
    Queued(&'a str),
    Branch { name: &'a str, open_only: bool },
}

pub struct Page<T> {
    pub items: Vec<T>,
    pub more: bool,
}
impl<T> Page<T> {
    pub fn from_count(items: Vec<T>, limit: usize) -> Self {
        Self {
            more: items.len() >= limit,
            items,
        }
    }
}

#[cfg_attr(test, derive(Deserialize))]
pub struct ReviewLink {
    pub number: u64,
    pub id: String,
    pub same_repository: bool,
}

pub struct ReviewContent<'a> {
    pub title: &'a str,
    pub body: &'a str,
}

pub struct NewReview<'a> {
    pub content: ReviewContent<'a>,
    pub source: &'a str,
    pub target: &'a str,
    pub draft: bool,
}

#[cfg_attr(test, derive(Deserialize))]
pub struct Comment {
    pub id: Option<u64>,
    pub body: Option<String>,
    pub human_author: Option<u64>,
}

#[cfg_attr(test, derive(Deserialize))]
pub struct LabelEvent {
    pub id: u64,
    pub label: String,
    pub human_actor: Option<u64>,
}

#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Deserialize))]
pub enum Mergeability {
    Unknown,
    Conflicting,
    Blocked,
    Mergeable,
}

#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Deserialize))]
pub enum Checks {
    Pending,
    Failed,
    Passed,
}

#[cfg_attr(test, derive(Deserialize))]
pub struct CheckReport {
    pub head: Option<String>,
    pub mergeability: Mergeability,
    pub behind: bool,
    pub checks: Checks,
    pub incomplete: bool,
    pub summary: String,
    pub failures: Vec<FailedCheck>,
}

#[cfg_attr(test, derive(Deserialize))]
pub struct FailedCheck {
    pub id: Option<u64>,
    pub log_id: Option<u64>,
}

pub struct Capabilities {
    pub publish_issue_usage: bool,
    pub prepare_draft: bool,
    pub require_same_repository_review: bool,
    pub recheck_before_publication: bool,
    pub rebase_before_merge: bool,
    pub auto_merge_label_alias: Option<&'static str>,
    pub check_repair_label: Option<&'static str>,
}

pub struct Identity {
    pub id: &'static str,
    pub name: &'static str,
    pub remote_name: &'static str,
    pub review: &'static str,
    pub review_title: &'static str,
    pub reviews_title: &'static str,
    pub queue_method: &'static str,
    pub queue_changed: &'static str,
    pub queue_error: &'static str,
}

#[derive(Debug, Default)]
pub struct QueuePage {
    pub requests: Vec<AgentRequest>,
    pub next: Option<u16>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    Publication,
    Merge,
    Worker,
}

pub enum QueueRequest {
    List {
        cursor: u16,
    },
    Prepare {
        request: AgentRequest,
        recovery: Option<Recovery>,
    },
    Draft(AgentRequest),
}

pub struct Request<'a> {
    pub host: &'a mut dyn Host,
    pub generation: u64,
}
impl Request<'_> {
    pub fn service(&mut self, service: Service) -> ProviderResult<ServiceReply> {
        self.host
            .service(self.generation, service)
            .map_err(ProviderError::other)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Missing,
    Conflict,
    RateLimit { retry_seconds: u64 },
    Other,
}

#[derive(Debug)]
pub struct ProviderError {
    pub kind: ErrorKind,
    pub message: String,
}

impl ProviderError {
    pub fn other(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Other,
            message: message.into(),
        }
    }
}
impl From<ProviderError> for String {
    fn from(error: ProviderError) -> Self {
        error.message
    }
}
impl From<&str> for ProviderError {
    fn from(message: &str) -> Self {
        Self::other(message)
    }
}
pub type ProviderResult<T> = Result<T, ProviderError>;

/// Strategy supplied by the addon executable. Wire formats stay behind this interface.
pub trait Provider {
    fn identity(&self) -> &Identity;
    fn capabilities(&self) -> &Capabilities;
    fn connection_label(&self) -> &str;
    fn parse_remote(&self, remote: &str, url: &str) -> Option<Repo>;
    fn review_number_from_url(&self, repo: &Repo, url: &str) -> Option<u64>;

    fn queue_request(&self, service: Service) -> Result<QueueRequest, String>;
    fn queue_response(&self, page: QueuePage) -> Result<String, String>;

    fn repository(&mut self, cx: &mut Request, repo: &Repo) -> ProviderResult<Repository>;
    fn preferred_base(
        &mut self,
        _: &mut Request,
        _: &Repo,
        default_branch: &str,
    ) -> ProviderResult<String> {
        Ok(default_branch.into())
    }
    fn list(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        listing: Listing,
        page: u32,
    ) -> ProviderResult<Page<Item>>;
    fn item(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        kind: ItemKind,
        number: u64,
    ) -> ProviderResult<Item>;
    fn linked_reviews(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        issue: u64,
    ) -> ProviderResult<Page<ReviewLink>>;
    fn create_review(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        review: NewReview,
    ) -> ProviderResult<Item>;
    fn update_draft(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        number: u64,
        content: ReviewContent,
    ) -> ProviderResult<Item>;
    fn mark_ready(&mut self, cx: &mut Request, review: &Item, head: &str) -> ProviderResult<()>;

    fn branch(&mut self, cx: &mut Request, repo: &Repo, name: &str) -> ProviderResult<Branch>;
    fn create_issue_branch(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        issue: &Item,
        name: &str,
        base: &Branch,
    ) -> ProviderResult<()>;

    fn user(&mut self, cx: &mut Request) -> ProviderResult<Option<u64>>;
    fn label(&mut self, cx: &mut Request, repo: &Repo, label: &str) -> ProviderResult<()>;
    fn create_label(&mut self, cx: &mut Request, repo: &Repo, label: &str) -> ProviderResult<()>;
    fn add_labels(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        issue: u64,
        labels: &[&str],
    ) -> ProviderResult<()>;
    fn remove_label(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        issue: u64,
        label: &str,
    ) -> ProviderResult<()>;
    fn label_events(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        issue: u64,
        page: u32,
    ) -> ProviderResult<Page<LabelEvent>>;
    fn comments(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        issue: u64,
        page: u32,
    ) -> ProviderResult<Page<Comment>>;
    fn post_comment(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        issue: u64,
        body: &str,
    ) -> ProviderResult<Comment>;

    fn edit_comment(
        &mut self,
        _: &mut Request,
        _: &Repo,
        _: u64,
        _: u64,
        _: &str,
    ) -> ProviderResult<()> {
        Err("Editing comments is unavailable".into())
    }

    fn checks(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        review: &Item,
    ) -> ProviderResult<CheckReport>;
    fn failure_details(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        report: &CheckReport,
    ) -> ProviderResult<String>;
    fn merge(
        &mut self,
        cx: &mut Request,
        repo: &Repo,
        review: &Item,
        head: &str,
    ) -> ProviderResult<()>;
}

pub(crate) fn encode(value: impl Serialize) -> Result<String, String> {
    serde_json::to_string(&value).map_err(|error| error.to_string())
}
