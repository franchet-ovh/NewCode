//! Asynchronous host RPC bridge. Blocking calls are intended for background workers only.
use focus_addon_sdk::{Message, Service, ServiceCall, ServiceReply};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
    mpsc,
};

#[derive(Clone)]
pub struct Host {
    sender: mpsc::Sender<(Service, mpsc::Sender<ServiceReply>)>,
    generation: Arc<AtomicU64>,
}
impl Host {
    pub fn request(&self, service: Service) -> mpsc::Receiver<ServiceReply> {
        let (tx, rx) = mpsc::channel();
        let _ = self.sender.send((service, tx));
        rx
    }
    pub fn call(&self, service: Service) -> Result<ServiceReply, String> {
        self.request(service)
            .recv_timeout(std::time::Duration::from_secs(125))
            .map_err(|_| "Host service closed or timed out".into())
    }
}
pub(crate) struct Bridge {
    pub host: Host,
    receiver: mpsc::Receiver<(Service, mpsc::Sender<ServiceReply>)>,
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
            },
            receiver,
            pending: Default::default(),
            next: 0,
        }
    }
    pub fn generation(&mut self, generation: u64) {
        self.host.generation.store(generation, Ordering::SeqCst);
    }
    pub fn flush(&mut self, output: &mut impl std::io::Write) -> Result<(), String> {
        while let Ok((service, tx)) = self.receiver.try_recv() {
            self.next += 1;
            self.pending.insert(self.next, tx);
            focus_addon_sdk::write_message(
                output,
                &Message::request(
                    self.next,
                    "host.call",
                    ServiceCall {
                        generation: self.host.generation.load(Ordering::SeqCst),
                        service,
                    },
                ),
            )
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
mod tests {
    use super::*;
    #[test]
    fn calls_use_current_generation_and_match_responses_by_id() {
        let mut bridge = Bridge::new();
        let response = bridge.host.request(Service::Agents);
        bridge.generation(7);
        let mut output = Vec::new();
        bridge.flush(&mut output).unwrap();
        let message = focus_addon_sdk::read_message(&mut std::io::Cursor::new(output))
            .unwrap()
            .unwrap();
        assert_eq!(message.params.as_ref().unwrap()["generation"], 7);
        bridge.reply(Message::response(
            message.id.unwrap(),
            ServiceReply::success("[]"),
        ));
        assert_eq!(response.recv().unwrap().output, "[]");
    }
    #[test]
    fn shutdown_unblocks_background_callers() {
        let mut bridge = Bridge::new();
        let response = bridge.host.request(Service::Agents);
        bridge.flush(&mut Vec::new()).unwrap();
        drop(bridge);
        assert!(response.recv().is_err());
    }
}
