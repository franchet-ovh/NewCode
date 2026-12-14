//! Route assistant requests through the host without exposing backend credentials.
use super::*;
use focus_addon_sdk::{AssistantCapabilities, InstalledAssistant};
use serde_json::json;
use std::time::Instant;

#[derive(Default)]
pub(super) struct Broker {
    pub(super) capabilities: BTreeMap<String, (u64, u64, AssistantCapabilities)>,
    pending: BTreeMap<u64, Pending>,
    next_id: u64,
    published: BTreeMap<u64, String>,
    pub reveal: Option<String>,
}
struct Pending {
    source: Task,
    target: String,
    incarnation: u64,
    started: Instant,
}
impl Addons {
    pub(super) fn assistant_pending(&self, id: &str) -> bool {
        self.assistants
            .pending
            .values()
            .any(|p| p.target == id || p.source.addon == id)
    }

    fn installed_assistants(&self) -> Vec<InstalledAssistant> {
        self.entries
            .iter()
            .filter(|a| a.manifest.category == "IA Harness")
            .map(|a| InstalledAssistant {
                id: a.manifest.id.clone(),
                name: a.manifest.name.clone(),
                enabled: a.enabled,
                error: a.error.clone(),
                capabilities: self
                    .assistants
                    .capabilities
                    .get(&a.manifest.id)
                    .filter(|(incarnation, generation, _)| {
                        *incarnation == a.incarnation
                            && *generation == self.context.generation
                            && a.process.is_some()
                    })
                    .map(|(_, _, caps)| caps.clone()),
            })
            .collect()
    }
    pub(super) fn assistant_service(&mut self, task: Task, ctx: &egui::Context) {
        match task.call.service.clone() {
            Service::Assistants => {
                let output = serde_json::to_string(&self.installed_assistants()).unwrap();
                self.respond(task, ServiceReply::success(output));
            }
            Service::StartAssistant { addon, session } => {
                let result = (|| {
                    if self.installation_pending(&addon) {
                        return Err("The assistant is waiting for an addon update".to_owned());
                    }
                    if self.context.workspace.is_none() || self.worktree_jobs > 0 {
                        return Err("Wait for workspace checkout to finish".to_owned());
                    }
                    let entry = self
                        .installed_assistants()
                        .into_iter()
                        .find(|a| a.id == addon)
                        .ok_or("The selected assistant addon is not installed")?;
                    if !entry.enabled {
                        return Err("Enable the selected assistant in Addons first".into());
                    }
                    if let Some(error) = entry.error {
                        return Err(error);
                    }
                    let caps = entry.capabilities.ok_or(
                        "Connect or update the selected assistant addon to load its capabilities",
                    )?;
                    if !caps.ready {
                        return Err(caps.status);
                    }
                    caps.validate(&session.selection)?;
                    if session.prompt.trim().is_empty() {
                        return Err("The issue prompt is empty".into());
                    }
                    if self.assistants.pending.values().any(|p| p.target == addon) {
                        return Err("A session is already starting in this assistant".into());
                    }
                    let target = self
                        .entries
                        .iter()
                        .find(|a| a.manifest.id == addon)
                        .unwrap();
                    let process = target
                        .process
                        .as_ref()
                        .filter(|p| p.ready)
                        .ok_or("The selected assistant is not connected")?;
                    self.assistants.next_id = self.assistants.next_id.wrapping_add(1).max(1);
                    let id = self.assistants.next_id;
                    process.send(Message::request(
                        id,
                        "assistant.start",
                        json!({"generation":self.context.generation,"session":session}),
                    ))?;
                    Ok((id, target.incarnation))
                })();
                match result {
                    Ok((id, incarnation)) => {
                        self.assistants.pending.insert(
                            id,
                            Pending {
                                source: task,
                                target: addon,
                                incarnation,
                                started: Instant::now(),
                            },
                        );
                    }
                    Err(error) => self.respond(task, ServiceReply::error("assistant", error)),
                }
            }
            _ => unreachable!(),
        }
        ctx.request_repaint();
    }
    pub(super) fn assistant_event(&mut self, addon: String, incarnation: u64, message: Message) {
        if !self.entries.iter().any(|entry| {
            entry.manifest.id == addon
                && entry.incarnation == incarnation
                && entry.process.is_some()
        }) {
            return;
        }
        if message.method.as_deref() == Some("assistant.capabilities") {
            let params = message.params.unwrap_or_default();
            if params["generation"].as_u64() == Some(self.context.generation) {
                if let Ok(caps) = serde_json::from_value(params["capabilities"].clone()) {
                    self.assistants
                        .capabilities
                        .insert(addon, (incarnation, self.context.generation, caps));
                }
            }
        } else if let Some(id) = message.id {
            let matches = self
                .assistants
                .pending
                .get(&id)
                .is_some_and(|p| p.target == addon && p.incarnation == incarnation);
            if matches {
                let pending = self.assistants.pending.remove(&id).unwrap();
                let reply =
                    serde_json::from_value::<ServiceReply>(message.result.unwrap_or_default())
                        .unwrap_or_else(|_| {
                            ServiceReply::error("assistant", "Invalid assistant session reply")
                        });
                if pending.source.call.generation == self.context.generation {
                    if reply.ok {
                        self.assistants.reveal = Some(addon);
                    }
                    self.respond(pending.source, reply);
                }
            }
        }
    }
    pub(super) fn poll_assistants(&mut self) {
        let expired: Vec<_> = self
            .assistants
            .pending
            .iter()
            .filter(|(_, p)| {
                p.started.elapsed() > Duration::from_secs(15)
                    || !self.entries.iter().any(|a| {
                        a.manifest.id == p.target
                            && a.enabled
                            && a.incarnation == p.incarnation
                            && a.process.is_some()
                    })
            })
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            let pending = self.assistants.pending.remove(&id).unwrap();
            self.respond(pending.source, ServiceReply::error("assistant",
                "Assistant session startup was not acknowledged. Check its panel before retrying."));
        }
        let entries = self.installed_assistants();
        let published = serde_json::to_string(&(self.context.generation, &entries)).unwrap();
        self.assistants.published.retain(|incarnation, _| {
            self.entries
                .iter()
                .any(|entry| entry.incarnation == *incarnation && entry.process.is_some())
        });
        for addon in self
            .entries
            .iter()
            .filter(|a| focus_addon_sdk::ISSUE_PROVIDERS.contains(&a.manifest.id.as_str()))
        {
            let Some(process) = addon.process.as_ref().filter(|process| process.ready) else {
                continue;
            };
            if self.assistants.published.get(&addon.incarnation) != Some(&published)
                && process
                    .send(Message::notification(
                        "assistants.changed",
                        json!({"generation":self.context.generation,"assistants":entries}),
                    ))
                    .is_ok()
            {
                self.assistants
                    .published
                    .insert(addon.incarnation, published.clone());
            }
        }
    }
    pub(super) fn cancel_assistant_requests(&mut self) {
        for (_, pending) in std::mem::take(&mut self.assistants.pending) {
            self.respond(
                pending.source,
                ServiceReply::error("context", "Workspace changed"),
            );
        }
        self.assistants.capabilities.clear();
        self.assistants.published.clear();
        self.assistants.reveal = None;
    }
}

#[cfg(test)]
mod tests;
