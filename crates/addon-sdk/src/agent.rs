//! Background assistant jobs owned by the Agents addon, independent of the visible workspace.
use crate::{AssistantSelection, AssistantSession};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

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

/// Checkpoints for publishing a question and accepting a GitHub reply.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum AgentCheckpoint {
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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentRecord {
    pub id: String,
    pub owner: String,
    pub workspace: PathBuf,
    pub worktree: PathBuf,
    pub request: AgentRequest,
    pub status: String,
    pub message: String,
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_history: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
    pub result: Option<AgentResult>,
    pub pr_url: Option<String>,
    #[serde(default)]
    pub tree_fingerprint: Option<String>,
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentWorkerEvent {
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
    pub root: PathBuf,
    pub harnesses: Vec<AgentHarness>,
    pub sources: Vec<crate::Manifest>,
    pub selected: String,
    #[serde(default)]
    pub max_parallel_tasks: Option<std::num::NonZeroUsize>,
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
    pub branch: String,
    pub fingerprint: Option<String>,
}
