//! UI-independent, versioned executable-addon contract for Focus Editor.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, BufRead, Write},
    path::PathBuf,
};

mod index;
pub use index::*;

mod agent;
pub use agent::*;

mod assistant;
pub use assistant::*;
pub mod language;

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_MESSAGE: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Manifest {
    #[serde(default)]
    pub execution: Execution,
    #[serde(default)]
    pub background_agents: bool,
    #[serde(default)]
    pub agent_session_deletion: bool,
    #[serde(default)]
    pub languages: Vec<language::Language>,
    pub id: String,
    pub name: String,
    #[serde(deserialize_with = "required_category")]
    pub category: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_build: Option<String>,
    pub protocol: u32,
    #[serde(default)]
    pub editor_version_req: Option<String>,
    pub executable: PathBuf,
    pub icon: PathBuf,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub publisher: String,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub credential: Option<Credential>,
    #[serde(default)]
    pub panel: Panel,
    #[serde(default)]
    pub ui: Presentation,
    #[serde(default = "yes")]
    pub enabled_by_default: bool,
    #[serde(default)]
    pub environment: Vec<String>,
    #[serde(default)]
    pub settings: Vec<Setting>,
}

impl Manifest {
    pub fn display_version(&self) -> std::borrow::Cow<'_, str> {
        version_with_local_build(&self.version, self.local_build.as_deref())
    }
}

pub fn version_with_local_build<'a>(
    version: &'a str,
    timestamp: Option<&str>,
) -> std::borrow::Cow<'a, str> {
    match timestamp {
        Some(timestamp) => {
            let separator = if version.contains('+') { "." } else { "+" };
            format!("{version}{separator}local.{timestamp}").into()
        }
        None => version.into(),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Execution {
    #[default]
    Host,
    Workspace,
}

/// A non-secret workspace setting, delivered as a string through `Context.state`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Setting {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub placeholder: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<SettingOption>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SettingOption {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Panel {
    None,
    #[default]
    Left,
    Right,
}

fn required_category<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if value.trim().is_empty() {
        return Err(serde::de::Error::custom("Addon category must not be empty"));
    }
    Ok(value)
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Presentation {
    #[default]
    Widgets,
    Surface,
}
/// Release metadata shared by publishers, the manager, and local package tools.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Catalog {
    pub schema: u32,
    pub release: String,
    #[serde(default)]
    pub editor_version: String,
    pub packages: Vec<Package>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Package {
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub background_agents: bool,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub publisher: String,
    pub version: String,
    pub protocol: u32,
    #[serde(default)]
    pub editor_version_req: Option<String>,
    pub target: String,
    pub archive: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_release: Option<String>,
    pub size: u64,
    pub sha256: String,
}
impl Catalog {
    pub fn validate(&self) -> Result<(), String> {
        if !matches!(self.schema, 1 | 2)
            || self.release.is_empty()
            || (self.schema == 1 && self.editor_version.is_empty())
        {
            return Err("Unsupported or incomplete addon catalog".into());
        }
        let mut keys = std::collections::HashSet::new();
        for package in &self.packages {
            if self.schema == 2 {
                let req = package
                    .editor_version_req
                    .as_deref()
                    .ok_or("Missing editor compatibility range")?;
                semver::VersionReq::parse(req)
                    .map_err(|e| format!("Invalid editor compatibility range: {e}"))?;
                semver::Version::parse(&package.version).map_err(|e| e.to_string())?;
            }
            if !valid_id(&package.id)
                || package.name.is_empty()
                || package.version.is_empty()
                || package.target.is_empty()
                || package.archive.starts_with('.')
                || package.archive.contains(['/', '\\'])
                || !package.archive.ends_with(".tar.gz")
                || package.size == 0
                || package.size > 256 * 1024 * 1024
                || package.sha256.len() != 64
                || !package.sha256.bytes().all(|b| b.is_ascii_hexdigit())
                || !keys.insert((&package.id, &package.target))
            {
                return Err("Invalid or duplicate addon package metadata".into());
            }
        }
        Ok(())
    }
}
/// Shared by loading, local installation, and remote package selection.
pub fn check_compatibility(
    requirement: Option<&str>,
    protocol: u32,
    editor: &str,
) -> Result<(), String> {
    if protocol != PROTOCOL_VERSION {
        return Err(format!("Requires addon protocol {protocol}"));
    }
    if let Some(requirement) = requirement {
        let range = semver::VersionReq::parse(requirement)
            .map_err(|e| format!("Invalid editor compatibility range: {e}"))?;
        let version = semver::Version::parse(editor).map_err(|e| e.to_string())?;
        if !range.matches(&version) {
            return Err(format!(
                "Requires editor {requirement}; this editor is {editor}"
            ));
        }
    }
    Ok(())
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Credential {
    /// Only this HTTPS origin receives a stored credential.
    pub origin: String,
    /// Only this executable may receive the token via `environment`.
    pub program: String,
    pub environment: String,
    #[serde(default)]
    pub git_origin: Option<String>,
    #[serde(default)]
    pub instructions: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Context {
    /// Non-secret workspace data retained by the host across process restarts.
    #[serde(default)]
    pub persistent_state: Value,
    pub generation: u64,
    pub workspace: Option<PathBuf>,
    pub storage: PathBuf,
    #[serde(default)]
    pub runtime: Option<Runtime>,
    #[serde(default)]
    pub state: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Runtime {
    pub host_workspace: PathBuf,
    pub container_id: String,
    pub workspace_folder: PathBuf,
    pub remote_user: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct View {
    pub generation: u64,
    pub form: String,
    pub title: String,
    #[serde(default)]
    pub busy: bool,
    #[serde(default)]
    pub reveal_detail: bool,
    pub sidebar: Vec<Widget>,
    pub detail: Vec<Widget>,
}

/// Semantic presentation only; addon widgets never embed editor colors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonRole {
    Primary,
    #[default]
    Secondary,
    Quiet,
    Destructive,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ButtonStyle {
    pub role: ButtonRole,
    pub selected: bool,
    pub description: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub badges: Vec<Badge>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Badge {
    pub text: String,
    /// External label color in sRGB. The host chooses readable text and a themed fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<[u8; 3]>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextRole {
    #[default]
    Body,
    Heading,
    Muted,
    Success,
    Warning,
    Error,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowLayout {
    #[default]
    Wrap,
    Stack,
    Card,
    Columns,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InputOptions {
    pub placeholder: String,
    pub help: String,
    pub on_change: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Widget {
    Text {
        text: String,
        #[serde(default)]
        role: TextRole,
    },
    Markdown {
        text: String,
    },
    Button {
        id: String,
        label: String,
        #[serde(default = "yes")]
        enabled: bool,
        #[serde(default)]
        style: ButtonStyle,
    },
    Input {
        id: String,
        label: String,
        value: String,
        #[serde(default)]
        multiline: bool,
        #[serde(default)]
        options: InputOptions,
    },
    Checkbox {
        id: String,
        label: String,
        checked: bool,
    },
    Select {
        id: String,
        label: String,
        value: String,
        options: Vec<(String, String)>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_change: Option<String>,
    },
    Link {
        label: String,
        url: String,
    },
    Row {
        #[serde(default)]
        layout: RowLayout,
        children: Vec<Widget>,
    },
    Separator,
}
fn yes() -> bool {
    true
}
impl Widget {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            role: TextRole::Body,
        }
    }
    pub fn button(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self::Button {
            id: id.into(),
            label: label.into(),
            enabled: true,
            style: ButtonStyle::default(),
        }
    }
    pub fn input(
        id: impl Into<String>,
        label: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        Self::Input {
            id: id.into(),
            label: label.into(),
            value: value.into(),
            multiline: false,
            options: InputOptions::default(),
        }
    }
    pub fn heading(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            role: TextRole::Heading,
        }
    }
    pub fn muted(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            role: TextRole::Muted,
        }
    }
    pub fn status(text: impl Into<String>, role: TextRole) -> Self {
        Self::Text {
            text: text.into(),
            role,
        }
    }
    pub fn row(layout: RowLayout, children: Vec<Self>) -> Self {
        Self::Row { layout, children }
    }
    pub fn styled(mut self, role: ButtonRole) -> Self {
        if let Self::Button { style, .. } = &mut self {
            style.role = role;
        }
        self
    }
    pub fn selected(mut self, selected: bool) -> Self {
        if let Self::Button { style, .. } = &mut self {
            style.selected = selected;
        }
        self
    }
    pub fn description(mut self, description: impl Into<String>) -> Self {
        if let Self::Button { style, .. } = &mut self {
            style.description = description.into();
        }
        self
    }
    pub fn input_options(mut self, placeholder: &str, help: &str, on_change: Option<&str>) -> Self {
        if let Self::Input { options, .. } = &mut self {
            *options = InputOptions {
                placeholder: placeholder.into(),
                help: help.into(),
                on_change: on_change.map(Into::into),
            };
        }
        self
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Action {
    pub generation: u64,
    pub id: String,
    pub values: BTreeMap<String, Value>,
}
impl Action {
    pub fn text(&self, id: &str) -> String {
        self.values
            .get(id)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }
    pub fn checked(&self, id: &str) -> bool {
        self.values
            .get(id)
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Service {
    /// Restricted to Agents: remove a published job and safely forget its worktree.
    RemoveAgentJob {
        id: String,
    },
    /// Restricted to Agents: delete all local jobs and sessions for an issue.
    DeleteAgentIssue {
        id: String,
        group: String,
    },
    /// Restricted to Agents: delete a local issue group after confirming it is closed on GitHub.
    PruneClosedAgentIssue {
        id: String,
        group: String,
    },
    /// Cancel the Agents addon’s outstanding preparation fetch.
    CancelAgentFetch {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        job_id: Option<String>,
    },
    /// Configured background harness; separate from foreground assistant selection.
    AgentSession {
        assistant: String,
        workspace: PathBuf,
        job: String,
        command: AgentSessionCommand,
    },
    /// Queue pages are supplied by GitHub and consumed only by Agents.
    GithubQueue {
        cursor: u16,
    },
    SyncGithubWorkflow,
    PrepareGithubIssue {
        request: AgentRequest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recovery: Option<AgentFailure>,
    },
    GitlabQueue {
        cursor: u16,
    },
    SyncGitlabWorkflow,
    PrepareGitlabIssue {
        request: AgentRequest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recovery: Option<AgentFailure>,
    },
    AgentHarness,
    /// Restricted to the Agents addon; tokens never leave the host.
    AgentFetch {
        owner: String,
        workspace: PathBuf,
        remote: String,
        branch: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        job_id: Option<String>,
    },
    OpenWorkspace {
        path: PathBuf,
    },
    ManageAddons,

    /// Addon-owned isolated issue jobs; credentials stay in host services.
    Agents,
    AgentTaskSummary,
    StartAgent {
        request: AgentRequest,
    },
    AgentGit {
        id: String,
        operation: GitOperation,
    },
    AgentUpdate {
        id: String,
        status: String,
        message: String,
        pr_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkpoint: Option<AgentCheckpoint>,
    },
    /// Installed assistant addons and the capabilities reported by their backends.
    Assistants,
    /// Start a fresh session in another addon using its advertised options.
    StartAssistant {
        addon: String,
        session: AssistantSession,
    },
    /// Argument arrays only; no implicit shell. Missing program has code `missing_tool`.
    Run {
        program: String,
        args: Vec<String>,
        input: Option<String>,
        credential: bool,
    },
    Http {
        method: String,
        url: String,
        body: Option<Value>,
        credential: bool,
    },
    Git {
        operation: GitOperation,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum GitOperation {
    Commit {
        message: String,
    },
    Read {
        args: Vec<String>,
    },
    Fetch {
        remote: String,
        branch: String,
    },
    Checkout {
        branch: String,
        remote: String,
    },
    Push {
        remote: String,
        branch: String,
    },
    /// Push a validated fast-forward repair only if the remote still has the expected head.
    PushRepair {
        remote: String,
        branch: String,
        expected: String,
        url: String,
    },
    /// Fetch the PR base, rebase a validated agent branch, and push it.
    PublishRebased {
        remote: String,
        branch: String,
        base: String,
    },
    DeleteLocal {
        branch: String,
        expected: String,
        base: String,
    },
    DeleteRemote {
        remote: String,
        branch: String,
        expected: String,
    },
    /// Remove a clean agent worktree only at the confirmed merged PR head.
    RemoveWorktree {
        expected: String,
    },
}
impl GitOperation {
    pub fn changes_worktree(&self) -> bool {
        matches!(
            self,
            Self::Checkout { .. } | Self::DeleteLocal { .. } | Self::PublishRebased { .. }
        )
    }
    pub fn mutation(&self) -> bool {
        !matches!(self, Self::Read { .. })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServiceCall {
    pub generation: u64,
    pub service: Service,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServiceReply {
    pub ok: bool,
    pub code: String,
    pub output: String,
}
impl ServiceReply {
    pub fn success(output: impl Into<String>) -> Self {
        Self {
            ok: true,
            code: String::new(),
            output: output.into(),
        }
    }
    pub fn error(code: &str, output: impl Into<String>) -> Self {
        Self {
            ok: false,
            code: code.into(),
            output: output.into(),
        }
    }
    pub fn result(self) -> Result<String, String> {
        if self.ok {
            Ok(self.output)
        } else {
            Err(self.output)
        }
    }
}

/// JSON-RPC 2.0, one bounded JSON object per line. No binary/egui/Rust ABI crosses this boundary.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    pub jsonrpc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
}
impl Message {
    pub fn notification(method: &str, params: impl Serialize) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id: None,
            method: Some(method.into()),
            params: Some(serde_json::to_value(params).unwrap()),
            result: None,
            error: None,
        }
    }
    pub fn response(id: u64, result: impl Serialize) -> Self {
        Self {
            id: Some(id),
            method: None,
            params: None,
            result: Some(serde_json::to_value(result).unwrap()),
            ..Self::notification("", ())
        }
    }
    pub fn request(id: u64, method: &str, params: impl Serialize) -> Self {
        Self {
            id: Some(id),
            ..Self::notification(method, params)
        }
    }
}
pub fn read_message(reader: &mut impl BufRead) -> io::Result<Option<Message>> {
    let mut bytes = Vec::new();
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return if bytes.is_empty() {
                Ok(None)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Incomplete addon message",
                ))
            };
        }
        let count = chunk
            .iter()
            .position(|c| *c == b'\n')
            .map_or(chunk.len(), |i| i + 1);
        if bytes.len() + count > MAX_MESSAGE {
            return Err(io::Error::other("Addon message exceeds size limit"));
        }
        let done = chunk[count - 1] == b'\n';
        bytes.extend_from_slice(&chunk[..count]);
        reader.consume(count);
        if done {
            break;
        }
    }
    let message: Message = serde_json::from_slice(&bytes)?;
    if message.jsonrpc != "2.0" {
        return Err(io::Error::other("Unsupported JSON-RPC version"));
    }
    Ok(Some(message))
}
pub fn write_message(writer: &mut impl Write, message: &Message) -> io::Result<()> {
    let bytes = serde_json::to_vec(message)?;
    if bytes.len() >= MAX_MESSAGE {
        return Err(io::Error::other("Addon message exceeds size limit"));
    }
    writer.write_all(&bytes)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

pub struct Connection<R, W> {
    reader: R,
    writer: W,
    queued: VecDeque<Message>,
    next_id: u64,
}
impl<R: BufRead, W: Write> Connection<R, W> {
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader,
            writer,
            queued: VecDeque::new(),
            next_id: 1,
        }
    }
    pub fn receive(&mut self) -> io::Result<Option<Message>> {
        if let Some(message) = self.queued.pop_front() {
            return Ok(Some(message));
        }
        read_message(&mut self.reader)
    }
    pub fn send(&mut self, message: Message) -> io::Result<()> {
        write_message(&mut self.writer, &message)
    }
    pub fn view(&mut self, view: &View) -> io::Result<()> {
        self.send(Message::notification("view.update", view))
    }
    pub fn call(&mut self, generation: u64, service: Service) -> io::Result<ServiceReply> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(Message::request(
            id,
            "host.call",
            ServiceCall {
                generation,
                service,
            },
        ))?;
        loop {
            let message = read_message(&mut self.reader)?
                .ok_or_else(|| io::Error::other("Editor disconnected"))?;
            if message.id == Some(id) && message.method.is_none() {
                return serde_json::from_value(message.result.unwrap_or_else(
                    || json!({"ok":false,"code":"protocol","output":"Invalid host reply"}),
                ))
                .map_err(io::Error::other);
            }
            if self.queued.len() >= 128 {
                return Err(io::Error::other("Too many pending addon events"));
            }
            self.queued.push_back(message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn manifest_category_is_required_and_nonempty() {
        let mut value = json!({"id":"tool","name":"Tool","version":"1","protocol":1,"executable":"program","icon":"icon.png"});
        assert!(serde_json::from_value::<Manifest>(value.clone()).is_err());
        value["category"] = json!("  ");
        assert!(serde_json::from_value::<Manifest>(value.clone()).is_err());
        value["category"] = json!("IA Harness");
        assert_eq!(
            serde_json::from_value::<Manifest>(value).unwrap().category,
            "IA Harness"
        );
    }
    #[test]
    fn manifest_text_settings_are_optional_and_round_trip() {
        let mut legacy = json!({"category":"Test","id":"fixture","name":"Fixture","version":"1","protocol":1,"executable":"program","icon":"icon.png"});
        let manifest: Manifest = serde_json::from_value(legacy.clone()).unwrap();
        assert!(manifest.settings.is_empty());
        legacy["settings"] = json!([{"key":"binary_path","label":"Binary"}]);
        let manifest: Manifest = serde_json::from_value(legacy).unwrap();
        assert_eq!(manifest.settings[0].key, "binary_path");
        assert!(manifest.settings[0].description.is_empty());
        let restored: Manifest =
            serde_json::from_value(serde_json::to_value(manifest).unwrap()).unwrap();
        assert_eq!(restored.settings[0].label, "Binary");
    }

    #[test]
    fn editor_range_boundaries_and_legacy_protocol_compatibility() {
        for version in ["0.4.8", "0.4.9", "0.4.99"] {
            assert!(check_compatibility(Some(">=0.4.8, <0.5.0"), 1, version).is_ok());
        }
        for version in ["0.4.7", "0.5.0", "0.5.0-rc.1"] {
            assert!(check_compatibility(Some(">=0.4.8, <0.5.0"), 1, version).is_err());
        }
        assert!(check_compatibility(Some("bad range"), 1, "0.4.8").is_err());
        assert!(check_compatibility(Some("*"), 99, "0.4.8").is_err());
        assert!(check_compatibility(None, 1, "0.4.8").is_ok());
    }

    #[test]
    fn catalog_rejects_duplicate_packages_and_unsafe_archive_names() {
        let package = Package {
            category: String::new(),
            background_agents: false,
            id: "example".into(),
            name: "Example".into(),
            description: String::new(),
            publisher: String::new(),
            version: "1.0.0".into(),
            protocol: 1,
            editor_version_req: None,
            target: "linux".into(),
            archive: "example.tar.gz".into(),
            source_release: None,
            size: 1,
            sha256: "a".repeat(64),
        };
        let mut catalog = Catalog {
            schema: 1,
            release: "v1".into(),
            editor_version: "1.0.0".into(),
            packages: vec![package.clone()],
        };
        assert!(catalog.validate().is_ok());
        catalog.packages.push(package);
        assert!(catalog.validate().is_err());
        catalog.packages.pop();
        catalog.schema = 2;
        catalog.editor_version.clear();
        assert!(catalog.validate().is_err());
        catalog.packages[0].editor_version_req = Some(">=1.0.0, <2.0.0".into());
        assert!(catalog.validate().is_ok());
        catalog.packages[0].editor_version_req = Some("invalid".into());
        assert!(catalog.validate().is_err());
        catalog.packages[0].editor_version_req = Some("*".into());
        catalog.packages[0].archive = "../bad.tar.gz".into();
        assert!(catalog.validate().is_err());
    }
    #[test]
    fn framing_and_interleaved_events() {
        let mut wire = Vec::new();
        write_message(
            &mut wire,
            &Message::notification("context.changed", Context::default()),
        )
        .unwrap();
        write_message(
            &mut wire,
            &Message::response(1, ServiceReply::success("ok")),
        )
        .unwrap();
        let mut client = Connection::new(io::Cursor::new(wire), Vec::new());
        let reply = client
            .call(
                0,
                Service::Git {
                    operation: GitOperation::Read {
                        args: vec!["status".into()],
                    },
                },
            )
            .unwrap();
        assert_eq!(reply.output, "ok");
        assert_eq!(
            client.receive().unwrap().unwrap().method.as_deref(),
            Some("context.changed")
        );
    }
    #[test]
    fn rejects_truncated_and_oversized_frames() {
        assert!(read_message(&mut io::Cursor::new(b"{")).is_err());
        assert!(read_message(&mut io::Cursor::new(vec![b' '; MAX_MESSAGE + 1])).is_err());
    }
}

#[cfg(test)]
mod presentation_tests {
    use super::*;
    #[test]
    fn legacy_widgets_receive_default_presentation() {
        let button: Widget =
            serde_json::from_str(r#"{"kind":"button","id":"go","label":"Go"}"#).unwrap();
        assert!(matches!(
            button,
            Widget::Button {
                enabled: true,
                style: ButtonStyle {
                    role: ButtonRole::Secondary,
                    selected: false,
                    ..
                },
                ..
            }
        ));
        let row: Widget =
            serde_json::from_str(r#"{"kind":"row","children":[{"kind":"text","text":"hello"}]}"#)
                .unwrap();
        assert!(matches!(
            row,
            Widget::Row {
                layout: RowLayout::Wrap,
                ..
            }
        ));
        let input: Widget =
            serde_json::from_str(r#"{"kind":"input","id":"query","label":"Filter","value":""}"#)
                .unwrap();
        assert!(matches!(
            input,
            Widget::Input {
                options: InputOptions {
                    on_change: None,
                    ..
                },
                ..
            }
        ));
        let widget = Widget::button("go", "Go")
            .styled(ButtonRole::Primary)
            .selected(true)
            .description("Next step");
        let roundtrip: Widget =
            serde_json::from_str(&serde_json::to_string(&widget).unwrap()).unwrap();
        assert!(matches!(
            roundtrip,
            Widget::Button {
                style: ButtonStyle {
                    role: ButtonRole::Primary,
                    selected: true,
                    ..
                },
                ..
            }
        ));
    }
}

pub const ISSUE_PROVIDERS: [&str; 2] = ["github", "gitlab"];

pub fn gitlab_origin_setting() -> String {
    std::env::var("FOCUS_GITLAB_ORIGIN").unwrap_or_else(|_| "https://gitlab.com".into())
}

impl Service {
    pub fn issue_provider(&self) -> Option<&'static str> {
        match self {
            Self::GithubQueue { .. }
            | Self::SyncGithubWorkflow
            | Self::PrepareGithubIssue { .. } => Some("github"),
            Self::GitlabQueue { .. }
            | Self::SyncGitlabWorkflow
            | Self::PrepareGitlabIssue { .. } => Some("gitlab"),
            _ => None,
        }
    }

    pub fn with_issue_provider(self, owner: &str) -> Self {
        match (owner, self) {
            ("gitlab", Self::GithubQueue { cursor }) => Self::GitlabQueue { cursor },
            ("gitlab", Self::SyncGithubWorkflow) => Self::SyncGitlabWorkflow,
            ("gitlab", Self::PrepareGithubIssue { request, recovery }) => {
                Self::PrepareGitlabIssue { request, recovery }
            }
            (_, service) => service,
        }
    }
}
