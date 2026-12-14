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

#[test]
fn hash_password_accepts_no_other_arguments() {
    let args = Arguments::parse(["--hash-password"].map(Into::into)).unwrap();
    assert!(args.hash_password);
    for option in ["--init", "--help", "--config=server.toml", "unexpected"] {
        assert!(Arguments::parse(["--hash-password", option].map(Into::into)).is_err());
    }
}
