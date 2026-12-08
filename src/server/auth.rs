use argon2::{
    Algorithm, Argon2, Params, RECOMMENDED_SALT_LEN, Version,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use std::{io, sync::Mutex};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

const HASH_MEMORY_KIB: u32 = 19 * 1024;
const HASH_ITERATIONS: u32 = 2;
const HASH_PARALLELISM: u32 = 1;
const MAX_MEMORY_KIB: u32 = 64 * 1024;
const MAX_ITERATIONS: u32 = 4;
const MAX_PARALLELISM: u32 = 4;
const INVALID_HASH: &str =
    "Set password_hash to a valid Argon2id verifier from focus-editor-server --hash-password";
const EXCESSIVE_COST: &str = "password_hash exceeds an Argon2id limit (64 MiB of memory, 4 iterations, 4 lanes). Run focus-editor-server --hash-password to generate a verifier";

pub(super) fn parse_hash(value: &str) -> io::Result<PasswordHash> {
    let invalid = || io::Error::other(INVALID_HASH);
    let hash = PasswordHash::new(value).map_err(|_| invalid())?;
    if hash.algorithm.as_str() != "argon2id"
        || hash.version != Some(Version::V0x13.into())
        || hash.salt.is_none()
        || hash.hash.is_none()
        || hash.params.iter().count() != 3
        || ["m", "t", "p"]
            .iter()
            .any(|name| hash.params.get_decimal(*name).is_none())
    {
        return Err(invalid());
    }
    let params = Params::try_from(&hash).map_err(|_| invalid())?;
    if params.m_cost() > MAX_MEMORY_KIB
        || params.t_cost() > MAX_ITERATIONS
        || params.p_cost() > MAX_PARALLELISM
    {
        return Err(io::Error::other(EXCESSIVE_COST));
    }
    Ok(hash)
}

pub(super) fn hash_password(password: &[u8]) -> io::Result<PasswordHash> {
    let params = Params::new(HASH_MEMORY_KIB, HASH_ITERATIONS, HASH_PARALLELISM, None)
        .expect("valid Argon2id generation parameters");
    let mut salt = [0; RECOMMENDED_SALT_LEN];
    getrandom::fill(&mut salt).map_err(|_| io::Error::other("Cannot generate password salt"))?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_with_salt(password, &salt)
        .map_err(|_| io::Error::other("Cannot generate server password hash"))
}

pub(super) fn prompt_hash(saved_hash: Option<String>) -> io::Result<String> {
    loop {
        let password = Zeroizing::new(rpassword::prompt_password(if saved_hash.is_some() {
            "Password [Enter to keep current]: "
        } else {
            "Password: "
        })?);
        if password.is_empty() {
            if let Some(hash) = saved_hash {
                return Ok(hash);
            }
            eprintln!("Enter a nonempty password.");
            continue;
        }
        let confirmation = Zeroizing::new(rpassword::prompt_password("Confirm password: ")?);
        if *password == *confirmation {
            return hash_password(password.as_bytes()).map(|hash| hash.to_string());
        }
        eprintln!("Passwords do not match. Try again.");
    }
}

pub(super) struct Credentials {
    username: String,
    password_hash: PasswordHash,
    cache_key: Zeroizing<[u8; 32]>,
    cached: Mutex<Option<[u8; 32]>>,
    verification: Mutex<()>,
}

impl Credentials {
    pub(super) fn new(username: String, password_hash: PasswordHash) -> io::Result<Self> {
        let mut cache_key = Zeroizing::new([0; 32]);
        getrandom::fill(cache_key.as_mut())
            .map_err(|_| io::Error::other("Cannot generate authentication cache key"))?;
        Ok(Self {
            username,
            password_hash,
            cache_key,
            cached: Mutex::new(None),
            verification: Mutex::new(()),
        })
    }

    pub(super) fn authorized(&self, value: &str) -> bool {
        let encoded = match value.split_once(' ') {
            Some((scheme, encoded)) if scheme.eq_ignore_ascii_case("Basic") => {
                encoded.trim_start_matches(' ')
            }
            _ => return false,
        };
        let mut mac = Hmac::<Sha256>::new_from_slice(self.cache_key.as_ref())
            .expect("HMAC accepts keys of any length");
        mac.update(encoded.as_bytes());
        let digest: [u8; 32] = mac.finalize().into_bytes().into();
        if self.is_cached(&digest) {
            return true;
        }

        let Ok(decoded) = STANDARD.decode(encoded) else {
            return false;
        };
        let decoded = Zeroizing::new(decoded);
        let mut parts = decoded.splitn(2, |byte| *byte == b':');
        let (Some(username), Some(password)) = (parts.next(), parts.next()) else {
            return false;
        };
        if password.is_empty() {
            return false;
        }

        // Only one blocking request worker runs Argon2id at a time. Cached requests
        // skip this lock, and other requests recheck the cache after waiting.
        let _verification = self.verification.lock().unwrap();
        if self.is_cached(&digest) {
            return true;
        }
        let password_matches = Argon2::default()
            .verify_password(password, &self.password_hash)
            .is_ok();
        if !bool::from(username.ct_eq(self.username.as_bytes())) || !password_matches {
            return false;
        }
        *self.cached.lock().unwrap() = Some(digest);
        true
    }

    fn is_cached(&self, digest: &[u8; 32]) -> bool {
        self.cached
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|cached| bool::from(digest.ct_eq(cached)))
    }
}

#[cfg(test)]
mod tests {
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
}
