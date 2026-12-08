use super::{Output, ServerState, SymbolStatus, protocol};
use focus_addon_sdk::{
    Context, Message,
    language::{Packet, Start},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) const MAX_FILE: usize = 1024 * 1024;
const MAX_RESULTS: usize = 20_000;

#[derive(Clone)]
pub(crate) struct Diagnostic {
    pub path: PathBuf,
    pub range: protocol::Range,
    pub severity: u64,
    pub source: String,
    pub message: String,
    pub offsets: Option<(usize, usize)>,
}
#[derive(Clone)]
pub(crate) struct Completion {
    pub label: String,
    pub edits: Value,
    pub cursor: usize,
}
pub(crate) struct Edit {
    pub path: PathBuf,
    pub before: Arc<str>,
    pub after: String,
    pub cursor: usize,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NavigationAction {
    Definition,
    References,
    TypeDefinition,
}
impl NavigationAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Definition => "Go to Definition",
            Self::References => "Find References",
            Self::TypeDefinition => "Go to Type Definition",
        }
    }

    fn capability(self) -> &'static str {
        match self {
            Self::Definition => "definitionProvider",
            Self::References => "referencesProvider",
            Self::TypeDefinition => "typeDefinitionProvider",
        }
    }

    fn method(self) -> &'static str {
        match self {
            Self::Definition => "textDocument/definition",
            Self::References => "textDocument/references",
            Self::TypeDefinition => "textDocument/typeDefinition",
        }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Location {
    pub path: PathBuf,
    pub position: protocol::Position,
}

pub(crate) struct NavigationResult {
    pub action: NavigationAction,
    pub locations: Result<Vec<Location>, String>,
}

struct Document {
    path: PathBuf,
    text: Arc<str>,
    version: u64,
    sent: u64,
    sent_text: Arc<str>,
    dirty: bool,
    save: bool,
    changed: Instant,
}
enum Kind {
    Initialize,
    Symbols,
    Completion(usize),
    Format,
    Navigation(NavigationAction),
}
struct Pending {
    uri: String,
    version: u64,
    kind: Kind,
    started: Instant,
}
pub(crate) struct Provider {
    pub addon: String,
    pub incarnation: u64,
    pub stopped: bool,
    pub generation: u64,
    pub session: u64,
    pub language: String,
    pub context: Context,
    pub output: Output,
    pub diagnostics: BTreeMap<PathBuf, Vec<Diagnostic>>,
    pub completions: Vec<Completion>,
    pub selected: usize,
    pub reveal_completion: bool,
    pub changes: VecDeque<Edit>,
    pub navigation: Option<NavigationResult>,
    pub outgoing: Vec<Message>,
    documents: BTreeMap<String, Document>,
    active: String,
    cursor: usize,
    next_id: u64,
    document_version: u64,
    pending: BTreeMap<u64, Pending>,
    settings: Value,
    capabilities: Value,
    started: Instant,
    activity: Instant,
    completion_due: Option<Instant>,
}
impl Provider {
    pub fn new(addon: String, incarnation: u64, start: Start) -> Self {
        Self {
            addon,
            incarnation,
            stopped: false,
            generation: start.generation,
            session: start.session,
            language: start.language.clone(),
            context: start.context.clone(),
            output: Output {
                status: "Preparing language server…".into(),
                server: ServerState::Starting,
                ..Default::default()
            },
            diagnostics: BTreeMap::new(),
            completions: vec![],
            selected: 0,
            reveal_completion: true,
            changes: VecDeque::new(),
            navigation: None,
            outgoing: vec![Message::notification("lsp.start", start)],
            documents: BTreeMap::new(),
            active: String::new(),
            cursor: 0,
            next_id: 1,
            document_version: 0,
            pending: BTreeMap::new(),
            settings: Value::Null,
            capabilities: Value::Null,
            started: Instant::now(),
            activity: Instant::now(),
            completion_due: None,
        }
    }
    fn is_ready(&self) -> bool {
        self.output.server == ServerState::Ready
    }
    pub fn idle(&self) -> bool {
        self.is_ready() && self.activity.elapsed() >= Duration::from_secs(120)
    }
    pub fn next_wake(&self) -> Duration {
        if self.stopped || self.output.server == ServerState::Failed {
            return Duration::from_secs(120);
        }
        let mut delay = if self.is_ready() {
            Duration::from_secs(120).saturating_sub(self.activity.elapsed())
        } else {
            Duration::from_secs(330).saturating_sub(self.started.elapsed())
        };
        for pending in self.pending.values() {
            delay = delay.min(Duration::from_secs(15).saturating_sub(pending.started.elapsed()));
        }
        if self.is_ready() {
            for doc in self
                .documents
                .values()
                .filter(|d| d.sent != d.version || d.save)
            {
                delay = delay.min(if doc.save || doc.sent == 0 {
                    Duration::ZERO
                } else {
                    Duration::from_millis(500).saturating_sub(doc.changed.elapsed())
                });
            }
            if let Some(due) = self.completion_due {
                delay = delay.min(due.saturating_duration_since(Instant::now()));
            }
        }
        delay.max(Duration::from_millis(1))
    }
    pub fn activate(&mut self) {
        self.activity = Instant::now();
    }
    pub fn saved(&mut self, path: &Path) {
        self.activate();
        let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if let Some(uri) = self.uri(&path) {
            if let Some(doc) = self.documents.get_mut(&uri) {
                doc.save = true;
            }
        }
    }
    pub fn active_diagnostics(&self, text: &str) -> &[Diagnostic] {
        self.documents
            .get(&self.active)
            .filter(|doc| &*doc.text == text)
            .and_then(|doc| self.diagnostics.get(&doc.path))
            .map_or(&[], Vec::as_slice)
    }
    pub fn outline(&self, path: &Path, text: &str) -> Option<&Output> {
        let doc = self.documents.get(&self.active)?;
        (!self.stopped && doc.path == path && &*doc.text == text).then_some(&self.output)
    }
    pub fn stop_message(&self) -> Message {
        Message::notification(
            "lsp.stop",
            json!({"generation":self.generation,"session":self.session}),
        )
    }
    fn wire(&mut self, message: Value) {
        self.outgoing.push(Message::notification(
            "lsp.message",
            Packet {
                generation: self.generation,
                session: self.session,
                message,
            },
        ));
    }
    fn notify(&mut self, method: &str, params: Value) {
        self.wire(json!({"jsonrpc":"2.0","method":method,"params":params}));
    }
    fn request(&mut self, method: &str, params: Value, kind: Kind, uri: String) {
        if self.pending.len() >= 64 {
            self.output.status = "Too many pending language requests; wait or Retry".into();
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let version = self.documents.get(&uri).map_or(0, |d| d.version);
        self.pending.insert(
            id,
            Pending {
                uri,
                version,
                kind,
                started: Instant::now(),
            },
        );
        self.wire(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
    }
    fn uri(&self, path: &Path) -> Option<String> {
        let path = if let Some(runtime) = &self.context.runtime {
            runtime
                .workspace_folder
                .join(path.strip_prefix(&runtime.host_workspace).ok()?)
        } else {
            path.to_path_buf()
        };
        reqwest::Url::from_file_path(path).ok().map(String::from)
    }
    pub fn path(&self, uri: &str) -> Option<PathBuf> {
        let path = reqwest::Url::parse(uri).ok()?.to_file_path().ok()?;
        if let Some(runtime) = &self.context.runtime {
            let relative = path.strip_prefix(&runtime.workspace_folder).ok()?;
            if relative
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return None;
            }
            Some(runtime.host_workspace.join(relative))
        } else {
            Some(path)
        }
    }
    pub fn update(
        &mut self,
        active: &Path,
        cursor: usize,
        documents: Vec<(PathBuf, &str, bool)>,
    ) -> bool {
        let active = self.uri(active).unwrap_or_default();
        let selection_changed = self.active != active || self.cursor != cursor;
        if selection_changed {
            self.cancel_completion();
            self.completions.clear();
            self.completion_due = None;
            self.activity = Instant::now();
        }
        let active_changed = self.active != active;
        let mut invalidate_navigation = active_changed;
        self.active = active;
        self.cursor = cursor;
        let mut active_edited = false;
        let mut wanted = Vec::new();
        for (path, text, dirty) in documents {
            if text.len() > MAX_FILE {
                continue;
            }
            let Some(uri) = self.uri(&path) else {
                continue;
            };
            wanted.push(uri.clone());
            if let Some(doc) = self.documents.get_mut(&uri) {
                if &*doc.text != text {
                    invalidate_navigation = true;
                    doc.text = Arc::from(text);
                    self.document_version += 1;
                    doc.version = self.document_version;
                    doc.changed = Instant::now();
                    self.diagnostics.remove(&path);
                    self.activity = Instant::now();
                    if uri == self.active {
                        active_edited = true;
                        self.completion_due = doc
                            .text
                            .chars()
                            .nth(cursor.saturating_sub(1))
                            .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | ':'))
                            .map(|_| Instant::now() + Duration::from_millis(300));
                    }
                }
                if doc.dirty && !dirty {
                    doc.save = true;
                    self.activity = Instant::now();
                }
                doc.dirty = dirty;
            } else {
                invalidate_navigation = true;
                self.document_version += 1;
                if let Some(diagnostics) = self.diagnostics.get_mut(&path) {
                    let positions = protocol::Positions::new(text);
                    for diagnostic in diagnostics {
                        diagnostic.offsets = positions
                            .offset(diagnostic.range.start)
                            .zip(positions.offset(diagnostic.range.end));
                    }
                }
                self.documents.insert(
                    uri,
                    Document {
                        path,
                        text: Arc::from(text),
                        sent_text: Arc::from(""),
                        version: self.document_version,
                        sent: 0,
                        dirty,
                        save: false,
                        changed: Instant::now(),
                    },
                );
                self.activity = Instant::now();
            }
        }
        if active_edited {
            self.cancel_completion();
            self.completions.clear();
        }
        if active_changed
            || active_edited
            || self.documents.contains_key(&self.active) && !wanted.contains(&self.active)
        {
            // Removing the request ID also rejects late replies after A → B → A.
            if let Some(id) = self.pending_symbol_request() {
                self.pending.remove(&id);
                self.notify("$/cancelRequest", json!({"id":id}));
            }
            self.reset_symbols();
        }
        let closed: Vec<_> = self
            .documents
            .keys()
            .filter(|u| !wanted.contains(u))
            .cloned()
            .collect();
        if invalidate_navigation || !closed.is_empty() {
            self.cancel_navigation();
        }
        for uri in closed {
            let ids: Vec<_> = self
                .pending
                .iter()
                .filter(|(_, p)| p.uri == uri)
                .map(|(id, _)| *id)
                .collect();
            for id in ids {
                self.pending.remove(&id);
                self.notify("$/cancelRequest", json!({"id":id}));
            }
            if let Some(doc) = self.documents.remove(&uri) {
                self.diagnostics.remove(&doc.path);
                if self.is_ready() && doc.sent > 0 {
                    self.notify("textDocument/didClose", json!({"textDocument":{"uri":uri}}));
                }
            }
        }
        self.output.version = self
            .documents
            .get(&self.active)
            .map_or(0, |doc| doc.version);
        active_changed
    }
    fn pending_symbol_request(&self) -> Option<u64> {
        self.pending
            .iter()
            .find_map(|(&id, p)| matches!(p.kind, Kind::Symbols).then_some(id))
    }
    fn reset_symbols(&mut self) {
        self.output.symbols = Default::default();
        self.output.symbol_status = if !self.is_ready() {
            SymbolStatus::Unavailable
        } else if enabled(&self.capabilities["documentSymbolProvider"]) {
            SymbolStatus::Loading
        } else {
            SymbolStatus::Unsupported
        };
    }
    fn synchronize(&mut self, uri: &str) {
        if !self.is_ready() {
            return;
        }
        let Some(doc) = self.documents.get_mut(uri) else {
            return;
        };
        let previous = doc.sent;
        let version = doc.version;
        let text = doc.text.clone();
        let save = doc.save;
        let old_text = doc.sent_text.clone();
        doc.sent_text = text.clone();
        doc.sent = version;
        doc.save = false;
        if previous == 0 {
            self.notify("textDocument/didOpen", json!({"textDocument":{"uri":uri,"languageId":self.language,"version":version,"text":&*text}}));
        } else if previous != version {
            let sync = &self.capabilities["textDocumentSync"];
            let incremental = sync.as_u64().or_else(|| sync["change"].as_u64()) == Some(2);
            let change = if incremental {
                protocol::change(&old_text, &text)
            } else {
                json!({"text":&*text})
            };
            self.notify(
                "textDocument/didChange",
                json!({"textDocument":{"uri":uri,"version":version},"contentChanges":[change]}),
            );
        }
        if save {
            self.notify(
                "textDocument/didSave",
                json!({"textDocument":{"uri":uri},"text":&*text}),
            );
        }
    }
    pub fn tick(&mut self) {
        if self.stopped || self.output.server == ServerState::Failed {
            return;
        }
        if !self.is_ready() && self.started.elapsed() > Duration::from_secs(330) {
            self.fail("Language server startup timed out; Retry");
            return;
        }
        let expired: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, p)| p.started.elapsed() > Duration::from_secs(15))
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            match self.pending.remove(&id).map(|p| p.kind) {
                Some(Kind::Initialize) => {
                    self.fail("Language server initialization timed out; Retry");
                    return;
                }
                Some(Kind::Symbols) => self.output.symbol_status = SymbolStatus::Failed,
                Some(Kind::Navigation(action)) => {
                    self.navigation = Some(NavigationResult {
                        action,
                        locations: Err("Language server request timed out".into()),
                    });
                }
                _ => self.output.status = "Language request timed out; Retry".into(),
            }
            self.notify("$/cancelRequest", json!({"id":id}));
        }
        if !self.is_ready() {
            return;
        }
        let due: Vec<_> = self
            .documents
            .iter()
            .filter(|(_, d)| {
                d.sent == 0
                    || d.save
                    || d.sent != d.version && d.changed.elapsed() >= Duration::from_millis(500)
            })
            .map(|(u, _)| u.clone())
            .collect();
        for uri in due {
            self.synchronize(&uri);
        }
        if self.output.symbol_status == SymbolStatus::Loading
            && self.pending_symbol_request().is_none()
            && self
                .documents
                .get(&self.active)
                .is_some_and(|doc| doc.sent == doc.version)
        {
            let uri = self.active.clone();
            self.request(
                "textDocument/documentSymbol",
                json!({"textDocument":{"uri":uri}}),
                Kind::Symbols,
                uri,
            );
        }
        if self.completion_due.is_some_and(|due| Instant::now() >= due) {
            self.completion_due = None;
            self.complete();
        }
    }
    fn cancel_completion(&mut self) {
        let ids: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, p)| matches!(p.kind, Kind::Completion(_)))
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.pending.remove(&id);
            self.notify("$/cancelRequest", json!({"id":id}));
        }
    }
    pub fn dismiss_completion(&mut self) {
        self.cancel_completion();
        self.completions.clear();
        self.completion_due = None;
    }
    pub fn complete(&mut self) {
        self.completion_due = None;
        if !self.is_ready() || !enabled(&self.capabilities["completionProvider"]) {
            return;
        }
        self.activate();
        self.cancel_completion();
        let uri = self.active.clone();
        self.synchronize(&uri);
        if let Some(doc) = self.documents.get(&uri) {
            let position = protocol::position(&doc.text, self.cursor);
            self.request(
                "textDocument/completion",
                json!({"textDocument":{"uri":uri},"position":position,"context":{"triggerKind":1}}),
                Kind::Completion(self.cursor),
                uri,
            );
        }
    }
    pub fn format(&mut self, tab_size: usize, insert_spaces: bool) {
        if !self.is_ready() {
            return;
        }
        if !enabled(&self.capabilities["documentFormattingProvider"]) {
            self.output.status = "This language server does not provide formatting".into();
            return;
        }
        self.activate();
        let uri = self.active.clone();
        self.synchronize(&uri);
        self.request(
            "textDocument/formatting",
            json!({"textDocument":{"uri":uri},"options":{"tabSize":tab_size,"insertSpaces":insert_spaces}}),
            Kind::Format,
            uri,
        );
    }
    pub fn navigation_unavailable(&self, action: NavigationAction) -> Option<&str> {
        if !self.is_ready() {
            Some(&self.output.status)
        } else if !enabled(&self.capabilities[action.capability()]) {
            Some("The language server does not advertise this capability")
        } else if !self.documents.contains_key(&self.active) {
            Some("The active file is not tracked by the language server")
        } else {
            None
        }
    }
    pub fn navigate(&mut self, action: NavigationAction) -> Result<(), String> {
        if let Some(reason) = self.navigation_unavailable(action) {
            return Err(reason.into());
        }
        self.activate();
        self.cancel_navigation();
        if self.pending.len() >= 64 {
            return Err("Too many pending language requests".into());
        }
        // Cross-file analysis must see pending edits in other open buffers too.
        let unsent: Vec<_> = self
            .documents
            .iter()
            .filter(|(_, doc)| doc.sent != doc.version)
            .map(|(uri, _)| uri.clone())
            .collect();
        for uri in unsent {
            self.synchronize(&uri);
        }
        let uri = self.active.clone();
        let position = protocol::position(&self.documents[&uri].text, self.cursor);
        let mut params = json!({"textDocument":{"uri":uri},"position":position});
        if action == NavigationAction::References {
            params["context"] = json!({"includeDeclaration":false});
        }
        self.request(action.method(), params, Kind::Navigation(action), uri);
        Ok(())
    }
    fn cancel_navigation(&mut self) {
        self.navigation = None;
        if let Some((&id, _)) = self
            .pending
            .iter()
            .find(|(_, p)| matches!(p.kind, Kind::Navigation(_)))
        {
            self.pending.remove(&id);
            self.notify("$/cancelRequest", json!({"id":id}));
        }
    }
    fn navigation_locations(&self, value: &Value) -> Result<Vec<Location>, String> {
        if value.is_null() {
            return Ok(Vec::new());
        }
        let items = value
            .as_array()
            .map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
        let mut locations: Vec<_> = items
            .iter()
            .take(MAX_RESULTS)
            .filter_map(|item| {
                let (uri, start) = if let Some(uri) = item["targetUri"].as_str() {
                    (uri, &item["targetSelectionRange"]["start"])
                } else {
                    (item["uri"].as_str()?, &item["range"]["start"])
                };
                Some(Location {
                    path: self.path(uri)?,
                    position: serde_json::from_value(start.clone()).ok()?,
                })
            })
            .collect();
        locations.sort_unstable();
        locations.dedup();
        if !items.is_empty() && locations.is_empty() {
            Err("The server returned no locations accessible in this workspace".into())
        } else {
            Ok(locations)
        }
    }
    pub fn accept_completion(&mut self, index: usize) {
        let Some(completion) = self.completions.get(index) else {
            return;
        };
        let Some(doc) = self.documents.get(&self.active) else {
            return;
        };
        if let Ok(after) = apply_edits(&doc.text, &completion.edits) {
            self.changes.push_back(Edit {
                path: doc.path.clone(),
                before: doc.text.clone(),
                after,
                cursor: completion.cursor,
            });
        }
        self.dismiss_completion();
    }
    pub fn fail(&mut self, error: &str) {
        if self.output.server != ServerState::Failed {
            self.outgoing.push(self.stop_message());
        }
        self.output = Output {
            status: error.into(),
            server: ServerState::Failed,
            ..Default::default()
        };
        self.diagnostics.clear();
        self.navigation = None;
        self.dismiss_completion();
        self.pending.clear();
    }
    pub fn event(&mut self, message: Message) {
        let p = message.params.unwrap_or_default();
        if p["generation"] != self.generation || p["session"] != self.session {
            return;
        }
        if self.stopped || self.output.server == ServerState::Failed {
            return;
        }
        match message.method.as_deref() {
            Some("lsp.status") => {
                self.started = Instant::now();
                let status = p["status"].as_str().unwrap_or_default();
                if p["failed"] == true {
                    self.fail(status);
                } else if !self.is_ready() {
                    self.output.status = status.into();
                }
            }
            Some("lsp.started") => {
                self.output.status = "Initializing language server…".into();
                self.settings = p["settings"].clone();
                let root = self
                    .context
                    .runtime
                    .as_ref()
                    .map(|r| r.workspace_folder.clone())
                    .or(self.context.workspace.clone());
                let root_uri = root
                    .and_then(|p| reqwest::Url::from_directory_path(p).ok())
                    .map(String::from);
                let params = json!({"processId":null,"rootUri":root_uri,"workspaceFolders":root_uri.as_ref().map(|uri|vec![json!({"uri":uri,"name":"workspace"})]),"capabilities":{"general":{"positionEncodings":["utf-16"]},"workspace":{"configuration":true},"textDocument":{"synchronization":{"didSave":true},"documentSymbol":{"hierarchicalDocumentSymbolSupport":true},"publishDiagnostics":{"versionSupport":true},"completion":{"completionItem":{"snippetSupport":false,"insertReplaceSupport":true}},"definition":{"linkSupport":true},"typeDefinition":{"linkSupport":true}}},"initializationOptions":p.get("initialization_options").unwrap_or(&self.settings)});
                self.request("initialize", params, Kind::Initialize, String::new());
            }
            Some("lsp.message") => self.receive(p["message"].clone()),
            _ => {}
        }
    }
    fn receive(&mut self, message: Value) {
        if let Some(method) = message["method"].as_str() {
            if method == "textDocument/publishDiagnostics" {
                self.diagnose(&message["params"]);
                return;
            }
            if message.get("id").is_none() {
                return;
            }
            let result = match method {
                "workspace/configuration" => Value::Array(
                    message["params"]["items"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|item| {
                            let section = item["section"].as_str().unwrap_or("");
                            if section.is_empty() {
                                return self.settings.clone();
                            }
                            section
                                .split('.')
                                .fold(&self.settings, |v, k| &v[k])
                                .clone()
                        })
                        .collect(),
                ),
                "window/workDoneProgress/create" => Value::Null,
                _ => {
                    self.wire(json!({"jsonrpc":"2.0","id":message["id"],"error":{"code":-32601,"message":"Unsupported client method"}}));
                    return;
                }
            };
            self.wire(json!({"jsonrpc":"2.0","id":message["id"],"result":result}));
            return;
        }
        let Some(id) = message["id"].as_u64() else {
            return;
        };
        let Some(pending) = self.pending.remove(&id) else {
            return;
        };
        if matches!(pending.kind, Kind::Symbols)
            && (pending.uri != self.active
                || !self
                    .documents
                    .get(&pending.uri)
                    .is_some_and(|doc| doc.version == pending.version))
        {
            return;
        }
        if let Some(error) = message.get("error") {
            let error = error["message"]
                .as_str()
                .unwrap_or("Language request failed");
            match pending.kind {
                Kind::Initialize => {
                    self.fail(&format!("Language server initialization failed: {error}"))
                }
                Kind::Navigation(action) => {
                    self.navigation = Some(NavigationResult {
                        action,
                        locations: Err(error.into()),
                    })
                }
                _ => self.output.status = error.into(),
            }
            if matches!(pending.kind, Kind::Symbols) {
                self.output.symbol_status = SymbolStatus::Failed;
            }
            return;
        }
        let result = &message["result"];
        if matches!(pending.kind, Kind::Initialize) {
            self.capabilities = result["capabilities"].clone();
            if self.capabilities["positionEncoding"]
                .as_str()
                .is_some_and(|s| s != "utf-16")
            {
                self.fail("Unsupported server position encoding");
                return;
            }
            let sync = &self.capabilities["textDocumentSync"];
            if !matches!(
                sync.as_u64().or_else(|| sync["change"].as_u64()),
                Some(1 | 2)
            ) {
                self.fail("Language server does not support document synchronization");
                return;
            }
            self.output.server = ServerState::Ready;
            self.reset_symbols();
            self.output.status.clear();
            self.activate();
            self.notify("initialized", json!({}));
            let settings = self.settings.clone();
            self.notify(
                "workspace/didChangeConfiguration",
                json!({"settings":settings}),
            );
            return;
        }
        let Some(doc) = self.documents.get(&pending.uri) else {
            return;
        };
        if doc.version != pending.version {
            return;
        }
        match pending.kind {
            Kind::Symbols => match protocol::symbols(result, &doc.text, &pending.uri) {
                Ok(symbols) => {
                    self.output.symbols = Arc::new(symbols);
                    self.output.symbol_status = SymbolStatus::Ready;
                }
                Err(error) => {
                    self.output.status = error;
                    self.output.symbol_status = SymbolStatus::Failed;
                }
            },
            Kind::Completion(cursor) if pending.uri == self.active && cursor == self.cursor => {
                self.completions = completion_items(result, &doc.text, cursor);
                self.selected = 0;
                self.reveal_completion = true;
            }
            Kind::Format => match apply_edits(&doc.text, result) {
                Ok(after) => self.changes.push_back(Edit {
                    path: doc.path.clone(),
                    before: doc.text.clone(),
                    after,
                    cursor: self.cursor,
                }),
                Err(error) => self.output.status = error,
            },
            Kind::Navigation(action) if pending.uri == self.active => {
                self.navigation = Some(NavigationResult {
                    action,
                    locations: self.navigation_locations(result),
                });
            }
            _ => {}
        }
    }
    fn diagnose(&mut self, p: &Value) {
        if !self.is_ready() {
            return;
        }
        let Some(uri) = p["uri"].as_str() else {
            return;
        };
        let Some(path) = self.path(uri) else {
            return;
        };
        let doc = self.uri(&path).and_then(|uri| self.documents.get(&uri));
        // Some servers (including pylsp) omit versions even for unsaved buffers.
        // Reject publications when we know the server analyzed an older snapshot.
        if doc.is_some_and(|doc| doc.sent != doc.version)
            || p["version"]
                .as_u64()
                .is_some_and(|version| doc.is_some_and(|doc| version != doc.version))
        {
            return;
        }
        let other_count: usize = self
            .diagnostics
            .iter()
            .filter(|(p, _)| **p != path)
            .map(|(_, d)| d.len())
            .sum();
        let positions = doc.map(|d| protocol::Positions::new(&d.text));
        let diagnostics: Vec<Diagnostic> = p["diagnostics"]
            .as_array()
            .into_iter()
            .flatten()
            .take(MAX_RESULTS.saturating_sub(other_count))
            .filter_map(|v| {
                let range: protocol::Range = serde_json::from_value(v["range"].clone()).ok()?;
                let offsets = positions
                    .as_ref()
                    .and_then(|p| Some((p.offset(range.start)?, p.offset(range.end)?)))
                    .filter(|(start, end)| start <= end);
                Some(Diagnostic {
                    path: path.clone(),
                    range,
                    severity: v["severity"].as_u64().unwrap_or(1),
                    source: v["source"].as_str().unwrap_or("").into(),
                    message: v["message"].as_str()?.chars().take(8192).collect(),
                    offsets,
                })
            })
            .collect();
        if diagnostics.is_empty() {
            self.diagnostics.remove(&path);
        } else {
            self.diagnostics.insert(path, diagnostics);
        }
    }
}
fn enabled(value: &Value) -> bool {
    value == true || value.is_object()
}

pub(crate) fn apply_edits(text: &str, edits: &Value) -> Result<String, String> {
    if edits.is_null() {
        return Ok(text.into());
    }
    let edits = edits.as_array().ok_or("Invalid formatting edits")?;
    if edits.len() > MAX_RESULTS {
        return Err("Too many text edits".into());
    }
    let positions = protocol::Positions::new(text);
    let mut bytes: Vec<_> = text.char_indices().map(|(i, _)| i).collect();
    bytes.push(text.len());
    let mut ranges = Vec::new();
    for edit in edits {
        let range: protocol::Range =
            serde_json::from_value(edit["range"].clone()).map_err(|_| "Invalid text edit range")?;
        let start = positions
            .offset(range.start)
            .ok_or("Invalid text edit position")?;
        let end = positions
            .offset(range.end)
            .ok_or("Invalid text edit position")?;
        if start > end {
            return Err("Reversed text edit range".into());
        }
        ranges.push((
            bytes[start],
            bytes[end],
            edit["newText"].as_str().ok_or("Missing edit text")?,
        ));
    }
    ranges.sort_by_key(|(s, e, _)| (*s, *e));
    if ranges
        .windows(2)
        .any(|w| w[0].1 > w[1].0 || w[0].0 == w[1].0)
    {
        return Err("Overlapping text edits".into());
    }
    let size = text.len() as isize
        + ranges
            .iter()
            .map(|(s, e, r)| r.len() as isize - (*e - *s) as isize)
            .sum::<isize>();
    if size < 0 || size as usize > MAX_FILE {
        return Err("Edited document exceeds 1 MiB".into());
    }
    let mut result = String::with_capacity(size as usize);
    let mut offset = 0;
    for (start, end, replacement) in ranges {
        result.push_str(&text[offset..start]);
        result.push_str(replacement);
        offset = end;
    }
    result.push_str(&text[offset..]);
    Ok(result)
}

fn completion_items(value: &Value, text: &str, cursor: usize) -> Vec<Completion> {
    let items = value.as_array().or_else(|| value["items"].as_array());
    let positions = protocol::Positions::new(text);
    let start = cursor.saturating_sub(
        text.chars()
            .take(cursor)
            .collect::<Vec<_>>()
            .iter()
            .rev()
            .take_while(|c| c.is_alphanumeric() || **c == '_')
            .count(),
    );
    let prefix = text
        .chars()
        .skip(start)
        .take(cursor - start)
        .collect::<String>()
        .to_lowercase();
    items.into_iter().flatten().filter(|item|item["filterText"].as_str().or_else(||item["label"].as_str()).is_some_and(|label|label.to_lowercase().starts_with(&prefix))).take(200).filter_map(|item| {
        if item["insertTextFormat"] == 2 { return None; }
        let label = item["label"].as_str()?.to_string();
        let mut edit = item["textEdit"].clone();
        if edit.is_null() { edit = json!({"range":{"start":protocol::position(text,start),"end":protocol::position(text,cursor)},"newText":item["insertText"].as_str().unwrap_or(&label)}); }
        if edit["range"].is_null() { edit["range"] = edit["replace"].clone(); }
        let range:protocol::Range = serde_json::from_value(edit["range"].clone()).ok()?;
        let target = positions.offset(range.start)? + edit["newText"].as_str()?.chars().count();
        let mut edits = vec![edit];
        if let Some(extra) = item["additionalTextEdits"].as_array() { edits.extend(extra.iter().cloned()); }
        // Additional imports before the primary insertion shift the final caret.
        let mut delta = 0isize;
        for extra in edits.iter().skip(1) {
            let r:protocol::Range = serde_json::from_value(extra["range"].clone()).ok()?;
            let a=positions.offset(r.start)?; let b=positions.offset(r.end)?;
            if a < positions.offset(range.start)? { delta += extra["newText"].as_str()?.chars().count() as isize - (b-a) as isize; }
        }
        let edits = Value::Array(edits);
        Some(Completion { label, edits, cursor:target.saturating_add_signed(delta) })
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_edits_are_atomic_and_reject_overlap() {
        let edits = json!([{"range":{"start":{"line":0,"character":2},"end":{"line":0,"character":3}},"newText":"ok"}]);
        assert_eq!(apply_edits("🦀x", &edits).unwrap(), "🦀ok");
        assert!(apply_edits("🦀x", &json!([edits[0], edits[0]])).is_err());
        assert!(apply_edits("🦀x",&json!([{"range":{"start":{"line":0,"character":1},"end":{"line":0,"character":2}},"newText":"bad"}])).is_err());
    }
    #[test]
    fn completion_applies_additional_imports_and_positions_caret() {
        let items = json!([{"label":"print","textEdit":{"range":{"start":{"line":1,"character":0},"end":{"line":1,"character":2}},"newText":"print"},"additionalTextEdits":[{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":0}},"newText":"import os\n"}]}]);
        let result = completion_items(&items, "# hi\npr", 7);
        assert_eq!(result.len(), 1);
        assert_eq!(
            apply_edits("# hi\npr", &result[0].edits).unwrap(),
            "import os\n# hi\nprint"
        );
        assert_eq!(result[0].cursor, 20);
    }
    fn new_provider(runtime: Option<focus_addon_sdk::Runtime>) -> Provider {
        Provider::new(
            "fixture".into(),
            4,
            Start {
                generation: 7,
                session: 9,
                language: "python".into(),
                context: Context {
                    generation: 7,
                    workspace: Some("/workspace".into()),
                    runtime,
                    ..Default::default()
                },
                command: None,
                args: vec![],
            },
        )
    }
    fn provider() -> Provider {
        provider_with_symbol_capability(json!(true))
    }
    fn provider_with_symbol_capability(capability: Value) -> Provider {
        let mut p = new_provider(None);
        p.update(
            Path::new("/workspace/a.py"),
            2,
            vec![
                ("/workspace/a.py".into(), "pr".into(), false),
                ("/workspace/b.py".into(), "unsaved = 1".into(), true),
            ],
        );
        p.event(Message::notification(
            "lsp.started",
            json!({"generation":7,"session":9,"settings":{}}),
        ));
        p.receive(json!({"jsonrpc":"2.0","id":1,"result":{"capabilities":{"positionEncoding":"utf-16","textDocumentSync":{"change":2,"save":true},"completionProvider":{},"documentFormattingProvider":true,"documentSymbolProvider":capability}}}));
        p.tick();
        p
    }
    fn wire(p: &mut Provider) -> Vec<Value> {
        std::mem::take(&mut p.outgoing)
            .into_iter()
            .filter(|m| m.method.as_deref() == Some("lsp.message"))
            .map(|m| m.params.unwrap()["message"].clone())
            .collect()
    }
    fn response(p: &mut Provider, method: &str, result: Value) {
        let messages = wire(p);
        let id = messages
            .iter()
            .rev()
            .find(|m| m["method"] == method)
            .unwrap()["id"]
            .clone();
        p.receive(json!({"jsonrpc":"2.0","id":id,"result":result}));
    }
    #[test]
    fn navigation_flushes_unsaved_buffers_and_maps_container_locations() {
        let mut p = new_provider(Some(focus_addon_sdk::Runtime {
            host_workspace: "/workspace".into(),
            container_id: "fixture".into(),
            workspace_folder: "/container/project".into(),
            remote_user: None,
        }));
        p.event(Message::notification(
            "lsp.started",
            json!({"generation":7,"session":9,"settings":{}}),
        ));
        let initialize = wire(&mut p).pop().unwrap();
        assert_eq!(
            initialize["params"]["workspaceFolders"][0]["uri"],
            "file:///container/project/"
        );
        p.receive(json!({"id":initialize["id"],"result":{"capabilities":{
            "textDocumentSync":1, "definitionProvider":true,
            "referencesProvider":{}, "typeDefinitionProvider":{}
        }}}));
        let source = Path::new("/workspace/a.py");
        let documents = |source_text, target_text| {
            vec![
                (source.to_path_buf(), source_text, true),
                ("/workspace/b.py".into(), target_text, true),
            ]
        };
        p.update(
            source,
            0,
            documents("from b import make", "def make(): pass"),
        );
        p.tick();
        wire(&mut p);
        p.update(
            source,
            3,
            documents("🦀 make()", "def make(): return Greeter()"),
        );
        p.navigate(NavigationAction::Definition).unwrap();
        let wire_messages = wire(&mut p);
        let request = wire_messages.last().unwrap();
        assert_eq!(request["method"], "textDocument/definition");
        assert_eq!(
            request["params"]["textDocument"]["uri"],
            "file:///container/project/a.py"
        );
        assert_eq!(request["params"]["position"]["character"], 4);
        let changes = &wire_messages[..wire_messages.len() - 1];
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0]["method"], "textDocument/didChange");
        assert_eq!(
            changes[0]["params"]["contentChanges"][0]["text"],
            "🦀 make()"
        );
        assert_eq!(
            changes[1]["params"]["contentChanges"][0]["text"],
            "def make(): return Greeter()"
        );
        let position = json!({"line":3,"character":4});
        let link = json!({
            "targetUri":"file:///container/project/b.py",
            "targetRange":{"start":{"line":3,"character":0}},
            "targetSelectionRange":{"start":position}
        });
        p.receive(json!({"id":request["id"],"result":[link, link, {
            "uri":"file:///outside/project/b.py","range":{"start":position}
        }]}));
        let result = p.navigation.take().unwrap().locations.unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].path, Path::new("/workspace/b.py"));
        assert_eq!(result[0].position.character, 4);

        p.navigate(NavigationAction::References).unwrap();
        let references = wire(&mut p).pop().unwrap();
        assert_eq!(references["method"], "textDocument/references");
        assert_eq!(references["params"]["context"]["includeDeclaration"], false);
        p.update(
            source,
            3,
            documents("🦀 make()", "def make(): return object()"),
        );
        p.receive(json!({"id":references["id"],"result":[link]}));
        assert!(p.navigation.is_none());

        p.navigate(NavigationAction::TypeDefinition).unwrap();
        response(
            &mut p,
            "textDocument/typeDefinition",
            json!({
                "uri":"file:///container/project/a.py","range":{"start":position}
            }),
        );
        assert_eq!(
            p.navigation.take().unwrap().locations.unwrap()[0].path,
            source
        );
        p.capabilities["typeDefinitionProvider"] = json!(false);
        assert!(p.navigate(NavigationAction::TypeDefinition).is_err());
        assert!(wire(&mut p).is_empty());
    }

    #[test]
    fn server_status_distinguishes_startup_ready_without_diagnostics_and_failure() {
        let mut p = new_provider(None);
        p.update(
            Path::new("/workspace/a.py"),
            0,
            vec![("/workspace/a.py".into(), "pr", false)],
        );
        p.activity -= Duration::from_secs(120);
        assert_eq!(p.output.server, ServerState::Starting);
        assert!(!p.idle());
        p.event(Message::notification(
            "lsp.started",
            json!({"generation":7,"session":9,"settings":{}}),
        ));
        p.receive(json!({"id":1,"result":{"capabilities":{"textDocumentSync":1}}}));
        assert_eq!(p.output.server, ServerState::Ready);
        assert!(!p.idle());
        assert!(p.active_diagnostics("pr").is_empty());
        p.event(Message::notification(
            "lsp.status",
            json!({"generation":7,"session":9,"failed":true,"status":"Cannot use Python interpreter python3"}),
        ));
        assert_eq!(p.output.server, ServerState::Failed);
        assert!(p.output.status.contains("python3"));
        p.activity -= Duration::from_secs(120);
        assert!(!p.idle());
        assert!(p.navigate(NavigationAction::Definition).is_err());
    }
    #[test]
    fn open_buffers_sync_incrementally_and_saves_do_not_poll() {
        let mut p = provider();
        let initial = wire(&mut p);
        assert_eq!(
            initial
                .iter()
                .filter(|m| m["method"] == "textDocument/didOpen")
                .count(),
            2
        );
        assert!(
            initial
                .iter()
                .any(|m| m["params"]["textDocument"]["text"] == "unsaved = 1")
        );
        p.update(
            Path::new("/workspace/a.py"),
            3,
            vec![
                ("/workspace/a.py".into(), "pri".into(), true),
                ("/workspace/b.py".into(), "unsaved = 1".into(), true),
            ],
        );
        p.complete();
        let changed = wire(&mut p);
        let change = changed
            .iter()
            .find(|m| m["method"] == "textDocument/didChange")
            .unwrap();
        assert_eq!(change["params"]["contentChanges"][0]["text"], "i");
        assert!(change["params"]["contentChanges"][0]["range"].is_object());
        p.saved(Path::new("/workspace/a.py"));
        p.tick();
        assert!(
            wire(&mut p)
                .iter()
                .any(|m| m["method"] == "textDocument/didSave")
        );
        p.tick();
        assert!(wire(&mut p).is_empty());
    }
    #[test]
    fn late_completion_cannot_edit_a_new_snapshot_or_closed_document() {
        let mut p = provider();
        wire(&mut p);
        p.complete();
        let id = wire(&mut p)
            .iter()
            .find(|m| m["method"] == "textDocument/completion")
            .unwrap()["id"]
            .clone();
        p.update(
            Path::new("/workspace/a.py"),
            2,
            vec![("/workspace/a.py".into(), "xx".into(), true)],
        );
        p.receive(json!({"jsonrpc":"2.0","id":id,"result":[{"label":"print"}]}));
        assert!(p.completions.is_empty());
        p.complete();
        p.update(
            Path::new("/workspace/b.py"),
            0,
            vec![("/workspace/b.py".into(), "".into(), false)],
        );
        assert!(
            p.pending
                .values()
                .all(|q| q.uri != "file:///workspace/a.py")
        );
    }
    #[test]
    fn diagnostics_replace_clear_and_reject_obsolete_generations() {
        let mut p = provider();
        let diagnostic = json!({"uri":"file:///workspace/a.py","version":1,"diagnostics":[{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":2}},"severity":1,"source":"mypy","message":"wrong type"}]});
        p.diagnose(&diagnostic);
        assert_eq!(
            p.diagnostics[Path::new("/workspace/a.py")][0].offsets,
            Some((0, 2))
        );
        p.event(Message::notification("lsp.message",json!({"generation":6,"session":9,"message":{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":"file:///workspace/a.py","diagnostics":[]}}})));
        assert_eq!(p.diagnostics[Path::new("/workspace/a.py")].len(), 1);
        p.update(
            Path::new("/workspace/a.py"),
            3,
            vec![("/workspace/a.py".into(), "pri".into(), true)],
        );
        assert!(!p.diagnostics.contains_key(Path::new("/workspace/a.py")));
        p.diagnose(&diagnostic);
        assert!(!p.diagnostics.contains_key(Path::new("/workspace/a.py")));
        p.complete();
        let mut current = diagnostic.clone();
        current["version"] = json!(p.output.version);
        p.diagnose(&current);
        assert_eq!(p.diagnostics[Path::new("/workspace/a.py")].len(), 1);
        current.as_object_mut().unwrap().remove("version");
        current["diagnostics"][0]["message"] = json!("unsaved lint");
        p.diagnose(&current);
        assert_eq!(p.active_diagnostics("pri")[0].offsets, Some((0, 2)));
        assert_eq!(p.active_diagnostics("pri")[0].message, "unsaved lint");
        p.diagnose(&json!({"uri":"file:///workspace/a.py","diagnostics":[]}));
        assert!(!p.diagnostics.contains_key(Path::new("/workspace/a.py")));
    }
    #[test]
    fn formatting_is_versioned_and_never_writes_to_disk() {
        let mut p = provider();
        wire(&mut p);
        p.format(4, true);
        response(
            &mut p,
            "textDocument/formatting",
            json!([{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":2}},"newText":"print()"}]),
        );
        let edit = p.changes.pop_front().unwrap();
        assert_eq!(&*edit.before, "pr");
        assert_eq!(edit.after, "print()");
        p.format(4, true);
        let id = wire(&mut p)
            .iter()
            .find(|m| m["method"] == "textDocument/formatting")
            .unwrap()["id"]
            .clone();
        p.update(
            Path::new("/workspace/a.py"),
            3,
            vec![("/workspace/a.py".into(), "new".into(), true)],
        );
        p.receive(json!({"jsonrpc":"2.0","id":id,"result":[]}));
        assert!(p.changes.is_empty());
    }
    #[test]
    fn formatting_uses_effective_indentation_options() {
        let mut p = provider();
        wire(&mut p);
        p.format(6, false);
        let messages = wire(&mut p);
        let request = messages
            .iter()
            .find(|m| m["method"] == "textDocument/formatting")
            .unwrap();
        assert_eq!(
            request["params"]["options"],
            json!({"tabSize":6,"insertSpaces":false})
        );
    }
    #[test]
    fn idle_activity_and_symbol_switching_follow_user_events() {
        let mut p = provider();
        p.activity = Instant::now() - Duration::from_secs(121);
        p.update(
            Path::new("/workspace/a.py"),
            2,
            vec![
                ("/workspace/a.py".into(), "pr".into(), false),
                ("/workspace/b.py".into(), "unsaved = 1".into(), true),
            ],
        );
        assert!(p.idle());
        p.activate();
        assert!(!p.idle());
        p.update(
            Path::new("/workspace/b.py"),
            0,
            vec![
                ("/workspace/a.py".into(), "pr".into(), false),
                ("/workspace/b.py".into(), "unsaved = 1".into(), true),
            ],
        );
        p.tick();
        wire(&mut p);
        p.update(
            Path::new("/workspace/a.py"),
            2,
            vec![
                ("/workspace/a.py".into(), "pr".into(), false),
                ("/workspace/b.py".into(), "unsaved = 1".into(), true),
            ],
        );
        p.tick();
        assert!(
            wire(&mut p)
                .iter()
                .any(|m| m["method"] == "textDocument/documentSymbol"
                    && m["params"]["textDocument"]["uri"] == "file:///workspace/a.py")
        );
    }

    #[test]
    fn outline_refreshes_unsaved_content_and_ignores_obsolete_replies() {
        let mut p = provider_with_symbol_capability(json!({}));
        let path = Path::new("/workspace/a.py");
        let other = Path::new("/workspace/b.py");
        let update = |p: &mut Provider, active: &Path, text: &str| {
            p.update(
                active,
                0,
                vec![
                    (path.into(), text, true),
                    (other.into(), "unsaved = 1", true),
                ],
            );
            p.tick();
        };
        let result = |name| {
            let range = json!({"start":{"line":0,"character":0},"end":{"line":0,"character":1}});
            json!([{"name":name,"kind":13,"range":range,"selectionRange":range}])
        };
        let revision = p.pending_symbol_request().unwrap();
        wire(&mut p);
        update(&mut p, other, "pr");
        let other_request = p.pending_symbol_request().unwrap();
        update(&mut p, path, "pr");
        let current = p.pending_symbol_request().unwrap();
        for (generation, session, id) in [
            (7, 9, revision),
            (7, 9, other_request),
            (6, 9, current),
            (7, 8, current),
        ] {
            p.event(Message::notification(
                "lsp.message",
                json!({"generation":generation,"session":session,"message":{"id":id,"result":result("stale")}}),
            ));
            assert_eq!(p.output.symbol_status, SymbolStatus::Loading);
        }

        wire(&mut p);
        update(&mut p, path, "after = 2");
        let messages = wire(&mut p);
        assert!(
            messages
                .iter()
                .any(|m| m["method"] == "$/cancelRequest" && m["params"]["id"] == current)
        );
        assert!(p.pending_symbol_request().is_none());
        p.receive(json!({"id":current,"result":result("before")}));
        assert!(p.output.symbols.is_empty());

        p.documents.get_mut(&p.active).unwrap().changed = Instant::now() - Duration::from_secs(1);
        p.tick();
        let messages = wire(&mut p);
        let change = messages
            .iter()
            .position(|m| m["method"] == "textDocument/didChange")
            .unwrap();
        let symbols = messages
            .iter()
            .position(|m| m["method"] == "textDocument/documentSymbol")
            .unwrap();
        assert!(change < symbols);
        assert_eq!(
            messages[change]["params"]["contentChanges"][0]["text"],
            "after = 2"
        );
        p.receive(json!({"id":messages[symbols]["id"],"result":result("after")}));
        assert_eq!(
            p.outline(path, "after = 2").unwrap().symbols[0].name,
            "after"
        );
        assert!(p.outline(path, "newer = 1").is_none());
        assert!(p.outline(other, "unsaved = 1").is_none());

        update(&mut p, other, "after = 2");
        response(&mut p, "textDocument/documentSymbol", Value::Null);
        assert_eq!(p.output.symbol_status, SymbolStatus::Ready);
        assert!(p.output.symbols.is_empty());
    }

    #[test]
    fn outline_is_unavailable_without_symbol_capability() {
        let mut p = provider_with_symbol_capability(json!(false));
        assert_eq!(p.output.symbol_status, SymbolStatus::Unsupported);
        assert!(p.pending_symbol_request().is_none());
        assert!(
            !wire(&mut p)
                .iter()
                .any(|m| m["method"] == "textDocument/documentSymbol")
        );
    }
    #[test]
    fn container_uris_never_leak_host_paths_or_escape_the_mount() {
        let mut p = provider();
        p.context.runtime = Some(focus_addon_sdk::Runtime {
            host_workspace: "/workspace".into(),
            container_id: "test".into(),
            workspace_folder: "/code".into(),
            remote_user: None,
        });
        assert_eq!(
            p.uri(Path::new("/workspace/a.py")).unwrap(),
            "file:///code/a.py"
        );
        assert_eq!(
            p.path("file:///code/a.py").unwrap(),
            Path::new("/workspace/a.py")
        );
        assert!(p.path("file:///code/../etc/passwd").is_none());
        assert!(p.uri(Path::new("/outside/a.py")).is_none());
    }
    #[test]
    fn idle_deadlines_do_not_request_continuous_repaints_and_failures_stop_once() {
        let mut p = provider();
        response(&mut p, "textDocument/documentSymbol", json!([]));
        assert!(p.next_wake() > Duration::from_secs(10));
        p.update(
            Path::new("/workspace/a.py"),
            3,
            vec![("/workspace/a.py".into(), "pri".into(), true)],
        );
        assert!(p.next_wake() <= Duration::from_millis(500));
        p.fail("server failed");
        p.fail("server still failed");
        assert_eq!(
            p.outgoing
                .iter()
                .filter(|m| m.method.as_deref() == Some("lsp.stop"))
                .count(),
            1
        );
        assert!(p.diagnostics.is_empty());
    }
    #[test]
    fn provider_owns_namespaces_and_initialization_options_for_any_language() {
        let mut p = provider();
        wire(&mut p);
        p.language = "another-language".into();
        p.event(Message::notification("lsp.started",json!({"generation":7,"session":9,"settings":{"another":{"answer":42}},"initialization_options":{"startup":"custom"}})));
        let messages = wire(&mut p);
        let initialize = messages
            .iter()
            .find(|m| m["method"] == "initialize")
            .unwrap();
        assert_eq!(
            initialize["params"]["initializationOptions"],
            json!({"startup":"custom"})
        );
        p.receive(json!({"jsonrpc":"2.0","id":77,"method":"workspace/configuration","params":{"items":[{"section":"another.answer"},{"section":"another"},{"section":"missing"}]}}));
        let messages = wire(&mut p);
        assert_eq!(messages[0]["result"], json!([42,{"answer":42},null]));
    }
}
