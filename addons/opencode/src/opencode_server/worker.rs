//! Process startup, bounded HTTP requests, and process cleanup.
use super::{Event, Events, Protocol, Request, stream, v2};
use reqwest::blocking::Client;
use serde_json::Value;
use std::{
    io::{BufRead, BufReader},
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant},
};

pub(super) fn run(
    cwd: PathBuf,
    binary_path: String,
    commands: Receiver<Request>,
    events: Events,
    cancel: Arc<AtomicBool>,
    owned: Arc<Mutex<Option<Child>>>,
    endpoint: Arc<Mutex<Option<Connection>>>,
) {
    log::debug!("OpenCode worker starting");
    let result = serve(
        &cwd,
        &binary_path,
        commands,
        &events,
        &cancel,
        &owned,
        &endpoint,
    );
    if let Some(mut child) = owned.lock().unwrap().take() {
        super::kill(&mut child);
        let _ = child.wait();
    }
    if !cancel.load(Ordering::Relaxed) {
        log::warn!("OpenCode worker stopped unexpectedly; details available in panel");
        events.send(Event::Closed(
            result.err().unwrap_or_else(|| "OpenCode stopped".into()),
        ));
    }
    cancel.store(true, Ordering::Relaxed);
}
fn serve(
    cwd: &std::path::Path,
    binary_path: &str,
    commands: Receiver<Request>,
    events: &Events,
    cancel: &Arc<AtomicBool>,
    owned: &Arc<Mutex<Option<Child>>>,
    endpoint: &Mutex<Option<Connection>>,
) -> Result<(), String> {
    let (url_tx, url_rx) = mpsc::channel();
    let v2_password = std::env::var("OPENCODE_PASSWORD")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| {
            std::env::var("OPENCODE_SERVER_PASSWORD")
                .ok()
                .filter(|value| !value.is_empty())
        });
    {
        let mut guard = owned.lock().unwrap();
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let program = executable(cwd, binary_path);
        let mut command = server_command(cwd, &program);
        if std::env::var_os("FOCUS_AGENT_WORKER").is_none() {
            command.process_group(0);
        }
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = child.spawn().map_err(|e| {
            format!("Could not start OpenCode executable {program:?}: {e}. Check OpenCode binary in Addons → OpenCode → Workspace settings, then restart the addon.")
        })?;
        let stdout = child.stdout.take().ok_or("OpenCode stdout unavailable")?;
        let stderr = child.stderr.take().ok_or("OpenCode stderr unavailable")?;
        *guard = Some(child);
        let configured_password = v2_password.clone();
        std::thread::spawn(move || {
            let mut pending = None;
            let mut generated_password = None;
            let mut sent = false;
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sent {
                    continue;
                }
                if let Some((protocol, url)) = startup_endpoint(&line) {
                    pending = Some((protocol, url.to_owned()));
                } else if let Some(password) = line.strip_prefix("server password ") {
                    generated_password = Some(password.trim().to_owned());
                }
                if let Some((protocol, url)) = &pending {
                    let password = configured_password.as_ref().or(generated_password.as_ref());
                    if *protocol == Protocol::V1 || password.is_some() {
                        let _ = url_tx.send((*protocol, url.clone(), password.cloned()));
                        sent = true;
                    }
                }
            }
        });
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !line.contains("server password ") {
                    crate::logging::process_line("focus_editor::opencode_server", &line);
                }
            }
        });
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    let (protocol, url, password) = loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        if let Ok(endpoint) = url_rx.recv_timeout(Duration::from_millis(50)) {
            break endpoint;
        }
        if let Some(status) = owned
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|c| c.try_wait().ok().flatten())
        {
            return Err(format!(
                "OpenCode executable {:?} exited during startup ({status}). Check its CLI configuration and OpenCode binary in Addons → OpenCode → Workspace settings.",
                executable(cwd, binary_path)
            ));
        }
        if Instant::now() >= deadline {
            return Err(
                "OpenCode startup timed out. Check its CLI configuration and retry Start.".into(),
            );
        }
    };
    let mut parsed =
        reqwest::Url::parse(&url).map_err(|_| "OpenCode returned an invalid server address")?;
    if parsed.scheme() != "http"
        || !matches!(parsed.host_str(), Some("127.0.0.1") | Some("0.0.0.0"))
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err("OpenCode returned an unexpected server address".into());
    }
    if parsed.host_str() == Some("0.0.0.0") {
        parsed
            .set_host(Some("127.0.0.1"))
            .map_err(|_| "Invalid OpenCode host")?;
    }
    let mut connection = Connection {
        client: client()?,
        url: parsed.as_str().trim_end_matches('/').into(),
        protocol,
        password,
        version: String::new(),
    };
    let health = match protocol {
        Protocol::V1 => connection.raw(
            "GET",
            "/global/health",
            Some(("directory", cwd)),
            None,
            Duration::from_secs(10),
        ),
        Protocol::V2 => connection.raw(
            "GET",
            "/api/info",
            None,
            None,
            deadline.saturating_duration_since(Instant::now()),
        ),
    }
    .map_err(|error| format!("OpenCode server readiness check failed: {error}"))?;
    connection.version = health["version"].as_str().unwrap_or("unknown").into();
    let major = connection
        .version
        .trim_start_matches('v')
        .split('.')
        .next()
        .and_then(|major| major.parse::<u32>().ok());
    if (protocol == Protocol::V2 && major != Some(2))
        || (protocol == Protocol::V1 && major.is_some_and(|major| major >= 2))
    {
        return Err(format!(
            "OpenCode {} returned an unsupported server API",
            connection.version
        ));
    }
    *endpoint.lock().unwrap() = Some(connection.clone());
    serve_requests((&connection, cwd), commands, events, cancel, None, || {
        if let Some(status) = owned
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|child| child.try_wait().ok().flatten())
        {
            return Err(format!("OpenCode server exited ({status})"));
        }
        Ok(())
    })
}

pub(super) fn connect(
    connection: &Connection,
    cwd: &std::path::Path,
    commands: Receiver<Request>,
    events: &Events,
    cancel: &Arc<AtomicBool>,
    server_cancel: &AtomicBool,
) -> Result<(), String> {
    serve_requests(
        (connection, cwd),
        commands,
        events,
        cancel,
        Some(Duration::from_secs(5)),
        || {
            if server_cancel.load(Ordering::Relaxed) {
                return Err("OpenCode server stopped".into());
            }
            Ok(())
        },
    )
}

fn client() -> Result<Client, String> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .build()
        .map_err(|e| e.to_string())
}

fn serve_requests(
    (connection, cwd): (&Connection, &std::path::Path),
    commands: Receiver<Request>,
    events: &Events,
    cancel: &Arc<AtomicBool>,
    stream_timeout: Option<Duration>,
    check_server: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    log::debug!("OpenCode HTTP connection established");
    events.send(Event::Ready(connection.version.clone()));
    let stream_connection = connection.clone();
    let stream_events = events.clone();
    let stream_cancel = cancel.clone();
    let stream_cwd = cwd.to_path_buf();
    std::thread::spawn(move || {
        stream::listen(
            stream_connection,
            stream_cwd,
            stream_events,
            stream_cancel,
            stream_timeout,
        )
    });
    while !cancel.load(Ordering::Relaxed) {
        check_server()?;
        match commands.recv_timeout(Duration::from_millis(50)) {
            Ok(request) => {
                let result = match connection.protocol {
                    Protocol::V1 => connection.raw(
                        &request.method,
                        &request.path,
                        Some(("directory", cwd)),
                        request.body.as_ref(),
                        Duration::from_secs(10),
                    ),
                    Protocol::V2 => v2::execute(connection, cwd, &request),
                };
                events.send(Event::Reply(request.id, result));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
    }
    Ok(())
}

fn executable(cwd: &std::path::Path, binary_path: &str) -> String {
    let binary_path = binary_path.trim();
    if binary_path.is_empty() {
        return "opencode".into();
    }
    let path = std::path::Path::new(binary_path);
    if path.is_relative() && binary_path.contains('/') {
        cwd.join(path).to_string_lossy().into_owned()
    } else {
        binary_path.into()
    }
}

fn server_command(cwd: &std::path::Path, program: &str) -> Command {
    let mut command = Command::new(program);
    command
        .args(["serve", "--hostname", "127.0.0.1", "--port", "0"])
        .current_dir(cwd);
    command
}

fn startup_endpoint(line: &str) -> Option<(Protocol, &str)> {
    line.strip_prefix("opencode server listening on ")
        .map(|url| (Protocol::V1, url.trim()))
        .or_else(|| {
            line.strip_prefix("server listening on ")
                .filter(|url| url.starts_with("http://"))
                .map(|url| (Protocol::V2, url.trim()))
        })
}

#[derive(Clone)]
pub(super) struct Connection {
    pub(super) protocol: Protocol,
    client: Client,
    url: String,
    password: Option<String>,
    version: String,
}

impl Connection {
    #[cfg(test)]
    pub(super) fn test(protocol: Protocol) -> Self {
        Self {
            protocol,
            client: client().unwrap(),
            url: String::new(),
            password: None,
            version: String::new(),
        }
    }

    pub(super) fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        directory: Option<(&str, &std::path::Path)>,
    ) -> Result<reqwest::blocking::RequestBuilder, String> {
        let mut url =
            reqwest::Url::parse(&format!("{}{path}", self.url)).map_err(|e| e.to_string())?;
        if let Some((key, cwd)) = directory {
            url.query_pairs_mut()
                .append_pair(key, &cwd.to_string_lossy());
        }
        let builder = self.client.request(method, url);
        Ok(match self.protocol {
            Protocol::V1 => authorize(builder),
            Protocol::V2 => builder.basic_auth("opencode", self.password.as_deref()),
        })
    }

    pub(super) fn raw(
        &self,
        method: &str,
        path: &str,
        directory: Option<(&str, &std::path::Path)>,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Value, String> {
        let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
        let deleting_session = method == reqwest::Method::DELETE
            && (path.starts_with("/session/") || path.starts_with("/api/session/"))
            && path.trim_start_matches("/api").matches('/').count() == 2;
        let request = self.request(method, path, directory)?.timeout(timeout);
        read_response(request, body, deleting_session)
    }
}

#[cfg(test)]
mod command_tests;

fn authorize(builder: reqwest::blocking::RequestBuilder) -> reqwest::blocking::RequestBuilder {
    if let Ok(password) = std::env::var("OPENCODE_SERVER_PASSWORD") {
        builder.basic_auth(
            std::env::var("OPENCODE_SERVER_USERNAME").unwrap_or_else(|_| "opencode".into()),
            Some(password),
        )
    } else {
        builder
    }
}
#[cfg(test)]
pub(super) fn execute(
    client: &Client,
    base: &str,
    cwd: &std::path::Path,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, String> {
    Connection {
        protocol: Protocol::V1,
        client: client.clone(),
        url: base.into(),
        password: None,
        version: String::new(),
    }
    .raw(
        method,
        path,
        Some(("directory", cwd)),
        body,
        Duration::from_secs(10),
    )
}

fn read_response(
    mut request: reqwest::blocking::RequestBuilder,
    body: Option<&Value>,
    deleting_session: bool,
) -> Result<Value, String> {
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request.send().map_err(|error| {
        use std::error::Error;
        let error = error.without_url();
        let mut detail = error.to_string();
        let mut cause = error.source();
        while let Some(error) = cause { detail.push_str(": "); detail.push_str(&error.to_string()); cause = error.source(); }
        format!("OpenCode request failed: {detail}. Refresh history before retrying a prompt; it may have been accepted.")
    })?;
    let status = response.status();
    let text = response.text().map_err(|e| e.to_string())?;
    if !status.is_success() {
        let body = serde_json::from_str::<Value>(&text).ok();
        if deleting_session
            && status == reqwest::StatusCode::NOT_FOUND
            && body.as_ref().is_some_and(|value| {
                value["name"] == "NotFoundError" || value["_tag"] == "SessionNotFoundError"
            })
        {
            return Ok(Value::Null);
        }
        let detail = body.and_then(|v| {
            v.get("message")
                .or_else(|| v.pointer("/data/message"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
        return Err(format!(
            "OpenCode HTTP {status}{}",
            detail.map(|d| format!(": {d}")).unwrap_or_default()
        ));
    }
    if text.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).map_err(|_| {
        "OpenCode returned an unsupported response. Check the installed version.".into()
    })
}
