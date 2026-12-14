use super::*;

#[test]
fn launch_security_builds_only_the_selected_app_server_overrides() {
    for (setting, overrides) in [
        (None, &[][..]),
        (Some(""), &[]),
        (Some("no-approvals"), &["-c", r#"approval_policy="never""#]),
        (
            Some("workspace-write"),
            &[
                "-c",
                r#"approval_policy="never""#,
                "-c",
                r#"sandbox_mode="workspace-write""#,
            ],
        ),
        (
            Some("full-access"),
            &[
                "-c",
                r#"approval_policy="never""#,
                "-c",
                r#"sandbox_mode="danger-full-access""#,
            ],
        ),
    ] {
        let state = match setting {
            Some(setting) => json!({"launch_security": setting}),
            None => json!({"autostart": false}),
        };
        let command = LaunchSecurity::from_state(&state).command().unwrap();
        let expected = ["app-server", "--listen", "stdio://"]
            .into_iter()
            .chain(overrides.iter().copied())
            .collect::<Vec<_>>();
        assert_eq!(command.get_program(), "codex");
        assert!(command.get_args().eq(expected), "{setting:?}: {command:?}");
    }
}

#[test]
fn malformed_launch_security_is_rejected_before_spawn() {
    for value in [json!("--yolo"), json!(true)] {
        let state = json!({"launch_security": value});
        let error = AppServer::spawn(
            None,
            egui::Context::default(),
            LaunchSecurity::from_state(&state),
        )
        .err()
        .expect("invalid settings should prevent spawning Codex");
        assert!(error.contains("Workspace settings"));
    }
}

impl AppServer {
    /// Local loopback transport for tests; never launches Codex or contacts a service.
    pub(crate) fn capture_requests() -> (Self, Receiver<Value>) {
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = Arc::new(Mutex::new(child.stdin.take().unwrap()));
        let stdout = child.stdout.take().unwrap();
        let (capture_tx, captured) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(value) = serde_json::from_str(&line) {
                    crate::logging::protocol::trace("IN", &value);
                    let _ = capture_tx.send(value);
                }
            }
        });
        let (_, events) = mpsc::channel();
        (
            Self {
                child,
                input,
                events,
                next_id: 1,
            },
            captured,
        )
    }

    pub(crate) fn disconnect_capture(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    pub(crate) fn scripted_events(&mut self, values: Vec<Value>) {
        let sender = self.reply_channel();
        for value in values {
            sender.send(value).unwrap();
        }
    }

    pub(crate) fn reply_channel(&mut self) -> mpsc::Sender<Value> {
        let (sender, events) = mpsc::channel();
        self.events = events;
        sender
    }
}
