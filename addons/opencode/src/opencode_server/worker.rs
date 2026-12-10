//! Process startup, bounded HTTP requests, and process cleanup.
use super::{Event, Events, Request, stream};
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
    endpoint: Arc<Mutex<Option<String>>>,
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
    endpoint: &Mutex<Option<String>>,
) -> Result<(), String> {
    let (url_tx, url_rx) = mpsc::channel();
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
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(url) = line.strip_prefix("opencode server listening on ") {
                    let _ = url_tx.send(url.trim().to_string());
                }
            }
        });
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                crate::logging::process_line("focus_editor::opencode_server", &line);
            }
        });
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    let url = loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        if let Ok(url) = url_rx.recv_timeout(Duration::from_millis(50)) {
            break url;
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
    let parsed = reqwest::Url::parse(&url).map_err(|e| e.to_string())?;
    if parsed.scheme() != "http"
        || !matches!(parsed.host_str(), Some("127.0.0.1") | Some("0.0.0.0"))
    {
        return Err("OpenCode returned an unexpected server address".into());
    }
    let client = client()?;
    let health = execute(&client, &url, cwd, "GET", "/global/health", None)?;
    *endpoint.lock().unwrap() = Some(url.clone());
    serve_requests(
        client,
        &url,
        cwd,
        commands,
        events,
        cancel,
        health,
        None,
        || {
            if let Some(status) = owned
                .lock()
                .unwrap()
                .as_mut()
                .and_then(|child| child.try_wait().ok().flatten())
            {
                return Err(format!("OpenCode server exited ({status})"));
            }
            Ok(())
        },
    )
}

pub(super) fn connect(
    url: &str,
    cwd: &std::path::Path,
    commands: Receiver<Request>,
    events: &Events,
    cancel: &Arc<AtomicBool>,
    server_cancel: &AtomicBool,
) -> Result<(), String> {
    let client = client()?;
    let health = execute(&client, url, cwd, "GET", "/global/health", None)?;
    serve_requests(
        client,
        url,
        cwd,
        commands,
        events,
        cancel,
        health,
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
    client: Client,
    url: &str,
    cwd: &std::path::Path,
    commands: Receiver<Request>,
    events: &Events,
    cancel: &Arc<AtomicBool>,
    health: Value,
    stream_timeout: Option<Duration>,
    check_server: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    log::debug!("OpenCode HTTP connection established");
    events.send(Event::Ready(
        health["version"].as_str().unwrap_or("unknown").into(),
    ));
    let stream_client = client.clone();
    let stream_events = events.clone();
    let stream_cancel = cancel.clone();
    let stream_url = url.to_owned();
    let stream_cwd = cwd.to_path_buf();
    std::thread::spawn(move || {
        stream::listen(
            stream_client,
            stream_url,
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
                let result = execute(
                    &client,
                    url,
                    cwd,
                    &request.method,
                    &request.path,
                    request.body.as_ref(),
                );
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

#[cfg(test)]
mod command_tests {
    use super::*;
    #[test]
    fn executable_is_local_to_the_addon_workspace_and_literal() {
        let cwd = std::path::Path::new("/workspace/project");
        assert_eq!(executable(cwd, ""), "opencode");
        assert_eq!(
            executable(cwd, " ./tools/opencode "),
            "/workspace/project/./tools/opencode"
        );
        let program = "/container tools/opencode; echo $HOME";
        let command = server_command(cwd, program);
        assert_eq!(command.get_program(), program);
        assert_eq!(command.get_current_dir(), Some(cwd));
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["serve", "--hostname", "127.0.0.1", "--port", "0"]
        );
    }
}

pub(super) fn authorize(
    builder: reqwest::blocking::RequestBuilder,
) -> reqwest::blocking::RequestBuilder {
    if let Ok(password) = std::env::var("OPENCODE_SERVER_PASSWORD") {
        builder.basic_auth(
            std::env::var("OPENCODE_SERVER_USERNAME").unwrap_or_else(|_| "opencode".into()),
            Some(password),
        )
    } else {
        builder
    }
}
pub(super) fn endpoint(
    base: &str,
    path: &str,
    cwd: &std::path::Path,
) -> Result<reqwest::Url, String> {
    let mut url = reqwest::Url::parse(&format!("{base}{path}")).map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("directory", &cwd.to_string_lossy());
    Ok(url)
}
pub(super) fn execute(
    client: &Client,
    base: &str,
    cwd: &std::path::Path,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, String> {
    let url = endpoint(base, path, cwd)?;
    let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
    let deleting_session = method == reqwest::Method::DELETE && path.starts_with("/session/");
    let mut request = authorize(client.request(method, url)).timeout(Duration::from_secs(10));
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
            && body.as_ref().and_then(|value| value["name"].as_str()) == Some("NotFoundError")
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
