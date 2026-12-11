use super::*;

#[test]
fn generated_hashes_use_distinct_salts_and_expected_cost() {
    let first = hash_password(b"password").unwrap();
    let second = hash_password(b"password").unwrap();
    assert_ne!(first.salt, second.salt);
    for hash in [first, second] {
        let parsed = parse_hash(&hash.to_string()).unwrap();
        assert_eq!(parsed.params.as_str(), "m=19456,t=2,p=1");
        assert_eq!(parsed.salt.as_ref().unwrap().len(), RECOMMENDED_SALT_LEN);
        assert!(
            Argon2::default()
                .verify_password(b"password", &parsed)
                .is_ok()
        );
    }
}

#[test]
fn rejects_incomplete_malformed_and_excessive_verifiers() {
    let encoded = hash_password(b"password").unwrap().to_string();
    for invalid in [
        encoded.replace("argon2id", "argon2i"),
        encoded.replace("v=19", "v=16"),
        encoded.replace(",t=2", ""),
        encoded.replace("m=19456", "m=0"),
        encoded.rsplit_once('$').unwrap().0.to_owned(),
    ] {
        assert!(parse_hash(&invalid).is_err());
    }
    for expensive in [
        encoded.replace("m=19456", "m=65537"),
        encoded.replace("t=2", "t=5"),
        encoded.replace("p=1", "p=5"),
    ] {
        let error = parse_hash(&expensive).unwrap_err();
        assert_eq!(error.to_string(), EXCESSIVE_COST);
    }
}

#[test]
fn cached_basic_credentials_bypass_verification_and_failed_attempts_preserve_them() {
    let hash = hash_password("pāss:word".as_bytes()).unwrap();
    let credentials = Credentials::new("user".into(), hash).unwrap();
    let encoded = STANDARD.encode("user:pāss:word");
    let value = format!("Basic {encoded}");
    assert!(!credentials.authorized(&format!("Bearer {encoded}")));
    assert!(!credentials.authorized(&format!("Basic {}", STANDARD.encode("wrong:pāss:word"))));
    assert!(credentials.authorized(&value));
    let original = *credentials.cached.lock().unwrap();
    assert!(original.is_some());
    assert!(!credentials.authorized(&format!("Basic {}", STANDARD.encode("user:wrong"))));
    assert_eq!(*credentials.cached.lock().unwrap(), original);

    std::thread::scope(|scope| {
        let gate = credentials.verification.lock().unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let credentials = &credentials;
        scope.spawn(move || {
            send.send(credentials.authorized(&format!("basic {encoded}")))
                .unwrap()
        });
        let result = receive.recv_timeout(std::time::Duration::from_secs(2));
        drop(gate);
        assert_eq!(result, Ok(true));
    });

    assert_eq!(*credentials.cached.lock().unwrap(), original);
}
