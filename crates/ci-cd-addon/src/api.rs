use focus_addon_sdk::{Connection, GitOperation, Service, ServiceReply, View};
use std::io::{BufRead, Write};

pub trait Host {
    fn service(&mut self, generation: u64, service: Service) -> Result<ServiceReply, String>;
    fn publish(&mut self, view: &View) -> Result<(), String>;
}
impl<R: BufRead, W: Write> Host for Connection<R, W> {
    fn service(&mut self, generation: u64, service: Service) -> Result<ServiceReply, String> {
        self.call(generation, service).map_err(|e| e.to_string())
    }
    fn publish(&mut self, view: &View) -> Result<(), String> {
        self.view(view).map_err(|e| e.to_string())
    }
}
pub fn git(
    host: &mut impl Host,
    generation: u64,
    operation: GitOperation,
) -> Result<String, String> {
    host.service(generation, Service::Git { operation })?
        .result()
}
pub fn read(host: &mut impl Host, generation: u64, args: &[&str]) -> Result<String, String> {
    git(
        host,
        generation,
        GitOperation::Read {
            args: args.iter().map(|s| s.to_string()).collect(),
        },
    )
}
