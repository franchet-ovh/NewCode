use super::{
    DEFAULT_BIND, DEFAULT_PORT, FileConfig, INVALID_CONFIG, valid_password, valid_username,
};
use std::{
    fs,
    io::{self, BufRead, IsTerminal, Write},
    path::Path,
};

pub(super) fn run(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let result = configure(path);
    result.map_err(|error| {
        format!(
            "Cannot initialize server configuration {}: {error}",
            path.display()
        )
    })?;
    println!("Saved server configuration to {}", path.display());
    Ok(())
}

fn configure(path: &Path) -> io::Result<()> {
    // Follow an existing symlink so replacing the file preserves the link.
    let target = match fs::symlink_metadata(path) {
        Ok(_) => Some(path.canonicalize()?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let mut settings: toml::Table = match &target {
        Some(target) => {
            if !fs::metadata(target)?.is_file() {
                return Err(io::Error::other("Configuration path is not a regular file"));
            }
            fs::read_to_string(target)?
                .parse()
                .map_err(|_| io::Error::other(INVALID_CONFIG))?
        }
        None => toml::Table::new(),
    };
    let saved: FileConfig = toml::Value::Table(settings.clone())
        .try_into()
        .map_err(|_| io::Error::other(INVALID_CONFIG))?;

    let stdin = io::stdin();
    if !stdin.is_terminal() {
        return Err(io::Error::other("--init requires an interactive terminal"));
    }
    let mut input = stdin.lock();
    let mut output = io::stderr().lock();
    let bind = ask(
        &mut input,
        &mut output,
        "Bind address",
        Some(saved.bind.unwrap_or(DEFAULT_BIND)),
        |value| value.parse::<std::net::IpAddr>().ok(),
        "Enter an IP address.",
    )?;
    let port = ask(
        &mut input,
        &mut output,
        "Port",
        Some(saved.port.unwrap_or(DEFAULT_PORT)),
        |value| value.parse::<u16>().ok(),
        "Enter a port from 0 to 65535.",
    )?;
    let username = ask(
        &mut input,
        &mut output,
        "Username",
        saved.username.filter(|value| valid_username(value)),
        |value| valid_username(value).then(|| value.to_owned()),
        "Enter a nonempty username without a colon.",
    )?;
    drop(output);
    drop(input);

    let saved_password = saved.password.filter(|value| valid_password(value));
    let password = loop {
        let value = rpassword::prompt_password(if saved_password.is_some() {
            "Password [Enter to keep current]: "
        } else {
            "Password: "
        })?;
        if valid_password(&value) {
            break value;
        }
        if let Some(value) = saved_password {
            break value;
        }
        eprintln!("Enter a nonempty password.");
    };

    settings.insert("bind".into(), bind.to_string().into());
    settings.insert("port".into(), i64::from(port).into());
    settings.insert("username".into(), username.into());
    settings.insert("password".into(), password.into());
    save(target.as_deref().unwrap_or(path), &settings)
}

fn ask<T: std::fmt::Display>(
    input: &mut impl BufRead,
    output: &mut impl Write,
    label: &str,
    default: Option<T>,
    parse: impl Fn(&str) -> Option<T>,
    invalid: &str,
) -> io::Result<T> {
    loop {
        write!(output, "{label}")?;
        if let Some(default) = &default {
            write!(output, " [{default}]")?;
        }
        write!(output, ": ")?;
        output.flush()?;
        let mut line = String::new();
        input.read_line(&mut line)?;
        let Some(value) = line.strip_suffix('\n') else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Setup cancelled",
            ));
        };
        let value = value.strip_suffix('\r').unwrap_or(value);
        if value.is_empty()
            && let Some(default) = default
        {
            return Ok(default);
        }
        if let Some(value) = parse(value) {
            return Ok(value);
        }
        writeln!(output, "{invalid}")?;
    }
}

fn save(path: &Path, settings: &toml::Table) -> io::Result<()> {
    let content = toml::to_string(settings).map_err(|_| io::Error::other(INVALID_CONFIG))?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(content.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}
