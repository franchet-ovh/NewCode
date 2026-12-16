//! Translate the panel's operations to the OpenCode 2 HTTP API.
use super::{Request, worker::Connection};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

pub(super) fn execute(
    connection: &Connection,
    cwd: &Path,
    request: &Request,
) -> Result<Value, String> {
    let get = |path: &str, directory| call(connection, "GET", path, directory, None);
    let location = Some(("location[directory]", cwd));
    let method = request.method.as_str();
    let (path, query) = request.path.split_once('?').unwrap_or((&request.path, ""));
    let body = request.body.as_ref();
    match (method, path) {
        ("GET", "/provider") => {
            let providers = get("/api/provider", location)?;
            let models = get("/api/model", location)?;
            let default = get("/api/model/default", location)?;
            catalog(providers, models, default)
        }
        ("GET", "/agent") => {
            let response = get("/api/agent", location)?;
            Ok(Value::Array(rows(&response)?.iter().map(|agent| {
                json!({"name":agent["id"], "hidden":agent["hidden"], "mode":agent["mode"]})
            }).collect()))
        }
        ("GET", "/session/status") => Ok(get("/api/session/active", None)?["data"].clone()),
        ("GET", "/session") => {
            let limit = parameter(query, "limit").unwrap_or_else(|| "50".into());
            let url = query_path(
                "/api/session",
                &[
                    ("parentID", "null"),
                    ("archived", "false"),
                    ("order", "desc"),
                    ("limit", &limit),
                ],
            );
            let response = get(&url, Some(("directory", cwd)))?;
            Ok(Value::Array(
                rows(&response)?.iter().cloned().map(session_info).collect(),
            ))
        }
        ("POST", "/session") => {
            let body = body.unwrap_or(&Value::Null);
            let options =
                json!({"title":body["title"], "location":{"directory":cwd.to_string_lossy()}});
            Ok(session_info(
                call(connection, method, "/api/session", None, Some(&options))?["data"].clone(),
            ))
        }
        ("GET", p) if p.starts_with("/session/") && p.ends_with("/message") => {
            let limit = parameter(query, "limit").unwrap_or_else(|| "100".into());
            let mut params = vec![("limit", limit.as_str())];
            let cursor = parameter(query, "before");
            if let Some(cursor) = &cursor {
                params.push(("cursor", cursor));
            } else {
                params.push(("order", "desc"));
            }
            let url = query_path(&format!("/api{p}"), &params);
            let response = get(&url, None)?;
            let session = p
                .trim_start_matches("/session/")
                .trim_end_matches("/message");
            let data: Vec<_> = rows(&response)?
                .iter()
                .rev()
                .filter_map(|row| message(session, row))
                .collect();
            Ok(json!({"data":data, "cursor":response["cursor"]["next"]}))
        }
        ("POST", p) if p.starts_with("/session/") && p.ends_with("/prompt_async") => {
            let session_path = format!("/api{}", p.trim_end_matches("/prompt_async"));
            prompt_session(connection, &session_path, body.unwrap_or(&Value::Null))
        }
        ("POST", p) if p.starts_with("/session/") && p.ends_with("/abort") => {
            let session = format!("/api{}", p.trim_end_matches("/abort"));
            if let Some(prompt) = body.and_then(|body| body["prompt"].as_str()) {
                // A delivered prompt has already left the inbox. Interrupt it below.
                let _ = call(
                    connection,
                    "DELETE",
                    &format!("{session}/inbox/{prompt}"),
                    None,
                    None,
                );
            }
            call(
                connection,
                method,
                &format!("{session}/interrupt?resume=false"),
                None,
                None,
            )
        }
        ("GET" | "DELETE", p) if p.starts_with("/session/") => {
            let response = call(connection, method, &format!("/api{p}"), None, body)?;
            Ok(if method == "GET" {
                session_info(response["data"].clone())
            } else {
                response
            })
        }
        (_, p) if p.starts_with("/api/") => call(connection, method, &request.path, None, body),
        _ => Err("OpenCode 2 does not support this addon operation".into()),
    }
}

fn call(
    connection: &Connection,
    method: &str,
    path: &str,
    directory: Option<(&str, &Path)>,
    body: Option<&Value>,
) -> Result<Value, String> {
    connection.raw(method, path, directory, body, Duration::from_secs(10))
}

fn prompt_session(
    connection: &Connection,
    session_path: &str,
    body: &Value,
) -> Result<Value, String> {
    let text = body
        .pointer("/parts/0/text")
        .and_then(Value::as_str)
        .ok_or("Missing OpenCode prompt text")?;
    if let Some(agent) = body["agent"].as_str().filter(|agent| !agent.is_empty()) {
        call(
            connection,
            "POST",
            &format!("{session_path}/agent"),
            None,
            Some(&json!({"agent":agent})),
        )?;
    }
    if let (Some(provider), Some(model)) = (
        body["model"]["providerID"].as_str(),
        body["model"]["modelID"].as_str(),
    ) {
        let mut model = json!({"providerID":provider, "id":model});
        if let Some(variant) = body["variant"]
            .as_str()
            .filter(|variant| !variant.is_empty())
        {
            model["variant"] = json!(variant);
        }
        call(
            connection,
            "POST",
            &format!("{session_path}/model"),
            None,
            Some(&json!({"model":model})),
        )?;
    }
    let accepted = call(
        connection,
        "POST",
        &format!("{session_path}/prompt"),
        None,
        Some(&json!({"text":text,"delivery":"queue","resume":true})),
    )?;
    if accepted["data"]["id"].as_str().is_none_or(str::is_empty) {
        return Err("OpenCode did not confirm the prompt. Refresh history before retrying.".into());
    }
    Ok(accepted)
}

pub(crate) fn query_path(path: &str, pairs: &[(&str, &str)]) -> String {
    let query = reqwest::Url::parse_with_params("http://localhost", pairs).expect("fixed URL");
    format!("{path}?{}", query.query().unwrap_or_default())
}

fn parameter(query: &str, key: &str) -> Option<String> {
    let url = reqwest::Url::parse(&format!("http://localhost/?{query}")).ok()?;
    url.query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

pub(crate) fn rows(response: &Value) -> Result<&[Value], String> {
    response["data"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "OpenCode 2 returned an invalid list".into())
}

fn catalog(providers: Value, models: Value, default: Value) -> Result<Value, String> {
    let mut all = Vec::new();
    let mut connected = Vec::new();
    let models = rows(&models)?;
    for provider in rows(&providers)? {
        let Some(id) = provider["id"].as_str() else {
            continue;
        };
        if provider["activation"] == "disabled" {
            continue;
        }
        let mut entries = serde_json::Map::new();
        for model in models
            .iter()
            .filter(|model| model["providerID"] == id && model["enabled"] == true)
        {
            if model["type"].as_str().is_some_and(|kind| kind != "chat") {
                continue;
            }
            let Some(model_id) = model["id"].as_str() else {
                continue;
            };
            let variants: serde_json::Map<_, _> = model["variants"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| Some((v["id"].as_str()?.into(), json!({}))))
                .collect();
            entries.insert(
                model_id.into(),
                json!({"name":model["name"],"variants":variants,"limit":model["limit"]}),
            );
        }
        if !entries.is_empty() {
            connected.push(id);
            all.push(json!({"id":id,"name":provider["name"],"models":entries}));
        }
    }
    let mut defaults = serde_json::Map::new();
    if let Some(provider) = default["data"]["providerID"].as_str() {
        defaults.insert(provider.into(), default["data"]["id"].clone());
    }
    Ok(json!({"all":all,"connected":connected,"default":defaults}))
}

fn session_info(mut session: Value) -> Value {
    if session.is_object() {
        session["directory"] = session["location"]["directory"].clone();
    }
    session
}

fn message(session: &str, row: &Value) -> Option<Value> {
    let id = row["id"].as_str()?;
    let role = row["type"].as_str()?;
    let info = json!({
        "id":id, "role":role, "sessionID":session, "agent":row["agent"],
        "time":row["time"], "tokens":row["tokens"], "cost":row["cost"],
        "finish":row["finish"], "error":row["error"],
    });
    let parts: Vec<_> = match role {
        "user" => vec![json!({"id":"user","type":"text","text":row["text"]})],
        "assistant" => row["content"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter(|(_, content)| content.is_object())
            .map(|(index, content)| {
                let mut part = content.clone();
                if content["type"] == "tool" {
                    part["tool"] = content["name"].clone();
                    if let Some(items) = content["state"]["content"].as_array() {
                        let output = items
                            .iter()
                            .filter_map(|item| item["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n");
                        part["state"]["output"] = json!(output);
                    }
                    if let Some(message) = content["state"]["error"]["message"].as_str() {
                        part["state"]["error"] = json!(message);
                    }
                } else {
                    part["id"] = json!(format!(
                        "{}:{index}",
                        content["type"].as_str().unwrap_or_default()
                    ));
                }
                part
            })
            .collect(),
        _ => return None,
    };
    Some(json!({"info":info,"parts":parts,"id":id}))
}
