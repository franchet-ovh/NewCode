use egui;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver},
    },
    thread,
};

pub(crate) struct AppServer {
    child: Child,
    input: Arc<Mutex<ChildStdin>>,
    events: Receiver<Value>,
    next_id: u64,
}

#[derive(Clone, Copy, Default)]
pub(crate) enum LaunchSecurity {
    #[default]
    UseConfig,
    NoApprovals,
    WorkspaceWrite,
    FullAccess,
    Invalid,
}

impl LaunchSecurity {
    pub(crate) fn from_state(state: &Value) -> Self {
        match state.get("launch_security") {
            None | Some(Value::Null) => Self::UseConfig,
            Some(value) => match value.as_str() {
                Some("") => Self::UseConfig,
                Some("no-approvals") => Self::NoApprovals,
                Some("workspace-write") => Self::WorkspaceWrite,
                Some("full-access") => Self::FullAccess,
                _ => Self::Invalid,
            },
        }
    }

    pub(crate) fn approval_policy(self) -> Option<&'static str> {
        match self {
            Self::NoApprovals | Self::WorkspaceWrite | Self::FullAccess => Some("never"),
            _ => None,
        }
    }

    pub(crate) fn sandbox_mode(self) -> Option<&'static str> {
        match self {
            Self::WorkspaceWrite => Some("workspace-write"),
            Self::FullAccess => Some("danger-full-access"),
            _ => None,
        }
    }

    pub(crate) fn validate(self) -> Result<(), String> {
        if matches!(self, Self::Invalid) {
            return Err("Invalid Launch security setting. Choose a mode in Addons → Codex → Workspace settings, then restart the addon.".into());
        }
        Ok(())
    }

    fn command(self) -> Result<Command, String> {
        self.validate()?;
        let mut command = Command::new("codex");
        command.args(["app-server", "--listen", "stdio://"]);
        if let Some(policy) = self.approval_policy() {
            command
                .arg("-c")
                .arg(format!(r#"approval_policy="{policy}""#));
        }
        if let Some(mode) = self.sandbox_mode() {
            command.arg("-c").arg(format!(r#"sandbox_mode="{mode}""#));
        }
        Ok(command)
    }
}

#[cfg(test)]
mod tests {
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
}

impl AppServer {
    pub(crate) fn spawn(
        cwd: Option<&Path>,
        ctx: egui::Context,
        security: LaunchSecurity,
    ) -> Result<Self, String> {
        let mut command = security.command()?;
        log::info!("spawn requested");
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(path) = cwd {
            command.current_dir(path);
        }
        let mut child = command.spawn().map_err(|e| {
            log::warn!("Codex server startup failed; check executable and runtime configuration");
            format!("Could not start codex app-server: {e}")
        })?;
        let input = Arc::new(Mutex::new(
            child
                .stdin
                .take()
                .ok_or("Could not open app-server input")?,
        ));
        let stdout = child
            .stdout
            .take()
            .ok_or("Could not open app-server output")?;
        let stderr = child
            .stderr
            .take()
            .ok_or("Could not read app-server errors")?;
        let (tx, events) = mpsc::channel();
        let output_tx = tx.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(line) => {
                        match serde_json::from_str::<Value>(&line) {
                            Ok(value) => {
                                crate::logging::protocol::trace("IN", &value);
                                let _ = output_tx.send(value);
                                ctx.request_repaint();
                            }
                            Err(error) => {
                                crate::logging::protocol::trace("IN", &json!({"invalidJson":line}));
                                let _ = output_tx.send(json!({"_error": format!("Invalid app-server response: {error}")}));
                            }
                        }
                    }
                    Err(error) => {
                        let _ = output_tx
                            .send(json!({"_error": format!("App-server read failed: {error}")}));
                        break;
                    }
                }
            }
            let _ = output_tx.send(json!({"_closed": true}));
        });
        thread::spawn(move || {
            let _keep_channel_alive = tx;
            for line in BufReader::new(stderr).lines().flatten() {
                if !line.trim().is_empty() {
                    crate::logging::process_line("focus_editor::app_server", &line);
                }
            }
        });
        Ok(Self {
            child,
            input,
            events,
            next_id: 1,
        })
    }

    /// Local loopback transport for tests; never launches Codex or contacts a service.
    #[cfg(test)]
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

    #[cfg(test)]
    pub(crate) fn disconnect_capture(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    #[cfg(test)]
    pub(crate) fn scripted_events(&mut self, values: Vec<Value>) {
        let sender = self.reply_channel();
        for value in values {
            sender.send(value).unwrap();
        }
    }

    #[cfg(test)]
    pub(crate) fn reply_channel(&mut self) -> mpsc::Sender<Value> {
        let (sender, events) = mpsc::channel();
        self.events = events;
        sender
    }

    pub(crate) fn request(&mut self, method: &str, params: Value) -> Result<u64, String> {
        log::debug!("Codex request method={method}");
        let id = self.next_id;
        self.next_id += 1;
        self.write(json!({"id":id,"method":method,"params":params}))?;
        Ok(id)
    }

    pub(crate) fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.write(json!({"method":method,"params":params}))
    }

    pub(crate) fn respond(&mut self, id: Value, result: Value) -> Result<(), String> {
        log::debug!("respond requested");
        self.write(json!({"id":id,"result":result}))
    }

    fn write(&mut self, value: Value) -> Result<(), String> {
        let mut input = self
            .input
            .lock()
            .map_err(|_| "App-server input is unavailable".to_string())?;
        serde_json::to_writer(&mut *input, &value).map_err(|e| e.to_string())?;
        input
            .write_all(b"\n")
            .and_then(|_| input.flush())
            .map_err(|e| format!("App-server write failed: {e}"))?;
        crate::logging::protocol::trace("OUT", &value);
        Ok(())
    }

    pub(crate) fn wait_for_response(
        &self,
        id: u64,
        timeout: std::time::Duration,
    ) -> Result<(), String> {
        use std::time::Instant;

        let deadline = Instant::now() + timeout;
        while let Ok(event) = self
            .events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            if event.get("_closed").is_some() || event.get("_error").is_some() {
                return Err("Codex transport closed".into());
            }
            if event["id"].as_u64() == Some(id) {
                if let Some(error) = event["error"]["message"].as_str() {
                    return Err(error.into());
                }
                return if event.get("result").is_some() {
                    Ok(())
                } else {
                    Err("Codex returned an invalid response".into())
                };
            }
        }
        Err("Timed out waiting for Codex".into())
    }

    pub(crate) fn drain(&self) -> Vec<Value> {
        self.events.try_iter().collect()
    }
}

impl Drop for AppServer {
    fn drop(&mut self) {
        log::debug!("Codex transport shutting down");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
