//! Workspace-local issue storage and queue preparation.
use focus_addon_sdk::{
    AgentEnvironment, AgentRecord, AgentRequest, AgentResult, AssistantCapabilities,
    AssistantSelection, AssistantSession,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::{self, BufReader, Write},
    path::Path,
    process::Command,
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
    result_attempt: Option<u64>,
}

#[derive(Deserialize, Serialize)]
struct Document {
    version: u32,
    next_id: u64,
    issues: Vec<Issue>,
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

fn directory(workspace: &Path) -> Result<std::path::PathBuf, String> {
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

pub fn list(workspace: &Path) -> Result<Vec<Issue>, String> {
    Ok(read(&directory(workspace)?)?.issues)
}

fn transaction<T>(
    workspace: &Path,
    update: impl FnOnce(&mut Document) -> Result<T, String>,
) -> Result<T, String> {
    let directory = directory(workspace)?;
    fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(directory.join("issues.lock"))
        .map_err(|error| error.to_string())?;
    lock.lock().map_err(|error| error.to_string())?;
    let mut document = read(&directory)?;
    let result = update(&mut document)?;
    let mut file =
        tempfile::NamedTempFile::new_in(&directory).map_err(|error| error.to_string())?;
    serde_json::to_writer_pretty(file.as_file_mut(), &document)
        .map_err(|error| error.to_string())?;
    file.write_all(b"\n")
        .and_then(|_| file.as_file().sync_all())
        .map_err(|error| error.to_string())?;
    file.persist(directory.join("issues.json"))
        .map_err(|error| error.to_string())?;
    Ok(result)
}

pub fn catalog(environment: &AgentEnvironment) -> Option<&AssistantCapabilities> {
    environment
        .harnesses
        .iter()
        .find(|h| {
            h.manifest.id == environment.selected && h.enabled && h.manifest.background_agents
        })?
        .capabilities
        .as_ref()
}

pub const STATUS_LABELS: [&str; 4] = ["BACKLOG", "TODO", "DOING", "DONE"];

pub fn labels(environment: &AgentEnvironment) -> BTreeSet<String> {
    let mut labels: BTreeSet<_> = crate::workflow_labels::ISSUE
        .iter()
        .chain(&STATUS_LABELS)
        .map(|label| (*label).into())
        .collect();
    if environment.review_destination(ID) == "github"
        && environment
            .sources
            .iter()
            .any(|source| source.id == "github")
    {
        labels.extend(
            crate::workflow_labels::GITHUB_REVIEW
                .iter()
                .map(|label| (*label).to_owned()),
        );
    }
    if let Some(caps) = catalog(environment) {
        for model in &caps.models {
            labels.insert(format!("ai:model:{}", model.id));
            labels.extend(
                model
                    .reasoning
                    .iter()
                    .map(|level| format!("ai:level:{level}")),
            );
        }
        labels.insert("ai:level:default".into());
    }
    labels
}

pub fn save(
    workspace: &Path,
    mut draft: Issue,
    environment: &AgentEnvironment,
) -> Result<Issue, String> {
    if draft.title.trim().is_empty() || draft.description.trim().is_empty() {
        return Err("Enter a title and description".into());
    }
    if draft.id != 0 {
        draft.labels.remove(VERIFIED);
    }
    if !draft.labels.is_subset(&labels(environment)) {
        return Err("Remove labels unavailable for the selected harness or PR/MR manager".into());
    }
    if draft.labels.contains(crate::workflow_labels::VALIDATED) {
        implementation_selection(
            &draft,
            catalog(environment).ok_or("Connect the selected harness first")?,
        )?;
    }
    transaction(workspace, |document| {
        if draft.id == 0 {
            let id = document.next_id;
            document.next_id = id.checked_add(1).ok_or("Local issue IDs are exhausted")?;
            let issue = Issue {
                id,
                revision: 1,
                title: draft.title,
                description: draft.description,
                labels: draft.labels,
                ..Default::default()
            };
            document.issues.push(issue.clone());
            Ok(issue)
        } else {
            let issue = document
                .issues
                .iter_mut()
                .find(|issue| issue.id == draft.id)
                .ok_or("This issue no longer exists")?;
            if issue.revision != draft.revision {
                return Err(
                    "This issue changed while you were editing. Cancel and reopen it to edit the latest version.".into(),
                );
            }
            issue.revision = issue
                .revision
                .checked_add(1)
                .ok_or("Issue revision is exhausted")?;
            issue.title = draft.title;
            issue.description = draft.description;
            if issue.labels.contains(VERIFIED) {
                draft.labels.insert(VERIFIED.into());
            }
            issue.labels = draft.labels;
            Ok(issue.clone())
        }
    })
}

fn implementation_selection(
    issue: &Issue,
    caps: &AssistantCapabilities,
) -> Result<AssistantSelection, String> {
    crate::automation::label_selection(issue.labels.iter().map(String::as_str), caps)
}

fn review_available(environment: &AgentEnvironment, destination: &str) -> Result<(), String> {
    if destination == "none"
        || matches!(destination, "github" | "gitlab")
            && environment
                .sources
                .iter()
                .any(|source| source.id == destination)
    {
        Ok(())
    } else {
        Err(format!("PR/MR manager {destination} is unavailable"))
    }
}

fn git(workspace: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .current_dir(workspace)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

pub fn queue(
    workspace: &Path,
    environment: &AgentEnvironment,
) -> Result<Vec<AgentRequest>, String> {
    if !environment.issue_source_enabled(ID) {
        return Ok(Vec::new());
    }
    let destination = environment.review_destination(ID);
    let mut requests = Vec::new();
    for issue in list(workspace)? {
        let phase = if issue.labels.contains(crate::workflow_labels::VALIDATED) {
            if issue.worktree.is_some() || issue.review_url.is_some() {
                continue;
            }
            "implementation"
        } else if issue.labels.contains(crate::workflow_labels::READY) && issue.plan.is_none() {
            "plan"
        } else {
            continue;
        };
        requests.push(request(workspace, environment, &issue, destination, phase)?);
    }
    requests.sort_by_key(|request| request.metadata["phase"] == "plan");
    Ok(requests)
}

fn job_key(workspace: &Path, id: u64, planning: bool) -> String {
    format!(
        "{}:{id}{}",
        workspace.display(),
        if planning { ":plan" } else { "" }
    )
}

fn request(
    workspace: &Path,
    environment: &AgentEnvironment,
    issue: &Issue,
    destination: &str,
    phase: &str,
) -> Result<AgentRequest, String> {
    let caps = catalog(environment).ok_or("Connect the selected IA Harness to load its catalog")?;
    let planning = phase == "plan";
    let selection = if planning {
        let mut selection = caps.preferred();
        selection.mode = "plan".into();
        caps.validate(&selection)?;
        selection
    } else {
        implementation_selection(issue, caps)?
    };
    let key = job_key(workspace, issue.id, planning);
    let plan = issue.plan.as_ref().map_or("", |plan| plan.body.as_str());
    let mut prompt = format!(
        "Local issue #{}: {}\n\nIssue description:\n{}",
        issue.id, issue.title, issue.description
    );
    if planning {
        prompt.push_str(&format!("\n\nLive harness capabilities:\n{}", json!(caps)));
    } else {
        prompt.push_str(&format!("\n\nValidated implementation plan:\n{plan}\n\nReturn a structured result. The host handles publication. Do not include issue-closing directives."));
    }
    Ok(AgentRequest {
        key,
        assistant: environment.selected.clone(),
        remote: String::new(),
        branch: String::new(),
        session: AssistantSession { selection, prompt },
        skill: if planning {
            include_str!("../skills/plan-issue/SKILL.md")
        } else {
            crate::automation::SKILL
        }
        .into(),
        metadata: json!({"number":issue.id,"title":issue.title,"phase":phase,"issue_revision":issue.revision,"review_manager":destination}),
        retry: false,
    })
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

pub fn prepare(
    workspace: &Path,
    environment: &AgentEnvironment,
    queued: AgentRequest,
    recovery: bool,
) -> Result<Option<AgentRequest>, String> {
    let issue = match eligible(workspace, &queued) {
        Ok(issue) => issue,
        Err(_) => return Ok(None),
    };
    let destination = if recovery {
        queued.metadata["review_manager"]
            .as_str()
            .ok_or("Missing recorded PR/MR manager")?
    } else {
        if !environment.issue_source_enabled(ID) {
            return Ok(None);
        }
        environment.review_destination(ID)
    };
    if queued.metadata["phase"] == "implementation" {
        review_available(environment, destination)?;
    }
    if recovery {
        return Ok(Some(queued));
    }
    let phase = queued.metadata["phase"]
        .as_str()
        .ok_or("Missing issue phase")?;
    let mut prepared = request(workspace, environment, &issue, destination, phase)?;
    if phase == "implementation" {
        use std::{
            collections::hash_map::DefaultHasher,
            hash::{Hash, Hasher},
        };
        let mut hasher = DefaultHasher::new();
        workspace.hash(&mut hasher);
        let digest = format!("{:016x}", hasher.finish());
        prepared.branch = format!("focus/local-{digest}-{}", issue.id);
        if destination == "none" {
            prepared.metadata["local_start"] =
                json!(git(workspace, &["rev-parse", "--verify", "HEAD"])?);
        }
    }
    Ok(Some(prepared))
}

pub fn save_result(
    workspace: &Path,
    record: &AgentRecord,
    environment: &AgentEnvironment,
) -> Result<(), String> {
    if record.workspace != workspace || record.owner != ID {
        return Err("Local issue result belongs to another workspace or provider".into());
    }
    let result = record
        .result
        .as_ref()
        .filter(|result| result.status == "ready")
        .ok_or("Missing ready result")?;
    let attempt = record.request.metadata["workflow_attempt"]
        .as_u64()
        .ok_or("Missing job attempt")?;
    let planning = record.request.metadata["phase"] == "plan";
    let recommendation = if planning {
        let selection = result
            .selection
            .as_ref()
            .ok_or("Plan did not recommend an implementation selection")?;
        let caps = environment
            .harnesses
            .iter()
            .find(|h| h.manifest.id == record.request.assistant && h.enabled)
            .and_then(|h| h.capabilities.as_ref())
            .ok_or("Reconnect the plan's harness catalog")?;
        caps.validate(selection)?;
        if result.body.trim().is_empty() {
            return Err("Plan is empty".into());
        }
        if selection.mode == "plan" {
            return Err("Plan recommendation must use an implementation mode".into());
        }
        Some(selection)
    } else {
        None
    };
    transaction(workspace, |document| {
        let issue = document
            .issues
            .iter_mut()
            .find(|issue| Some(issue.id) == record.request.metadata["number"].as_u64())
            .ok_or("The local issue no longer exists")?;
        if record.request.key != job_key(workspace, issue.id, planning) {
            return Err("Local issue job identity does not match".into());
        }
        if issue.result_attempt == Some(attempt) {
            return Ok(());
        }
        if issue.revision
            != record.request.metadata["issue_revision"]
                .as_u64()
                .unwrap_or_default()
            || !issue.labels.contains(if planning {
                crate::workflow_labels::READY
            } else {
                crate::workflow_labels::VALIDATED
            })
        {
            return Err("The local issue changed or its workflow label was removed".into());
        }
        if let Some(selection) = recommendation {
            issue
                .labels
                .retain(|label| !label.starts_with("ai:model:") && !label.starts_with("ai:level:"));
            issue.labels.insert(format!("ai:model:{}", selection.model));
            issue.labels.insert(format!(
                "ai:level:{}",
                selection.reasoning.as_deref().unwrap_or("default")
            ));
            issue.plan = Some(result.clone());
        } else {
            if record.request.metadata["review_manager"] == "none" {
                issue.worktree = Some(record.worktree.clone());
            } else {
                issue.review_url = Some(
                    record
                        .pr_url
                        .clone()
                        .ok_or("Missing published review URL")?,
                );
            }
            issue.labels.insert(VERIFIED.into());
        }
        issue.revision = issue
            .revision
            .checked_add(1)
            .ok_or("Issue revision is exhausted")?;
        issue.result_attempt = Some(attempt);
        Ok(())
    })
}

#[cfg(test)]
pub(crate) mod tests;
