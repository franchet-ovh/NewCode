//! Reusable event loop for independently compiled addons contributing a UI surface.
use crate::{surface, ui_theme};
use egui;
use focus_addon_sdk::{
    AssistantCapabilities, AssistantSession, Context, Message, PROTOCOL_VERSION, ServiceReply,
    read_message, write_message,
};
use std::{io::BufReader, sync::mpsc, time::Duration};

pub trait Panel {
    fn host(&mut self, _host: crate::host::Host) {}
    fn notification(&mut self, _method: &str, _params: serde_json::Value, _ctx: &egui::Context) {}
    fn service(&mut self, _call: focus_addon_sdk::AgentCall, _ctx: &egui::Context) -> ServiceReply {
        ServiceReply::error("unsupported", "This addon does not provide agent services")
    }

    fn agent_session(
        &mut self,
        _job: String,
        _command: focus_addon_sdk::AgentSessionCommand,
        _ctx: &egui::Context,
    ) -> Result<focus_addon_sdk::AgentSessionUpdate, String> {
        Err("Update the selected harness to use shared agent sessions".into())
    }

    fn persistent_state(&self) -> Option<serde_json::Value> {
        None
    }
    fn context(&mut self, context: Context, ctx: &egui::Context);
    fn tick(&mut self, ctx: &egui::Context);
    fn show(&mut self, ui: &mut egui::Ui, ctx: &egui::Context);
    fn state(&self) -> String;
    fn assistant_capabilities(&self) -> Option<AssistantCapabilities> {
        None
    }
    fn start_assistant(
        &mut self,
        _session: AssistantSession,
        _ctx: &egui::Context,
    ) -> Result<(), String> {
        Err("This addon does not support starting assistant sessions".into())
    }
}
pub fn run(mut panel: impl Panel) -> Result<(), String> {
    let level = std::env::var("FOCUS_ADDON_LOG_LEVEL").unwrap_or_else(|_| "info".into());
    let filter = if level.eq_ignore_ascii_case("off") {
        "off".to_owned()
    } else {
        format!("warn,focus_addon={level}")
    };
    let _ = env_logger::Builder::new()
        .parse_filters(&filter)
        .format(|buf, record| {
            use std::io::Write;
            writeln!(buf, "{} {}", record.level(), record.args())
        })
        .try_init();
    let mut bridge = crate::host::Bridge::new();
    let direct = bridge.enable_metadata_calls();
    panel.host(bridge.host.clone());
    let ctx = egui::Context::default();
    ui_theme::apply(&ctx);
    let (tx, rx) = mpsc::sync_channel(128);
    let read_replies = direct.clone();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(std::io::stdin());
        while let Ok(Some(message)) = read_message(&mut reader) {
            if !read_replies.reply(&message) && tx.send(message).is_err() {
                break;
            }
        }
        read_replies.close();
    });
    let output = std::io::stdout();
    let mut generation = 0;
    let mut last_state = String::new();
    let mut last_capabilities = None;
    let mut last_data = None;
    loop {
        bridge.flush(&mut output.lock())?;
        let message = match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(m) => m,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panel.tick(&ctx);
                report(
                    &panel,
                    &mut last_state,
                    &mut last_capabilities,
                    &mut last_data,
                    generation,
                    &mut output.lock(),
                )?;
                continue;
            }
            Err(_) => break,
        };
        match message.method.as_deref() {
            Some("initialize") => {
                let params = message.params.unwrap_or_default();
                if params["protocol"].as_u64() != Some(PROTOCOL_VERSION as u64) {
                    return Err("Unsupported addon protocol".into());
                }
                write_message(&mut output.lock(),&Message::response(message.id.unwrap_or(0),serde_json::json!({"protocol":PROTOCOL_VERSION,"surface":surface::SURFACE_VERSION}))).map_err(|e|e.to_string())?;
                let context: Context =
                    serde_json::from_value(params["context"].clone()).map_err(|e| e.to_string())?;
                generation = context.generation;
                bridge.generation(generation);
                panel.context(context, &ctx);
            }
            Some("context.reactivated") => {
                if let Some(next) = message.params.as_ref().and_then(serde_json::Value::as_u64) {
                    generation = next;
                    bridge.generation(generation);
                    last_state.clear();
                    last_capabilities = None;
                    last_data = None;
                }
            }
            Some("context.changed") => {
                last_state.clear();
                last_capabilities = None;
                let context: Context = serde_json::from_value(message.params.unwrap_or_default())
                    .map_err(|e| e.to_string())?;
                generation = context.generation;
                bridge.generation(generation);
                ctx.memory_mut(|m| *m = Default::default());
                panel.context(context, &ctx);
            }
            Some("assistant.start") => {
                if let Some(id) = message.id {
                    let params = message.params.unwrap_or_default();
                    let result = if params["generation"].as_u64() != Some(generation) {
                        Err("Workspace changed".into())
                    } else {
                        panel.tick(&ctx);
                        serde_json::from_value::<AssistantSession>(params["session"].clone())
                            .map_err(|e| e.to_string())
                            .and_then(|session| panel.start_assistant(session, &ctx))
                    };
                    let reply = match result {
                        Ok(()) => ServiceReply::success("New assistant session is starting"),
                        Err(error) => ServiceReply::error("assistant", error),
                    };
                    write_message(&mut output.lock(), &Message::response(id, reply))
                        .map_err(|e| e.to_string())?;
                }
            }
            Some("assistant.agent.cancel") => {
                if let Ok(job) = serde_json::from_value(message.params.unwrap_or_default()) {
                    let _ = panel.agent_session(
                        job,
                        focus_addon_sdk::AgentSessionCommand::Release,
                        &ctx,
                    );
                }
            }
            Some("assistant.agent") => {
                if let Some(id) = message.id {
                    let result = serde_json::from_value::<(
                        String,
                        focus_addon_sdk::AgentSessionCommand,
                    )>(message.params.unwrap_or_default())
                    .map_err(|error| error.to_string())
                    .and_then(|(job, command)| panel.agent_session(job, command, &ctx))
                    .and_then(|update| {
                        serde_json::to_string(&update).map_err(|error| error.to_string())
                    });
                    let reply = match result {
                        Ok(json) => ServiceReply::success(json),
                        Err(error) => ServiceReply::error("agent", error),
                    };
                    write_message(&mut output.lock(), &Message::response(id, reply))
                        .map_err(|error| error.to_string())?;
                }
            }
            Some("agents.call") => {
                if let Some(id) = message.id {
                    let reply = serde_json::from_value(message.params.unwrap_or_default())
                        .map(|call| panel.service(call, &ctx))
                        .unwrap_or_else(|e| {
                            ServiceReply::error("agent", format!("Invalid service: {e}"))
                        });
                    write_message(&mut output.lock(), &Message::response(id, reply))
                        .map_err(|e| e.to_string())?;
                }
            }
            None => bridge.reply(message),
            Some("surface.input") => {
                let input: surface::Input =
                    serde_json::from_value(message.params.unwrap_or_default())
                        .map_err(|e| e.to_string())?;
                if input.generation != generation {
                    continue;
                }
                panel.tick(&ctx);
                let frame = surface::render(&ctx, input, panel.state(), |ui| panel.show(ui, &ctx));
                write_message(
                    &mut output.lock(),
                    &Message::notification("surface.frame", frame),
                )
                .map_err(|e| e.to_string())?;
            }
            Some("shutdown") => {
                panel.tick(&ctx);
                report(
                    &panel,
                    &mut last_state,
                    &mut last_capabilities,
                    &mut last_data,
                    generation,
                    &mut output.lock(),
                )?;
                break;
            }
            Some(method) => {
                panel.notification(method, message.params.unwrap_or_default(), &ctx);
                panel.tick(&ctx);
            }
        }
        report(
            &panel,
            &mut last_state,
            &mut last_capabilities,
            &mut last_data,
            generation,
            &mut output.lock(),
        )?;
    }
    direct.close();
    Ok(())
}

fn report(
    panel: &impl Panel,
    last: &mut String,
    last_capabilities: &mut Option<AssistantCapabilities>,
    last_data: &mut Option<serde_json::Value>,
    generation: u64,
    output: &mut impl std::io::Write,
) -> Result<(), String> {
    let data = panel.persistent_state();
    if data.is_some() && &data != last_data {
        write_message(
            output,
            &Message::notification(
                "state.changed",
                serde_json::json!({"generation":generation,"state":data}),
            ),
        )
        .map_err(|e| e.to_string())?;
        *last_data = data;
    }
    let capabilities = panel.assistant_capabilities();
    if &capabilities != last_capabilities {
        write_message(
            output,
            &Message::notification(
                "assistant.capabilities",
                serde_json::json!({"generation":generation,"capabilities":capabilities}),
            ),
        )
        .map_err(|e| e.to_string())?;
        *last_capabilities = capabilities;
    }
    let state = panel.state();
    if &state != last {
        write_message(
            output,
            &Message::notification(
                "panel.status",
                serde_json::json!({"generation":generation,"state":state}),
            ),
        )
        .map_err(|e| e.to_string())?;
        *last = state;
    }
    Ok(())
}
