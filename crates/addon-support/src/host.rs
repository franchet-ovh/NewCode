//! Host RPC bridge for asynchronous calls and transactional workspace metadata.
use focus_addon_sdk::{Message, Service, ServiceCall, ServiceReply};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
    mpsc,
};

#[derive(Clone)]
pub struct Host {
    sender: mpsc::Sender<(ServiceCall, mpsc::Sender<ServiceReply>)>,
    generation: Arc<AtomicU64>,
    direct: Option<Arc<Direct>>,
}
impl Host {
    pub fn request(&self, service: Service) -> mpsc::Receiver<ServiceReply> {
        let (tx, rx) = mpsc::channel();
        let call = ServiceCall {
            generation: self.generation(),
            service,
        };
        if let Some(direct) = &self.direct
            && matches!(call.service, Service::AgentJobs { .. })
        {
            let id = direct.next.fetch_add(1, Ordering::Relaxed);
            {
                let mut pending = direct.pending.lock().unwrap();
                let Some(pending) = pending.as_mut() else {
                    return rx;
                };
                pending.insert(id, tx);
            }
            let result = focus_addon_sdk::write_message(
                &mut std::io::stdout().lock(),
                &Message::request(id, "host.call", call),
            );
            if result.is_err() {
                direct.take(id);
            }
        } else {
            let _ = self.sender.send((call, tx));
        }
        rx
    }
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn call(&self, service: Service) -> Result<ServiceReply, String> {
        self.request(service)
            .recv_timeout(std::time::Duration::from_secs(125))
            .map_err(|_| "Host service closed or timed out".into())
    }
}
pub(crate) struct Bridge {
    pub host: Host,
    receiver: mpsc::Receiver<(ServiceCall, mpsc::Sender<ServiceReply>)>,
    pending: std::collections::BTreeMap<u64, mpsc::Sender<ServiceReply>>,
    next: u64,
}
impl Bridge {
    pub fn new() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            host: Host {
                sender,
                generation: Arc::new(AtomicU64::new(0)),
                direct: None,
            },
            receiver,
            pending: Default::default(),
            next: 0,
        }
    }
    pub fn enable_metadata_calls(&mut self) -> Arc<Direct> {
        let direct = Arc::new(Direct {
            next: AtomicU64::new(1 << 62),
            pending: Mutex::new(Some(Default::default())),
        });
        self.host.direct = Some(direct.clone());
        direct
    }

    pub fn generation(&mut self, generation: u64) {
        self.host.generation.store(generation, Ordering::SeqCst);
    }
    pub fn flush(&mut self, output: &mut impl std::io::Write) -> Result<(), String> {
        while let Ok((call, tx)) = self.receiver.try_recv() {
            self.next += 1;
            self.pending.insert(self.next, tx);
            focus_addon_sdk::write_message(output, &Message::request(self.next, "host.call", call))
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    pub fn reply(&mut self, message: Message) {
        if let Some(tx) = message.id.and_then(|id| self.pending.remove(&id)) {
            let reply = message
                .result
                .and_then(|value| serde_json::from_value(value).ok())
                .unwrap_or_else(|| ServiceReply::error("host", "Invalid host response"));
            let _ = tx.send(reply);
        }
    }
}

#[cfg(test)]
mod tests;

/// Workspace metadata replies can arrive while a panel handles an Agents request.
pub(crate) struct Direct {
    next: AtomicU64,
    pending: Mutex<Option<PendingReplies>>,
}

type PendingReplies = std::collections::BTreeMap<u64, mpsc::Sender<ServiceReply>>;

impl Direct {
    fn take(&self, id: u64) -> Option<mpsc::Sender<ServiceReply>> {
        self.pending.lock().unwrap().as_mut()?.remove(&id)
    }

    pub fn reply(&self, message: &Message) -> bool {
        if message.method.is_none()
            && let Some(sender) = message.id.and_then(|id| self.take(id))
        {
            let reply = message
                .result
                .clone()
                .and_then(|value| serde_json::from_value(value).ok())
                .unwrap_or_else(|| ServiceReply::error("host", "Invalid host response"));
            let _ = sender.send(reply);
            return true;
        }
        false
    }

    pub fn close(&self) {
        self.pending.lock().unwrap().take();
    }
}
