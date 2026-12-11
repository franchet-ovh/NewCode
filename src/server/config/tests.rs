use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};

fn basic(credentials: &str) -> String {
    format!("Basic {}", STANDARD.encode(credentials))
}

#[test]
fn credentials_defaults_and_precedence() {
    let args = Arguments {
        bind: Some("127.0.0.1".parse().unwrap()),
        port: Some(9001),
        ..Default::default()
    };
    let file = FileConfig {
        bind: Some("0.0.0.0".parse().unwrap()),
        port: Some(9000),
        username: Some("file".into()),
        password_hash: Some(auth::hash_password(b"file-password").unwrap().to_string()),
        ..Default::default()
    };
    let username_override = Config::resolve(
        &Arguments::default(),
        FileConfig {
            username: file.username.clone(),
            password_hash: file.password_hash.clone(),
            ..Default::default()
        },
        Some("override-user".into()),
        None,
    )
    .unwrap();
    assert_eq!(username_override.address.to_string(), "0.0.0.0:8999");
    assert!(username_override.authorized(&basic("override-user:file-password")));
    assert!(!username_override.authorized(&basic("file:file-password")));

    let config = Config::resolve(&args, file, Some("env".into()), Some("override".into())).unwrap();
    assert_eq!(config.address.to_string(), "127.0.0.1:9001");
    assert!(config.authorized(&basic("env:override")));
    assert!(!config.authorized(&basic("env:file-password")));
}

#[test]
fn missing_malformed_and_legacy_passwords_have_safe_diagnostics() {
    const SECRET: &str = "private-test-value";
    assert!(Config::resolve(&Arguments::default(), FileConfig::default(), None, None).is_err());
    for (setting, expected) in [
        ("".to_owned(), "Set password_hash"),
        (format!("password_hash = '{SECRET}'"), "valid Argon2id"),
        (format!("password = '{SECRET}'"), "Replace the plaintext"),
    ] {
        let file = toml::from_str(&format!("username = 'user'\n{setting}")).unwrap();
        let Err(error) = Config::resolve(&Arguments::default(), file, None, None) else {
            panic!("Unexpectedly accepted server configuration");
        };
        assert!(error.to_string().contains(expected));
        assert!(!error.to_string().contains(SECRET));
    }

    let legacy = toml::from_str("username = 'file'\npassword = 'legacy'").unwrap();
    let config =
        Config::resolve(&Arguments::default(), legacy, None, Some("override".into())).unwrap();
    assert!(config.authorized(&basic("file:override")));
    assert!(!config.authorized(&basic("file:legacy")));
}
