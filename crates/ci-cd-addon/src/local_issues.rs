//! Read-only local issue storage and eligibility for shared review publication.
use focus_addon_sdk::{AgentRequest, AgentResult};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, BufReader},
    path::Path,
};

pub const ID: &str = "local-issues";
pub const VERIFIED: &str = "ai:verified";

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Issue {
    pub id: u64,
    pub revision: u64,
    pub title: String,
    pub description: String,
    pub labels: BTreeSet<String>,
    #[serde(default)]
    pub plan: Option<AgentResult>,
    #[serde(default)]
    pub review_url: Option<String>,
    #[serde(default)]
    pub worktree: Option<std::path::PathBuf>,
    #[serde(default)]
    pub result_attempt: Option<u64>,
}

#[derive(Deserialize, Serialize)]
pub struct Document {
    pub version: u32,
    pub next_id: u64,
    pub issues: Vec<Issue>,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            version: 1,
            next_id: 1,
            issues: Vec::new(),
        }
    }
}

fn read(directory: &Path) -> Result<Document, String> {
    let path = directory.join("issues.json");
    let file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Document::default()),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let document: Document = serde_json::from_reader(BufReader::new(file))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let mut ids = BTreeSet::new();
    if document.version != 1
        || document.next_id == 0
        || document.issues.iter().any(|issue| {
            issue.id == 0
                || issue.id >= document.next_id
                || issue.revision == 0
                || !ids.insert(issue.id)
        })
    {
        return Err(format!(
            "{} has an unsupported version or invalid issue IDs",
            path.display()
        ));
    }
    Ok(document)
}

pub fn directory(workspace: &Path) -> Result<std::path::PathBuf, String> {
    let directory = workspace.join(".focus-editor");
    for path in [
        &directory,
        &directory.join("issues.json"),
        &directory.join("issues.lock"),
    ] {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_symlink() => {
                return Err(format!("{} must not be a symlink", path.display()));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(directory)
}

pub fn load(workspace: &Path) -> Result<Document, String> {
    read(&directory(workspace)?)
}

pub fn list(workspace: &Path) -> Result<Vec<Issue>, String> {
    Ok(load(workspace)?.issues)
}

fn job_key(workspace: &Path, id: u64, planning: bool) -> String {
    format!(
        "{}:{id}{}",
        workspace.display(),
        if planning { ":plan" } else { "" }
    )
}

pub fn eligible(workspace: &Path, request: &AgentRequest) -> Result<Issue, String> {
    let issue = list(workspace)?
        .into_iter()
        .find(|issue| Some(issue.id) == request.metadata["number"].as_u64())
        .ok_or("The local issue no longer exists")?;
    let planning = request.metadata["phase"] == "plan";
    let label = if planning {
        crate::workflow_labels::READY
    } else {
        crate::workflow_labels::VALIDATED
    };
    if request.key != job_key(workspace, issue.id, planning)
        || Some(issue.revision) != request.metadata["issue_revision"].as_u64()
        || !issue.labels.contains(label)
    {
        return Err("The local issue changed or its workflow label was removed".into());
    }
    Ok(issue)
}
