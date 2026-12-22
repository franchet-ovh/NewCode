//! Background assistant jobs owned by the Agents addon, independent of the visible workspace.
use crate::{AssistantSelection, AssistantSession};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentRequest {
    pub key: String,
    pub assistant: String,
    pub remote: String,
    pub branch: String,
    pub session: AssistantSession,
    pub skill: String,
    pub metadata: Value,
    #[serde(default)]
    pub retry: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct GithubQueuePage {
    pub requests: Vec<AgentRequest>,
    pub next: Option<u16>,
}

pub const AGENT_REBASE_CONFLICT: &str = "agent_rebase_conflict";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRebaseConflict {
    pub original_head: String,
    pub base_commit: String,
}

/// Checkpoints for GitHub issue workflow transitions.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum AgentCheckpoint {
    LeasedPush {
        head: String,
    },

    RebaseConflict {
        attempt: u64,
        conflict: AgentRebaseConflict,
    },
    ClaimQuestion {
        attempt: u64,
    },
    ReleaseQuestion {
        attempt: u64,
    },
    Question {
        attempt: u64,
        id: u64,
    },
    Reply {
        attempt: u64,
        question_id: u64,
        id: u64,
        body: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentResult {
    /// ready, blocked, or needs_input. Only ready permits host publication of this stage.
    pub status: String,
    pub summary: String,
    pub tests: Vec<String>,
    pub title: String,
    pub body: String,
    /// Planning-only recommendation, validated against the provider's live catalog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<AssistantSelection>,
}

/// Operational failures which can be checked before an automatic retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentFailure {
    Quota,
    HarnessUnavailable,
    Communication,
    GithubPublication,
    GithubMerge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRecoveryStatus {
    Checking,
    Ready,
    SessionBusy,
    SessionUnknown,
    QuotaDepleted,
    QuotaUnknown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentRecord {
    pub id: String,
    pub owner: String,
    pub workspace: PathBuf,
    /// An absolute path in the recorded runtime, or a host path for legacy and local jobs.
    pub worktree: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_runtime: Option<crate::Runtime>,
    #[serde(default)]
    pub container_worktree: bool,
    #[serde(default)]
    pub session_in_container: Option<bool>,
    pub request: AgentRequest,
    pub status: String,
    pub message: String,
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_history: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<AgentFailure>,
    pub result: Option<AgentResult>,
    /// Usage grouped by worker attempt and keyed by session and provider turn or message ID.
    /// An empty attempt has unknown usage.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usage_attempts: Vec<BTreeMap<String, AgentTokenUsage>>,
    pub pr_url: Option<String>,
    #[serde(default)]
    pub tree_fingerprint: Option<String>,
}

/// Requests for the editor-owned workspace metadata store.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum AgentJobOperation {
    List,
    Save {
        record: Box<AgentRecord>,
        #[serde(default)]
        worker_generation: Option<u64>,
    },
}

/// Counts of the Agents records for one workspace and its host worker limit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTaskSummary {
    total: usize,
    running: usize,
    by_status: BTreeMap<TaskStatus, usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel_tasks: Option<std::num::NonZeroUsize>,
}

#[derive(Clone, Copy, Debug, Ord, PartialOrd, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TaskStatus {
    Running,
    Preparing,
    Completed,
    Publishing,
    Planned,
    Published,
    Merging,
    Merged,
    Blocked,
    NeedsInput,
    Interrupted,
    Cancelled,
    Deleting,
    #[serde(other)]
    Other,
}

impl AgentTaskSummary {
    pub const EMPTY: Self = Self {
        total: 0,
        running: 0,
        by_status: BTreeMap::new(),
        max_parallel_tasks: None,
    };

    pub fn for_workspace<'a>(
        records: impl IntoIterator<Item = &'a AgentRecord>,
        workspace: &Path,
    ) -> Self {
        let mut summary = Self::EMPTY;
        for record in records
            .into_iter()
            .filter(|record| record.workspace == workspace)
        {
            use TaskStatus::*;
            let status = match record.status.as_str() {
                "running" => Running,
                "preparing" => Preparing,
                "completed" => Completed,
                "publishing" => Publishing,
                "planned" => Planned,
                "published" => Published,
                "merging" => Merging,
                "merged" => Merged,
                "blocked" => Blocked,
                "needs_input" => NeedsInput,
                "interrupted" => Interrupted,
                "cancelled" => Cancelled,
                "deleting" => Deleting,
                _ => Other,
            };
            summary.total += 1;
            summary.running += usize::from(status == Running);
            *summary.by_status.entry(status).or_default() += 1;
        }
        summary
    }
}

impl AgentRecord {
    pub fn remember_session(&mut self, id: String) {
        self.session_history.retain(|previous| previous != &id);
        if let Some(previous) = self.session_id.replace(id)
            && self.session_id.as_ref() != Some(&previous)
            && !self.session_history.contains(&previous)
        {
            self.session_history.push(previous);
        }
    }

    pub fn session_ids(&self) -> impl Iterator<Item = &str> {
        self.session_history
            .iter()
            .chain(self.session_id.iter())
            .map(String::as_str)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AgentSessionDeletion {
    pub settings: Value,
    pub sessions: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentWorkerInput {
    #[serde(default)]
    pub settings: Value,
    pub resume: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_name: Option<String>,
    pub directory: PathBuf,
    pub writable_roots: Vec<PathBuf>,
    pub skill: PathBuf,
    pub session: AssistantSession,
}

/// Provider-reported counts. A missing count means unavailable, including for older harnesses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTokenUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

impl AgentTokenUsage {
    pub fn from_counts(input: &Value, output: &Value) -> Self {
        Self {
            input_tokens: input.as_u64(),
            output_tokens: output.as_u64(),
        }
    }

    pub fn display(self) -> String {
        let count = |value: Option<u64>| {
            value.map_or_else(|| "unavailable".into(), |value| value.to_string())
        };
        format!(
            "Input tokens: {} · Output tokens: {}",
            count(self.input_tokens),
            count(self.output_tokens)
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentUsageSnapshot {
    /// Provider turn or message ID. Absent for harnesses that report one snapshot per process.
    pub id: Option<String>,
    pub tokens: AgentTokenUsage,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentWorkerEvent {
    /// Harness-supplied snapshot. A newer event for the same ID replaces the previous count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<AgentUsageSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
    pub message: Option<String>,
    pub session_id: Option<String>,
    pub result: Option<AgentResult>,
}

/// Commands for a background session on an addon's regular assistant server.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum AgentSessionCommand {
    Reserve,
    CheckRecovery {
        check: u64,
        session: Option<String>,
        cwd: PathBuf,
        quota: bool,
    },
    Start {
        cwd: PathBuf,
        input: Box<AgentWorkerInput>,
        skill_text: Option<String>,
    },
    Poll,
    Cancel,
    Release,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentSessionUpdate {
    pub events: Vec<AgentWorkerEvent>,
    /// A terminal result; an error string indicates the session failed.
    pub finished: Option<Result<(), String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<AgentRecoveryStatus>,
}

/// Installed host harness, resolved by the editor (never from repository code).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentHarness {
    pub manifest: crate::Manifest,
    pub executable: PathBuf,
    pub enabled: bool,
    pub state: Value,
    #[serde(default)]
    pub capabilities: Option<crate::AssistantCapabilities>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentEnvironment {
    /// Global storage for legacy records and worker admission leases.
    pub root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<PathBuf>,
    pub harnesses: Vec<AgentHarness>,
    pub sources: Vec<crate::Manifest>,
    pub selected: String,
    #[serde(default)]
    pub issue_manager: String,
    #[serde(default)]
    pub review_manager: String,
    #[serde(default)]
    pub max_parallel_tasks: Option<std::num::NonZeroUsize>,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewProvider {
    Github,
    Gitlab,
}

impl ReviewProvider {
    pub fn id(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Gitlab => "gitlab",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "github" => Some(Self::Github),
            "gitlab" => Some(Self::Gitlab),
            _ => None,
        }
    }
}

impl AgentEnvironment {
    pub fn issue_source_enabled(&self, owner: &str) -> bool {
        (self.issue_manager == owner || (self.issue_manager.is_empty() && owner != "local-issues"))
            && self.sources.iter().any(|source| source.id == owner)
    }

    pub fn review_destination<'a>(&'a self, owner: &'a str) -> &'a str {
        match self.review_manager.as_str() {
            "" if owner == "local-issues" => "none",
            "" => owner,
            other => other,
        }
    }
}

/// Authenticated service envelope created only by the editor.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentCall {
    pub owner: String,
    pub workspace: Option<PathBuf>,
    pub service: crate::Service,
    pub environment: AgentEnvironment,
}
/// Validated publication scope; credentials and execution remain in the editor.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentGitContext {
    pub workspace: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<crate::Runtime>,
    pub branch: String,
    pub fingerprint: Option<String>,
}
