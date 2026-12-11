//! Host services. Credentials never enter the executable-addon protocol.
pub(super) mod git;
use crate::dev_container::Runtime;
use base64::Engine;
use focus_addon_sdk::{GitOperation, Manifest, Service, ServiceReply};
use std::{
    io::Read,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

pub(super) fn entry(manifest: &Manifest) -> Result<keyring::Entry, String> {
    let origin = credential_origin(manifest)?;

    keyring::Entry::new(
        &format!("focus-editor.addon.{}", manifest.id),
        origin.as_str(),
    )
    .map_err(|_| "The OS credential store is unavailable or locked. Unlock it and retry.".into())
}
pub(super) fn credential_origin(manifest: &Manifest) -> Result<String, String> {
    let spec = manifest
        .credential
        .as_ref()
        .ok_or("This addon does not declare credentials")?;
    if manifest.id != "gitlab" {
        return Ok(spec.origin.clone());
    }
    let raw = focus_addon_sdk::gitlab_origin_setting();
    let url = reqwest::Url::parse(&raw).map_err(|_| "Invalid FOCUS_GITLAB_ORIGIN")?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err("FOCUS_GITLAB_ORIGIN must be an HTTPS origin".into());
    }
    Ok(url.origin().ascii_serialization())
}

pub(super) fn gitlab_issue_closed(manifest: &Manifest, key: &str) -> Result<bool, String> {
    let (project, iid) = key.rsplit_once('#').ok_or("Invalid GitLab issue key")?;
    let origin = credential_origin(manifest)?;
    let project = project
        .strip_prefix(&format!("{origin}/"))
        .ok_or("GitLab instance changed")?;
    if project.split('/').count() < 2
        || project.split('/').any(|part| {
            matches!(part, "" | "." | "..")
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    {
        return Err("Invalid GitLab project path".into());
    }
    let iid = iid
        .parse::<u64>()
        .ok()
        .filter(|id| *id != 0)
        .ok_or("Invalid GitLab issue IID")?;
    let project = project.replace('/', "%2F");
    let reply = http(
        manifest,
        "GET",
        &format!("{origin}/api/v4/projects/{project}/issues/{iid}"),
        None,
        true,
    );
    let response: serde_json::Value =
        serde_json::from_str(&reply.result()?).map_err(|_| "Invalid GitLab issue response")?;
    match (response["iid"].as_u64(), response["state"].as_str()) {
        (Some(id), Some("closed")) if id == iid => Ok(true),
        (Some(id), Some("opened")) if id == iid => Ok(false),
        _ => Err("Invalid GitLab issue response".into()),
    }
}

fn token(manifest: &Manifest) -> Option<String> {
    entry(manifest).ok()?.get_password().ok()
}

pub(super) fn execute(
    manifest: &Manifest,
    workspace: Option<&Path>,
    runtime: Option<&Runtime>,
    service: Service,
) -> ServiceReply {
    let started = Instant::now();
    let reply = match service {
        Service::RemoveAgentJob { .. }
        | Service::DeleteAgentIssue { .. }
        | Service::PruneClosedAgentIssue { .. }
        | Service::AgentFetch { .. }
        | Service::CancelAgentFetch { .. }
        | Service::GithubQueue { .. }
        | Service::GitlabQueue { .. }
        | Service::SyncGitlabWorkflow
        | Service::PrepareGitlabIssue { .. }
        | Service::SyncGithubWorkflow
        | Service::PrepareGithubIssue { .. }
        | Service::AgentTaskSummary
        | Service::ManageAddons
        | Service::OpenWorkspace { .. } => {
            ServiceReply::error("host", "Must be routed by the editor")
        }
        Service::Assistants
        | Service::StartAssistant { .. }
        | Service::AgentSession { .. }
        | Service::AgentHarness
        | Service::Agents
        | Service::StartAgent { .. }
        | Service::AgentGit { .. }
        | Service::AgentUpdate { .. } => {
            ServiceReply::error("host", "Assistant requests must be routed by the editor")
        }
        Service::Run {
            program,
            args,
            input,
            credential,
        } => {
            let mut command = Command::new(&program);
            command.args(&args);
            if let Some(workspace) = workspace {
                command.current_dir(workspace);
            }
            command
                .env("GH_PROMPT_DISABLED", "1")
                .env("GH_PAGER", "cat")
                .env_remove("GH_DEBUG");
            let secret = if credential {
                match &manifest.credential {
                    Some(spec) if manifest.id != "gitlab" && program == spec.program => {
                        token(manifest)
                    }
                    _ => {
                        return ServiceReply::error(
                            "credential_scope",
                            "This tool cannot receive the addon's credential",
                        );
                    }
                }
            } else {
                None
            };
            if let (Some(spec), Some(secret)) = (&manifest.credential, &secret) {
                command.env(&spec.environment, secret);
            }
            run(command, input, secret.as_deref())
        }
        Service::Http {
            method,
            url,
            body,
            credential,
        } => http(manifest, &method, &url, body, credential),
        Service::Git { operation } => match workspace {
            Some(workspace) => git::execute(manifest, workspace, runtime, operation),
            None => ServiceReply::error("workspace", "Open a workspace first"),
        },
    };
    log::debug!(
        "Addon service addon={} success={} elapsed_ms={}",
        manifest.id,
        reply.ok,
        started.elapsed().as_millis()
    );
    reply
}

pub(super) fn github_issue_closed(manifest: &Manifest, key: &str) -> Result<bool, String> {
    let (repo, number) = key.rsplit_once('#').ok_or("Invalid GitHub issue key")?;
    let (owner, name) = repo.split_once('/').ok_or("Invalid GitHub repository")?;
    let number: u64 = number
        .parse()
        .ok()
        .filter(|number| *number > 0)
        .ok_or("Invalid GitHub issue number")?;
    if owner.is_empty()
        || !owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || matches!(name, "" | "." | "..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err("Invalid GitHub repository".into());
    }

    let endpoint = format!("repos/{owner}/{name}/issues/{number}");
    let mut reply = execute(
        manifest,
        None,
        None,
        Service::Run {
            program: "gh".into(),
            args: [
                "api",
                "--hostname",
                "github.com",
                "--method",
                "GET",
                &endpoint,
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            input: None,
            credential: true,
        },
    );
    if reply.code == "missing_tool" {
        reply = http(
            manifest,
            "GET",
            &format!("https://api.github.com/{endpoint}"),
            None,
            true,
        );
    }
    if !reply.ok {
        return Err(format!("GitHub issue lookup failed ({})", reply.code));
    }
    github_issue_response(&reply.output, number)
}

fn github_issue_response(output: &str, number: u64) -> Result<bool, String> {
    let issue: serde_json::Value =
        serde_json::from_str(output).map_err(|_| "Invalid GitHub issue response")?;
    if issue["number"].as_u64() == Some(number) && issue.get("pull_request").is_none() {
        match issue["state"].as_str() {
            Some("closed") => return Ok(true),
            Some("open") => return Ok(false),
            _ => {}
        }
    }
    Err("Invalid GitHub issue response".into())
}

fn http(
    manifest: &Manifest,
    method: &str,
    url: &str,
    body: Option<serde_json::Value>,
    credential: bool,
) -> ServiceReply {
    let request = || -> Result<ServiceReply, String> {
        let url = reqwest::Url::parse(url).map_err(|_| "Invalid request URL")?;
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
            return Err("Requests require HTTPS without credentials in the URL".into());
        }
        let secret = if credential {
            let origin = reqwest::Url::parse(&credential_origin(manifest)?)
                .map_err(|_| "Invalid credential origin")?;
            if url.origin() != origin.origin() {
                return Err("Credential destination does not match the addon manifest".into());
            }
            token(manifest)
        } else {
            None
        };
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "Cannot initialize HTTPS")?;
        let mut request = client
            .request(method.parse().map_err(|_| "Invalid HTTP method")?, url)
            .header("User-Agent", "focus-editor-addons/1")
            .header("Accept", "application/json");
        if let Some(secret) = &secret {
            request = if manifest.id == "gitlab" {
                let mut header = reqwest::header::HeaderValue::from_str(secret)
                    .map_err(|_| "Invalid GitLab token")?;
                header.set_sensitive(true);
                request.header("PRIVATE-TOKEN", header)
            } else {
                request.bearer_auth(secret)
            };
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .map_err(|_| "HTTPS request failed. Check the remote state before retrying a write.")?;
        let status = response.status();
        let limited = status.as_u16() == 429
            || (status.as_u16() == 403
                && response
                    .headers()
                    .get("x-ratelimit-remaining")
                    .is_some_and(|v| v == "0"));
        let retry = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .or_else(|| {
                response
                    .headers()
                    .get("x-ratelimit-reset")?
                    .to_str()
                    .ok()?
                    .parse::<u64>()
                    .ok()
                    .map(|reset| {
                        reset
                            .saturating_sub(
                                std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .unwrap_or_default()
                                    .as_secs(),
                            )
                            .max(1)
                    })
            })
            .unwrap_or(60);
        let mut bytes = Vec::new();
        response
            .take((focus_addon_sdk::MAX_MESSAGE + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| "Cannot read HTTPS response")?;
        if bytes.len() > focus_addon_sdk::MAX_MESSAGE {
            return Err("Remote response exceeds the addon size limit".into());
        }
        let text = scrub(&String::from_utf8_lossy(&bytes), secret.as_deref());
        Ok(if limited {
            ServiceReply::error(
                "rate_limit",
                format!("Rate limit reached. Retry after {retry} seconds."),
            )
        } else if status.is_success() {
            ServiceReply::success(text)
        } else {
            ServiceReply::error("http", format!("HTTP {status}: {text}"))
        })
    };
    request().unwrap_or_else(|error| ServiceReply::error("http", error))
}

pub(super) use focus_addon_support::agent::{run, run_cancelled, scrub};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn github_issue_closure_requires_the_expected_issue_and_known_state() {
        assert_eq!(
            github_issue_response(r#"{"number":42,"state":"closed"}"#, 42),
            Ok(true)
        );
        assert_eq!(
            github_issue_response(r#"{"number":42,"state":"open"}"#, 42),
            Ok(false)
        );
        for output in [
            "invalid JSON",
            r#"{"number":41,"state":"closed"}"#,
            r#"{"number":42,"state":"unknown"}"#,
            r#"{"number":42,"state":"closed","pull_request":{}}"#,
        ] {
            assert!(github_issue_response(output, 42).is_err());
        }
    }

    #[test]
    fn redacts_raw_and_encoded_tokens() {
        let secret = "test-private-value";
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{secret}"));
        let result = scrub(&format!("{secret} {encoded}"), Some(secret));
        assert_eq!(result, "[redacted] [redacted]");
    }
    #[test]
    fn refuses_credential_forwarding_to_a_different_origin() {
        let manifest = Manifest {
            id: "fixture".into(),
            name: "Fixture".into(),
            version: "1".into(),
            protocol: 1,
            executable: "program".into(),
            icon: "icon.png".into(),
            description: String::new(),
            publisher: String::new(),
            target: None,
            credential: Some(focus_addon_sdk::Credential {
                origin: "https://api.github.com".into(),
                program: "gh".into(),
                environment: "GH_TOKEN".into(),
                git_origin: Some("https://github.com".into()),
                instructions: String::new(),
            }),
            ..Default::default()
        };
        let reply = execute(
            &manifest,
            None,
            None,
            Service::Http {
                method: "GET".into(),
                url: "https://other.example.invalid/".into(),
                body: None,
                credential: true,
            },
        );
        assert!(!reply.ok);
        assert!(reply.output.contains("does not match"));
        let reply = execute(
            &manifest,
            None,
            None,
            Service::Run {
                program: "other-tool".into(),
                args: vec![],
                input: None,
                credential: true,
            },
        );
        assert_eq!(reply.code, "credential_scope");
    }
}
