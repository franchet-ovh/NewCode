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
    pub result: Option<AgentResult>,
    pub pr_url: Option<String>,
    #[serde(default)]
    pub tree_fingerprint: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentWorkerInput {
    #[serde(default)]
    pub settings: Value,
    pub resume: Option<String>,
    pub directory: PathBuf,
    pub writable_roots: Vec<PathBuf>,
    pub skill: PathBuf,
    pub session: AssistantSession,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentWorkerEvent {
    pub message: Option<String>,
    pub session_id: Option<String>,
    pub result: Option<AgentResult>,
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
