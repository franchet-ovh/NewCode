use crate::{GITLAB_ORIGIN, api::Host};
use focus_addon_sdk::Service;
use serde_json::{Value, json};
use url::Url;

pub(crate) fn configured_origin() -> Result<String, String> {
    let url = Url::parse(&focus_addon_sdk::gitlab_origin_setting())
        .map_err(|_| "Invalid FOCUS_GITLAB_ORIGIN")?;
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

pub(crate) fn project_path(instance: &str, remote: &str) -> Option<(String, String)> {
    let origin = Url::parse(instance).ok()?;
    let ssh_prefix = format!("git@{}:", origin.host_str()?);
    let path = if origin.port().is_none() && remote.starts_with(&ssh_prefix) {
        remote.strip_prefix(&ssh_prefix)?.to_owned()
    } else {
        let url = Url::parse(remote).ok()?;
        if url.query().is_some() || url.fragment().is_some() || url.password().is_some() {
            return None;
        }
        match url.scheme() {
            "https" if url.origin() == origin.origin() && url.username().is_empty() => (),
            "ssh"
                if origin.port().is_none()
                    && url.host_str() == origin.host_str()
                    && url.username() == "git" =>
            {
                ()
            }
            _ => return None,
        }
        url.path().strip_prefix('/')?.to_owned()
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (namespace, name) = path.rsplit_once('/')?;
    if path.split('/').any(|part| {
        matches!(part, "" | "." | "..")
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    }) {
        return None;
    }
    Some((namespace.into(), name.into()))
}

fn http_text(
    host: &mut impl Host,
    generation: u64,
    method: &str,
    url: String,
    body: Option<Value>,
) -> Result<String, String> {
    let origin = GITLAB_ORIGIN.get().ok_or("GitLab is not initialized")?;
    if !url
        .strip_prefix(origin)
        .is_some_and(|path| path.starts_with("/api/v4/"))
    {
        return Err("GitLab instance changed".into());
    }
    host.service(
        generation,
        Service::Http {
            method: method.into(),
            url,
            body,
            credential: true,
        },
    )?
    .result()
}

fn http(
    host: &mut impl Host,
    generation: u64,
    method: &str,
    url: String,
    body: Option<Value>,
) -> Result<Value, String> {
    let text = http_text(host, generation, method, url, body)?;
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).map_err(|_| "GitLab returned invalid JSON".into())
}

pub(crate) fn request(
    host: &mut impl Host,
    generation: u64,
    method: &str,
    endpoint: &str,
    mut body: Option<Value>,
) -> Result<Value, String> {
    let origin = GITLAB_ORIGIN.get().ok_or("GitLab is not initialized")?;
    if endpoint == "user" {
        return http(
            host,
            generation,
            method,
            format!("{origin}/api/v4/user"),
            body,
        );
    }
    let (path, query) = endpoint.split_once('?').unwrap_or((endpoint, ""));
    let project_prefix = format!("{origin}/api/v4/projects/");
    let path = path
        .strip_prefix(&project_prefix)
        .ok_or("GitLab instance changed")?;
    let (project, suffix) = path.split_once('/').unwrap_or((path, ""));
    let project_url = format!("{project_prefix}{project}");
    let parts: Vec<_> = suffix.split('/').collect();
    let mut method = method;
    let route = match parts.as_slice() {
        ["branches", ..] => format!("repository/{suffix}"),
        ["pulls", _iid, "merge"] => suffix.replacen("pulls", "merge_requests", 1),
        ["pulls", ..] => {
            if let Some(data) = body.as_mut() {
                *data = json!({"title":data["title"], "description":data["body"], "source_branch":data["head"], "target_branch":data["base"]});
            }
            suffix.replacen("pulls", "merge_requests", 1)
        }
        ["issues", iid, "comments"] => format!("issues/{iid}/notes"),
        ["issues", iid, "events"] => format!("issues/{iid}/resource_label_events"),
        ["issues", iid, "labels"] if method == "POST" => {
            let labels = body
                .as_ref()
                .and_then(|v| v["labels"].as_array())
                .ok_or("Missing labels")?;
            let labels = labels
                .iter()
                .map(|label| label.as_str().ok_or("Invalid label"))
                .collect::<Result<Vec<_>, _>>()?;
            body = Some(json!({"add_labels":labels.join(",")}));
            method = "PUT";
            format!("issues/{iid}")
        }
        ["issues", iid, "labels", label] if method == "DELETE" => {
            let label = decode(label)?;
            body = Some(json!({"remove_labels":label}));
            method = "PUT";
            format!("issues/{iid}")
        }
        ["labels"] if method == "POST" => {
            if let Some(value) = body.as_mut() {
                value["color"] = json!(format!("#{}", value["color"].as_str().unwrap_or_default()));
            }
            suffix.into()
        }
        _ => suffix.into(),
    };
    let mut url =
        Url::parse(&format!("{project_url}/{route}")).map_err(|_| "Invalid GitLab API route")?;
    if route.is_empty() {
        url = Url::parse(&project_url).map_err(|_| "Invalid project URL")?;
    }
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match (name.as_ref(), value.as_ref()) {
            ("state", "open") => {
                url.query_pairs_mut().append_pair("state", "opened");
            }
            ("state", "all") => (),
            ("head", value) => {
                let (_, branch) = value.split_once(':').ok_or("Missing source branch")?;
                url.query_pairs_mut().append_pair("source_branch", branch);
            }
            ("sort", "updated" | "created") => {
                url.query_pairs_mut()
                    .append_pair("order_by", &format!("{value}_at"));
            }
            ("direction", _) => {
                url.query_pairs_mut().append_pair("sort", &value);
            }
            _ => {
                url.query_pairs_mut().append_pair(&name, &value);
            }
        }
    }
    if matches!(parts.as_slice(), ["issues"] | ["pulls"]) && method == "GET" {
        url.query_pairs_mut().append_pair("scope", "all");
    }
    let is_mr = matches!(
        parts.as_slice(),
        ["pulls", ..] | ["issues", _, "related_merge_requests"]
    );
    let project_id = if is_mr {
        Some(
            http(host, generation, "GET", project_url, None)?["id"]
                .as_u64()
                .ok_or("Missing GitLab project identity")?,
        )
    } else {
        None
    };
    let slug = decode(project)?;
    let value = http(host, generation, method, url.into(), body)?;
    if let Some(iid) = parts.get(1).and_then(|iid| iid.parse::<u64>().ok())
        && (parts.len() == 2 || parts.get(2) == Some(&"merge"))
        && value["iid"].as_u64() != Some(iid)
    {
        return Err("GitLab returned a different issue or merge request IID".into());
    }
    Ok(normalize(value, &slug, project_id))
}

fn decode(encoded: &str) -> Result<String, String> {
    let param = format!("value={encoded}");
    url::form_urlencoded::parse(param.as_bytes())
        .next()
        .map(|(_, value)| value.into_owned())
        .ok_or("Invalid encoded path".into())
}

fn normalize(mut value: Value, slug: &str, project: Option<u64>) -> Value {
    if let Some(items) = value.as_array_mut() {
        for item in items {
            *item = normalize(std::mem::take(item), slug, project);
        }
        return value;
    }
    if !value.is_object() {
        return value;
    }
    if let Some(iid) = value["iid"].as_u64() {
        value["number"] = json!(iid);
        value["body"] = value["description"].clone();
        value["html_url"] = value["web_url"].clone();
        value["node_id"] = value["id"]
            .as_u64()
            .map(|id| json!(id.to_string()))
            .unwrap_or_default();
        if value["state"] == "opened" {
            value["state"] = json!("open");
        }
        if let Some(project) = project {
            let source = (value["source_project_id"].as_u64() == Some(project)).then_some(slug);
            let target = (value["target_project_id"].as_u64() == Some(project)).then_some(slug);
            value["head"] = json!({"ref":value["source_branch"], "sha":value["sha"], "repo":{"full_name":source}});
            value["base"] = json!({"ref":value["target_branch"], "repo":{"full_name":target}});
            value["mergeable"] =
                if value["detailed_merge_status"] == "conflict" || value["has_conflicts"] == true {
                    json!(false)
                } else if value["detailed_merge_status"] == "mergeable" {
                    json!(true)
                } else {
                    Value::Null
                };
            value["merged"] = json!(value["state"] == "merged");
        }
    }
    if let Some(labels) = value["labels"].as_array_mut() {
        for label in labels {
            if let Some(name) = label.as_str() {
                *label = json!({"name":name});
            }
        }
    }
    if value["commit"]["id"].is_string() {
        value["commit"]["sha"] = value["commit"]["id"].clone();
    }
    if value["action"] == "add" || value["action"] == "remove" {
        value["event"] = json!(if value["action"] == "add" {
            "labeled"
        } else {
            "unlabeled"
        });
        value["actor"] = actor(&value["user"]);
    }
    if value["author"].is_object() && value["body"].is_string() && value["iid"].is_null() {
        value["user"] = if value["system"] == false {
            actor(&value["author"])
        } else {
            Value::Null
        };
    }
    value["delete_branch_on_merge"] = value["remove_source_branch_after_merge"].clone();
    value
}

fn actor(user: &Value) -> Value {
    json!({"id":user["id"], "type":if user["bot"] == true { "Bot" } else { "User" }})
}

pub(crate) fn create_branch(
    host: &mut impl Host,
    generation: u64,
    project: &str,
    name: &str,
    sha: &str,
) -> Result<(), String> {
    if sha.is_empty() {
        return Err("Missing base commit".into());
    }
    http(
        host,
        generation,
        "POST",
        format!("{project}/repository/branches"),
        Some(json!({"branch":name,"ref":sha})),
    )?;
    Ok(())
}

pub(crate) fn validate_merge_head(pr: &Value, expected: &str) -> Result<(), String> {
    if expected.is_empty() || pr["head"]["sha"] != expected || pr["draft"] == true {
        return Err("The merge request head is missing, changed, or draft".into());
    }
    if matches!(
        pr["head_pipeline"]["status"].as_str(),
        Some("failed" | "canceled")
    ) {
        return Err("The merge request pipeline failed".into());
    }
    Ok(())
}

pub(crate) fn cleanup_checks_pass(pr: &Value) -> bool {
    pr["merged"] == true
        && (pr["head_pipeline"].is_null()
            || matches!(
                pr["head_pipeline"]["status"].as_str(),
                Some("success" | "skipped")
            ))
}

pub(crate) fn merge(
    host: &mut impl Host,
    generation: u64,
    project: &str,
    iid: u64,
    sha: &str,
) -> Result<(), String> {
    if sha.is_empty() {
        return Err("Missing merge request head SHA".into());
    }
    let info = http(host, generation, "GET", project.into(), None)?;
    if info["merge_trains_enabled"] == true {
        let url = format!("{project}/merge_trains/merge_requests/{iid}");
        match http(host, generation, "GET", url.clone(), None) {
            Ok(train)
                if train["merge_request"]["iid"].as_u64() == Some(iid)
                    && train["status"].as_str().is_some_and(|status| {
                        matches!(status, "idle" | "fresh" | "stale" | "merging")
                    }) =>
            {
                return Ok(());
            }
            Ok(_) => (),
            Err(error) if error.contains("404") => (),
            Err(error) => return Err(error),
        }
        http(
            host,
            generation,
            "POST",
            url,
            Some(json!({"sha":sha,"auto_merge":true,"squash":true})),
        )?;
    } else {
        http(
            host,
            generation,
            "PUT",
            format!("{project}/merge_requests/{iid}/merge"),
            Some(
                json!({"sha":sha,"auto_merge":true,"merge_when_pipeline_succeeds":true,"squash":true,"should_remove_source_branch":false}),
            ),
        )?;
    }
    Ok(())
}

pub(crate) fn merge_state(pr: &Value) -> Value {
    let status = pr["detailed_merge_status"].as_str().unwrap_or_default();
    let pipeline = &pr["head_pipeline"];
    let checks = match pipeline["status"].as_str() {
        Some("success" | "skipped") => "SUCCESS",
        Some("failed" | "canceled") if pipeline["sha"] == pr["sha"] => "FAILURE",
        None if pipeline.is_null() && (status == "mergeable" || pr["merged"] == true) => "SUCCESS",
        _ => "PENDING",
    };
    let mergeable = match status {
        "conflict" => "CONFLICTING",
        "mergeable" | "need_rebase" => "MERGEABLE",
        _ if checks == "FAILURE" => "BLOCKED",
        _ if pr["has_conflicts"] == true => "CONFLICTING",
        _ => "UNKNOWN",
    };
    json!({"node":{"mergeable":mergeable,
        "mergeStateStatus":if status == "need_rebase" { "BEHIND" } else { status },
        "commits":{"nodes":[{"commit":{"oid":pr["sha"],"statusCheckRollup":{
            "state":checks,"gitlab_pipeline":pipeline
        }}}]}
    }})
}

pub(crate) fn pipeline_details(
    host: &mut impl Host,
    generation: u64,
    endpoint: &str,
    pipeline: &Value,
) -> Result<String, String> {
    let id = pipeline["id"]
        .as_u64()
        .ok_or("Missing failed pipeline identity")?;
    let jobs = http(
        host,
        generation,
        "GET",
        format!("{endpoint}/pipelines/{id}/jobs?scope%5B%5D=failed&per_page=100"),
        None,
    )?;
    let mut details = format!("GitLab pipeline {id} failed\n");
    for job in jobs
        .as_array()
        .ok_or("Invalid pipeline jobs")?
        .iter()
        .take(3)
    {
        details.push_str(&format!(
            "- {}: {} ({})\n",
            job["name"], job["failure_reason"], job["web_url"]
        ));
        if let Some(id) = job["id"].as_u64()
            && let Ok(trace) = http_text(
                host,
                generation,
                "GET",
                format!("{endpoint}/jobs/{id}/trace"),
                None,
            )
        {
            let tail: String = trace
                .chars()
                .rev()
                .take(16000)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            details.push_str(&tail);
            details.push('\n');
        }
    }
    Ok(details)
}
