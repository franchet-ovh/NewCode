//! Agents jobs on the OpenCode 2 inbox and execution API.
use super::{
    check_cancel, check_input, emit_usage, message_usage, prompt_body, request, session_error,
    session_options, validate,
};
use crate::opencode_server::{Server, v2};
use focus_addon_sdk::{AgentResult, AgentWorkerEvent, AgentWorkerInput};
use serde_json::{Value, json};
use std::{path::Path, sync::atomic::AtomicBool, time::Duration};

pub(super) fn run_session(
    server: &mut Server,
    cwd: &Path,
    input: &AgentWorkerInput,
    cancel: &AtomicBool,
    mut emit: impl FnMut(AgentWorkerEvent) -> Result<(), String>,
) -> Result<(), String> {
    check_cancel(cancel)?;
    let planning = input.session.selection.mode == "plan";
    let mut body = prompt_body(input)?;
    let text = body["parts"][0]["text"]
        .as_str()
        .ok_or("Missing OpenCode prompt")?;
    let schema = &body["format"]["schema"];
    body["parts"][0]["text"] = json!(format!(
        "{text}\n\nAfter finishing the work, return exactly one JSON object matching this schema, with no prose outside it:\n{schema}"
    ));

    let options = session_options(input, cwd);
    let permissions = permissions(&options)?;
    let session = if let Some(id) = &input.resume {
        super::validate_session_id(id)?;
        let path = format!("/api/session/{id}");
        let session = request(server, "GET", path.clone(), None, None)?;
        let location = session["data"]["location"]["directory"]
            .as_str()
            .ok_or("OpenCode did not return the retained session's location")?;
        if Path::new(location)
            .canonicalize()
            .map_err(|error| error.to_string())?
            != cwd.canonicalize().map_err(|error| error.to_string())?
        {
            return Err("The retained OpenCode session belongs to another workspace".into());
        }
        let status = request(server, "GET", "/session/status".into(), None, None)?;
        let inbox = request(server, "GET", format!("{path}/inbox"), None, None)?;
        if status.get(id).is_some() || !v2::rows(&inbox)?.is_empty() {
            return Err("The retained OpenCode session is active or has queued messages".into());
        }
        request(
            server,
            "PATCH",
            path,
            Some(json!({"permissions":permissions})),
            None,
        )?;
        id.clone()
    } else {
        let session = request(
            server,
            "POST",
            "/api/session".into(),
            Some(json!({
                "title":options["title"], "location":{"directory":cwd.to_string_lossy()}, "permissions":permissions,
            })),
            None,
        )?;
        session["data"]["id"]
            .as_str()
            .ok_or("OpenCode did not return a session ID")?
            .to_owned()
    };
    emit(AgentWorkerEvent {
        session_id: Some(session.clone()),
        message: Some("OpenCode is implementing and validating the issue".into()),
        ..Default::default()
    })?;
    check_cancel(cancel)?;

    let mut queued = None;
    let result = (|| {
        let accepted = request(
            server,
            "POST",
            format!("/session/{session}/prompt_async"),
            Some(body),
            None,
        )?;
        queued = Some(
            accepted["data"]["id"]
                .as_str()
                .ok_or("OpenCode did not confirm the queued prompt")?
                .to_owned(),
        );
        run_turn(
            server,
            &session,
            queued.as_deref().unwrap(),
            planning,
            cancel,
            &mut emit,
        )
    })();
    if result.is_err() {
        let body = queued.map(|prompt| json!({"prompt":prompt}));
        let _ = request(
            server,
            "POST",
            format!("/session/{session}/abort"),
            body,
            None,
        );
    }
    result
}

fn permissions(options: &Value) -> Result<Vec<Value>, String> {
    let rules = options["permission"]
        .as_array()
        .ok_or("Missing OpenCode session permissions")?;
    Ok(rules
        .iter()
        .filter_map(|rule| {
            let action = match rule["permission"].as_str()? {
                "bash" => "shell",
                "task" => "subagent",
                "write" => return None, // OpenCode 2 uses the existing edit rule for write and patch.
                action => action,
            };
            Some(json!({"action":action,"resource":rule["pattern"],"effect":rule["action"]}))
        })
        .collect())
}

fn run_turn(
    server: &mut Server,
    session: &str,
    prompt: &str,
    planning: bool,
    cancel: &AtomicBool,
    emit: &mut impl FnMut(AgentWorkerEvent) -> Result<(), String>,
) -> Result<(), String> {
    let mut usage = std::collections::BTreeMap::new();
    loop {
        check_cancel(cancel)?;
        for (resource, kind) in [("permission", "permission.asked"), ("form", "form.created")] {
            let response = request(
                server,
                "GET",
                format!("/api/session/{session}/{resource}"),
                None,
                Some(session),
            )?;
            if let Some(pending) = v2::rows(&response)?.first() {
                let data = if resource == "form" {
                    json!({"form":pending})
                } else {
                    pending.clone()
                };
                check_input(&json!({"type":kind,"data":data}))?;
            }
        }

        let messages = turn_messages(server, session, prompt, cancel)?;
        for row in &messages {
            if let (Some(id), Some(tokens)) = (row["id"].as_str(), message_usage(row)) {
                emit_usage(&mut usage, id, tokens, emit)?;
            }
        }
        if let Some(result) = completed_result(&messages, planning)? {
            return emit(AgentWorkerEvent {
                result: Some(result),
                ..Default::default()
            });
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

// Read newest first and stop at this prompt. Earlier results and tokens are out of scope.
fn turn_messages(
    server: &mut Server,
    session: &str,
    prompt: &str,
    cancel: &AtomicBool,
) -> Result<Vec<Value>, String> {
    let path = format!("/api/session/{session}/message");
    let mut cursor: Option<String> = None;
    let mut messages = Vec::new();
    loop {
        check_cancel(cancel)?;
        let params = if let Some(cursor) = &cursor {
            [("limit", "100"), ("cursor", cursor.as_str())]
        } else {
            [("limit", "100"), ("order", "desc")]
        };
        let response = request(
            server,
            "GET",
            v2::query_path(&path, &params),
            None,
            Some(session),
        )?;
        for row in v2::rows(&response)? {
            if row["type"] == "user" {
                if row["id"] == prompt {
                    messages.reverse();
                    return Ok(messages);
                }
                // The prompt may still be queued. Ignore anything from a different turn.
                return Ok(Vec::new());
            }
            messages.push(row.clone());
        }
        let Some(next) = response["cursor"]["next"].as_str() else {
            return Ok(Vec::new());
        };
        if cursor.as_deref() == Some(next) {
            return Err("OpenCode returned a repeated message cursor".into());
        }
        cursor = Some(next.to_owned());
    }
}

fn completed_result(rows: &[Value], planning: bool) -> Result<Option<AgentResult>, String> {
    let Some(terminal) = rows.iter().rev().find(|row| row["type"] == "idle") else {
        return Ok(None);
    };
    if terminal["outcome"] != "succeeded" {
        return Err(session_error(
            &terminal["error"],
            "OpenCode did not complete the Agents turn",
        ));
    }
    let final_message = rows
        .iter()
        .rev()
        .find(|row| row["type"] == "assistant")
        .filter(|row| {
            !row["time"]["completed"].is_null() && row["error"].is_null() && row["finish"] == "stop"
        })
        .ok_or("OpenCode finished without a completed Agents response")?;
    let text = final_message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| part["type"] == "text")
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("");
    parse_result(&text, planning).map(Some)
}

fn parse_result(text: &str, planning: bool) -> Result<AgentResult, String> {
    let text = text.trim();
    let json = text
        .strip_prefix("```json\n")
        .and_then(|text| text.strip_suffix("\n```"))
        .unwrap_or(text);
    let error = || {
        "OpenCode 2 did not return a valid Agents result. Inspect the retained session and retry."
            .to_owned()
    };
    let value: Value = serde_json::from_str(json).map_err(|_| error())?;
    let object = value.as_object().ok_or_else(error)?;
    let required = ["status", "summary", "tests", "title", "body"];
    if object.len() != required.len() + usize::from(planning)
        || !required.iter().all(|key| object.contains_key(*key))
    {
        return Err(error());
    }
    if planning {
        let selection = value["selection"].as_object().ok_or_else(error)?;
        if selection.len() != 3
            || !["model", "mode", "reasoning"]
                .iter()
                .all(|key| selection.contains_key(*key))
        {
            return Err(error());
        }
    }
    validate(serde_json::from_value(value).map_err(|_| error())?)
}

#[cfg(test)]
mod tests;
