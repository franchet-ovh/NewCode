use crate::api::Host;
use focus_addon_sdk::Service;
use serde_json::Value;

pub(crate) fn project_path(url: &str) -> Option<(String, String)> {
    let path = if let Some(path) = url.strip_prefix("git@github.com:") {
        path.to_owned()
    } else {
        let parsed = url::Url::parse(url).ok()?;
        if parsed.host_str()? != "github.com" || !matches!(parsed.scheme(), "https" | "ssh") {
            return None;
        }
        parsed.path().trim_start_matches('/').to_owned()
    };
    let path = path.trim_end_matches('/').trim_end_matches(".git");
    let (owner, name) = path.split_once('/')?;
    if owner.is_empty()
        || name.is_empty()
        || name.contains('/')
        || !owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return None;
    }
    Some((owner.into(), name.into()))
}

pub(crate) fn request(
    host: &mut impl Host,
    generation: u64,
    method: &str,
    endpoint: &str,
    body: Option<Value>,
    no_gh: &mut bool,
) -> Result<Value, String> {
    let mut reply = None;
    if !*no_gh {
        let mut args = vec![
            "api".into(),
            "--hostname".into(),
            "github.com".into(),
            "--method".into(),
            method.into(),
            endpoint.into(),
        ];
        if body.is_some() {
            args.extend(["--input".into(), "-".into()]);
        }
        let result = host.service(
            generation,
            Service::Run {
                program: "gh".into(),
                args,
                input: body.as_ref().map(Value::to_string),
                credential: true,
            },
        )?;
        if result.code == "missing_tool" {
            *no_gh = true;
        } else {
            reply = Some(result);
        }
    }
    let reply = match reply {
        Some(reply) => reply,
        None => host.service(
            generation,
            Service::Http {
                method: method.into(),
                url: format!(
                    "https://api.github.com/{}",
                    endpoint.trim_start_matches('/')
                ),
                body,
                credential: true,
            },
        )?,
    };
    let text = reply.result()?;
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    let value: Value =
        serde_json::from_str(&text).map_err(|_| "GitHub returned an invalid response")?;
    if let Some(errors) = value.get("errors") {
        return Err(format!("GitHub: {errors}"));
    }
    Ok(value)
}
