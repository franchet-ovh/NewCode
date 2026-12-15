use focus_addon_sdk::{Connection, GitOperation, Service, ServiceReply, View};
use serde_json::{Value, json};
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
#[derive(Default)]
pub struct Api {
    pub no_gh: bool,
}
impl Api {
    pub fn request(
        &mut self,
        host: &mut impl Host,
        generation: u64,
        method: &str,
        endpoint: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        if crate::provider() == "gitlab" {
            return crate::gitlab::request(host, generation, method, endpoint, body);
        }
        crate::github::request(host, generation, method, endpoint, body, &mut self.no_gh)
    }
    pub fn graphql(
        &mut self,
        host: &mut impl Host,
        generation: u64,
        query: &str,
        variables: Value,
    ) -> Result<Value, String> {
        self.request(
            host,
            generation,
            "POST",
            "graphql",
            Some(json!({"query":query,"variables":variables})),
        )
        .map(|v| v["data"].clone())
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
pub fn segment(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}
pub fn string(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}
