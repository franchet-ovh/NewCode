use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    time::Duration,
};

#[test]
fn http_requests_include_directory_and_body_and_report_server_errors() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (captured_tx, captured) = mpsc::channel();
    let mock = std::thread::spawn(move || {
        for (status, body) in [
            ("200 OK", "{\"id\":\"session1\"}"),
            ("403 Forbidden", "{\"message\":\"Permission denied\"}"),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut len = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if line.to_lowercase().starts_with("content-length:") {
                    len = line.split(':').nth(1).unwrap().trim().parse().unwrap();
                }
            }
            let mut bytes = vec![0; len];
            reader.read_exact(&mut bytes).unwrap();
            captured_tx.send((first, bytes)).unwrap();
            write!(stream,"HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap();
    let result = worker::execute(
        &client,
        &base,
        Path::new("/project with spaces"),
        "POST",
        "/session",
        Some(&serde_json::json!({"title":"Session"})),
    )
    .unwrap();
    assert_eq!(result["id"], "session1");
    let (line, body) = captured.recv().unwrap();
    assert!(line.contains("directory=%2Fproject+with+spaces"));
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["title"],
        "Session"
    );
    let error = worker::execute(
        &client,
        &base,
        Path::new("/project"),
        "GET",
        "/permission",
        None,
    )
    .unwrap_err();
    assert!(error.contains("403") && error.contains("Permission denied"));
    mock.join().unwrap();
}

#[test]
fn request_ids_are_monotonic_and_shutdown_disconnects_the_queue() {
    let (mut server, rx, _) = Server::capture();
    let one = server.request("GET", "/provider".into(), None).unwrap();
    let two = server.request("GET", "/agent".into(), None).unwrap();
    assert!(two > one);
    assert_eq!(rx.recv().unwrap().id, one);
    assert_eq!(rx.recv().unwrap().id, two);
    drop(server);
    assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
}

fn startup_error(server: &Server) -> String {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        for event in server.drain() {
            if let Event::Closed(error) = event {
                return error;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "No startup error received"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn configured_executable_with_spaces_is_launched_without_a_shell() {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!("focus-opencode-binary-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let binary = root.join("custom binary; touch injected");
    std::fs::write(
        &binary,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > received-args\nexit 13\n",
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let server = Server::spawn(
        &root,
        binary.to_str().unwrap().into(),
        egui::Context::default(),
    );
    let error = startup_error(&server);
    assert!(error.contains("exited during startup"), "{error}");
    assert!(error.contains("custom binary; touch injected"), "{error}");
    assert_eq!(
        std::fs::read_to_string(root.join("received-args")).unwrap(),
        "serve\n--hostname\n127.0.0.1\n--port\n0\n"
    );
    assert!(!root.join("injected").exists());
    drop(server);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn missing_configured_executable_reports_the_setting_to_fix() {
    let root = std::env::temp_dir();
    let binary = root.join(format!("missing-opencode-{}", std::process::id()));
    let server = Server::spawn(
        &root,
        binary.to_str().unwrap().into(),
        egui::Context::default(),
    );
    let error = startup_error(&server);
    assert!(error.contains(binary.to_str().unwrap()), "{error}");
    assert!(error.contains("Workspace settings"), "{error}");
    assert!(error.contains("restart"), "{error}");
}

#[test]
#[ignore = "requires installed OpenCode and permission to start a local server; never sends model prompts"]
fn installed_server_catalog_smoke() {
    let root = std::env::temp_dir().join(format!(
        "focus-opencode-native-smoke-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let binary = std::env::var("FOCUS_OPENCODE_SMOKE_BINARY").unwrap_or_default();
    let mut server = Server::spawn(&root, binary, egui::Context::default());
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut ready = false;
    while std::time::Instant::now() < deadline && !ready {
        for event in server.drain() {
            match event {
                Event::Ready(version) => {
                    assert!(!version.is_empty());
                    ready = true;
                }
                Event::Closed(error) => panic!("{error}"),
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(ready, "OpenCode did not become ready");
    let providers = smoke_request(&mut server, "GET", "/provider", None);
    assert!(providers["all"].is_array());
    assert!(smoke_request(&mut server, "GET", "/agent", None).is_array());
    let created = smoke_request(
        &mut server,
        "POST",
        "/session",
        Some(serde_json::json!({"title":"Focus smoke session"})),
    );
    let id = created["id"].as_str().expect("session ID");
    let list = smoke_request(&mut server, "GET", "/session?roots=true&limit=50", None);
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .any(|session| session["id"] == id)
    );
    let path = format!("/session/{id}");
    assert_eq!(smoke_request(&mut server, "GET", &path, None)["id"], id);
    smoke_request(&mut server, "DELETE", &path, None);

    if server.protocol() == Protocol::V2 {
        let other_root = root.with_extension("other");
        std::fs::create_dir_all(&other_root).unwrap();
        let mut attached = server.connect(&other_root).expect("shared connection");
        let other = smoke_request(
            &mut attached,
            "POST",
            "/session",
            Some(serde_json::json!({})),
        );
        let other_id = other["id"].as_str().expect("second session ID");
        assert_eq!(other["directory"], other_root.to_string_lossy().as_ref());
        let list = smoke_request(&mut server, "GET", "/session?roots=true&limit=50", None);
        assert!(
            list.as_array()
                .unwrap()
                .iter()
                .all(|session| session["id"] != other_id)
        );
        smoke_request(
            &mut attached,
            "DELETE",
            &format!("/session/{other_id}"),
            None,
        );
        drop(attached);
        std::fs::remove_dir_all(other_root).unwrap();
    }

    let pid = server.child.lock().unwrap().as_ref().unwrap().id();
    drop(server);
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_ne!(
        unsafe { libc::kill(pid as libc::pid_t, 0) },
        0,
        "server process leaked after drop"
    );
    std::fs::remove_dir_all(root).unwrap();
}

fn smoke_request(server: &mut Server, method: &str, path: &str, body: Option<Value>) -> Value {
    let id = server.request(method, path.into(), body).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(12);
    loop {
        for event in server.drain() {
            match event {
                Event::Reply(request, result) if request == id => return result.unwrap(),
                Event::Closed(error) => panic!("{error}"),
                _ => {}
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "No response for {path}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

impl Server {
    pub(crate) fn capture() -> (Self, Receiver<Request>, Sender<Event>) {
        Self::capture_with_endpoint(None)
    }

    pub(crate) fn capture_as(protocol: Protocol) -> (Self, Receiver<Request>, Sender<Event>) {
        Self::capture_with_endpoint(Some(worker::Connection::test(protocol)))
    }

    fn capture_with_endpoint(
        endpoint: Option<worker::Connection>,
    ) -> (Self, Receiver<Request>, Sender<Event>) {
        let (tx, events) = mpsc::channel();
        let (commands, rx) = mpsc::channel();
        (
            Self {
                commands,
                events,
                next: 1,
                cancelled: Arc::new(AtomicBool::new(false)),
                child: Arc::new(Mutex::new(None)),
                endpoint: Arc::new(Mutex::new(endpoint)),
            },
            rx,
            tx,
        )
    }
}
