use std::ffi::OsString;

mod init;

#[derive(Default)]
pub(super) struct Arguments {
    pub bind: Option<std::net::IpAddr>,
    pub port: Option<u16>,
    pub config: Option<std::path::PathBuf>,
    pub level: Option<log::LevelFilter>,
    pub version: bool,
    pub help: bool,
    pub init: bool,
}
impl Arguments {
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, String> {
        let mut result = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let text = arg.to_string_lossy();
            if matches!(text.as_ref(), "--help" | "-h") {
                result.help = true;
                continue;
            }
            if matches!(text.as_ref(), "--version" | "-V") {
                result.version = true;
                continue;
            }
            if text == "--init" {
                result.init = true;
                continue;
            }
            let (name, inline) = text
                .split_once('=')
                .map_or((text.as_ref(), None), |(name, value)| (name, Some(value)));
            if !matches!(name, "--bind" | "--port" | "--config" | "--log-level") {
                return Err(format!("Unknown server argument: {name}"));
            }
            let value = match inline {
                Some(value) => OsString::from(value),
                None => args
                    .next()
                    .filter(|value| {
                        !value.as_encoded_bytes().starts_with(b"--")
                            && value != "-h"
                            && value != "-V"
                    })
                    .ok_or_else(|| format!("{name} requires a value"))?,
            };
            match name {
                "--bind" => {
                    result.bind = Some(
                        value
                            .to_str()
                            .ok_or("Invalid bind address")?
                            .parse()
                            .map_err(|_| "--bind requires an IP address")?,
                    )
                }
                "--port" => {
                    result.port = Some(
                        value
                            .to_str()
                            .ok_or("Invalid port")?
                            .parse()
                            .map_err(|_| "--port requires a port from 0 to 65535")?,
                    )
                }
                "--config" => result.config = Some(value.into()),
                _ => {
                    result.level = Some(
                        value
                            .to_str()
                            .ok_or("Invalid log level")?
                            .parse()
                            .map_err(|_| "Invalid --log-level")?,
                    )
                }
            }
        }
        if result.init
            && (result.bind.is_some()
                || result.port.is_some()
                || result.level.is_some()
                || result.help
                || result.version)
        {
            return Err("--init can only be combined with --config PATH".into());
        }
        Ok(result)
    }
}

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
};
use subtle::ConstantTimeEq;

#[derive(Default, Deserialize)]
struct FileConfig {
    bind: Option<IpAddr>,
    port: Option<u16>,
    username: Option<String>,
    password: Option<String>,
}

const DEFAULT_BIND: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
const DEFAULT_PORT: u16 = 8999;
const INVALID_CONFIG: &str =
    "Invalid server configuration; check TOML syntax and bind, port, username, and password fields";

fn valid_username(value: &str) -> bool {
    !value.is_empty() && !value.contains(':')
}

fn valid_password(value: &str) -> bool {
    !value.is_empty()
}

pub(crate) struct Config {
    pub address: SocketAddr,
    authorization: [u8; 32],
}

impl Config {
    fn path(args: &Arguments) -> io::Result<PathBuf> {
        if let Some(path) = &args.config {
            return Ok(path.clone());
        }
        dirs::config_dir()
            .map(|path| path.join("focus-editor/server.toml"))
            .ok_or_else(|| io::Error::other("Cannot find the server configuration directory"))
    }

    pub(super) fn initialize(args: &Arguments) -> Result<(), Box<dyn std::error::Error>> {
        init::run(&Self::path(args)?)
    }

    pub fn load(args: &Arguments) -> Result<Self, Box<dyn std::error::Error>> {
        let path = Self::path(args)?;
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == io::ErrorKind::NotFound && args.config.is_none() => None,
            Err(error) => {
                return Err(format!(
                    "Cannot read server configuration {}: {}",
                    path.display(),
                    error.kind()
                )
                .into());
            }
        };
        // TOML errors can include the source line, which might contain a password.
        let file = text
            .as_deref()
            .map(toml::from_str::<FileConfig>)
            .transpose()
            .map_err(|_| INVALID_CONFIG)?
            .unwrap_or_default();
        Self::resolve(
            args,
            file,
            std::env::var("FOCUS_EDITOR_SERVER_USERNAME").ok(),
            std::env::var("FOCUS_EDITOR_SERVER_PASSWORD").ok(),
        )
    }

    fn resolve(
        args: &Arguments,
        file: FileConfig,
        username: Option<String>,
        password: Option<String>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let username = username
            .or(file.username)
            .filter(|value| valid_username(value))
            .ok_or(
                "Set a nonempty server username in server.toml or FOCUS_EDITOR_SERVER_USERNAME",
            )?;
        let password = password
            .or(file.password)
            .filter(|value| valid_password(value))
            .ok_or("Set a server password in server.toml or FOCUS_EDITOR_SERVER_PASSWORD")?;
        let authorization = Sha256::digest(format!(
            "Basic {}",
            STANDARD.encode(format!("{username}:{password}"))
        ))
        .into();
        Ok(Self {
            address: SocketAddr::new(
                args.bind.or(file.bind).unwrap_or(DEFAULT_BIND),
                args.port.or(file.port).unwrap_or(DEFAULT_PORT),
            ),
            authorization,
        })
    }

    pub fn authorized(&self, value: &str) -> bool {
        let digest: [u8; 32] = Sha256::digest(value.as_bytes()).into();
        bool::from(digest.ct_eq(&self.authorization))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn credentials_defaults_and_precedence() {
        let config = Config::resolve(
            &Arguments::default(),
            FileConfig::default(),
            Some("user".into()),
            Some("secret".into()),
        )
        .unwrap();
        assert_eq!(config.address.to_string(), "0.0.0.0:8999");
        assert!(config.authorized(&format!("Basic {}", STANDARD.encode("user:secret"))));
        assert!(!config.authorized("Basic invalid"));
        let args = Arguments {
            bind: Some("127.0.0.1".parse().unwrap()),
            port: Some(9001),
            ..Default::default()
        };
        let file = FileConfig {
            bind: Some("0.0.0.0".parse().unwrap()),
            port: Some(9000),
            username: Some("file".into()),
            password: Some("file".into()),
        };
        let config =
            Config::resolve(&args, file, Some("env".into()), Some("override".into())).unwrap();
        assert_eq!(config.address.to_string(), "127.0.0.1:9001");
        assert!(config.authorized(&format!("Basic {}", STANDARD.encode("env:override"))));
        assert!(Config::resolve(&Arguments::default(), FileConfig::default(), None, None).is_err());
    }
}

#[cfg(test)]
mod argument_tests {
    use super::*;
    #[test]
    fn standalone_server_arguments() {
        let args = Arguments::parse(
            [
                "--bind=127.0.0.1",
                "--port",
                "9001",
                "--config",
                "/tmp/config.toml",
                "--log-level=debug",
            ]
            .into_iter()
            .map(Into::into),
        )
        .unwrap();
        assert_eq!(args.bind.unwrap().to_string(), "127.0.0.1");
        assert_eq!(args.port, Some(9001));
        assert_eq!(args.config, Some("/tmp/config.toml".into()));
        assert_eq!(args.level, Some(log::LevelFilter::Debug));
        for args in [
            vec!["--ui"],
            vec!["project"],
            vec!["--server"],
            vec!["--port=65536"],
            vec!["--bind=example.com"],
            vec!["--config"],
        ] {
            assert!(Arguments::parse(args.into_iter().map(Into::into)).is_err());
        }
    }

    #[test]
    fn init_accepts_only_an_optional_config_path() {
        for args in [
            ["--init", "--config", "server.toml"],
            ["--config", "server.toml", "--init"],
        ] {
            let args = Arguments::parse(args.map(Into::into)).unwrap();
            assert!(args.init);
            assert_eq!(args.config, Some("server.toml".into()));
        }
        for option in [
            "--help",
            "--version",
            "--bind=127.0.0.1",
            "--port=9000",
            "--log-level=debug",
        ] {
            assert!(Arguments::parse(["--init", option].map(Into::into)).is_err());
        }
        assert!(Arguments::parse(["--config", "--init"].map(Into::into)).is_err());
    }
}
