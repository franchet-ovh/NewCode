//! Anonymous access to already-published editor assets.
use reqwest::blocking::Client;
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};

const API: &str = "https://api.github.com/repos/franchet-ovh/NewCode/releases";
const MAX_METADATA: u64 = 8 * 1024 * 1024;
const MAX_DOWNLOAD: u64 = 512 * 1024 * 1024;

#[derive(Clone, Deserialize)]
pub(super) struct Asset {
    pub name: String,
    pub browser_download_url: String,
    pub size: u64,
}
#[derive(Deserialize)]
pub(super) struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}
pub(super) struct Candidate {
    pub version: Version,
    pub archive: Asset,
    pub checksums: Asset,
}

pub(super) fn platform() -> Option<(&'static str, &'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some(("linux-amd64", "tar.gz", "SHA256SUMS")),
        ("linux", "aarch64") => Some(("linux-arm64", "tar.gz", "SHA256SUMS")),
        ("macos", "x86_64") => Some(("macos-amd64", "dmg", "SHA256SUMS-macos")),
        ("macos", "aarch64") => Some(("macos-arm64", "dmg", "SHA256SUMS-macos")),
        _ => None,
    }
}

pub(super) fn client() -> Result<Client, String> {
    Client::builder()
        .https_only(true)
        .user_agent(concat!("focus-editor-updater/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(300))
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(|e| e.without_url().to_string())
}

fn response(client: &Client, url: &str) -> Result<reqwest::blocking::Response, String> {
    client
        .get(url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.without_url().to_string())
}

fn metadata(client: &Client, url: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    response(client, url)?
        .take(MAX_METADATA + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_METADATA {
        return Err("Update metadata exceeds size limit".into());
    }
    Ok(bytes)
}

pub(super) fn select(
    releases: Vec<Release>,
    current: &Version,
    platform: (&str, &str, &str),
) -> Option<Candidate> {
    releases
        .into_iter()
        .filter_map(|r| {
            let version =
                Version::parse(r.tag_name.strip_prefix('v').unwrap_or(&r.tag_name)).ok()?;
            if r.draft || r.prerelease || !version.pre.is_empty() || version <= *current {
                return None;
            }
            let name = format!("focus-editor-{}-{}.{}", r.tag_name, platform.0, platform.1);
            let unique = |name: &str| {
                let mut matching = r.assets.iter().filter(|a| a.name == name);
                let asset = matching.next()?;
                if matching.next().is_some() {
                    return None;
                }
                Some(asset.clone())
            };
            let architecture_checksums = format!("SHA256SUMS-{}", platform.0);
            let checksums = if r.assets.iter().any(|a| a.name == architecture_checksums) {
                unique(&architecture_checksums)?
            } else {
                unique(platform.2)?
            };
            Some(Candidate {
                version,
                archive: unique(&name)?,
                checksums,
            })
        })
        .max_by(|a, b| a.version.cmp(&b.version))
}

pub(super) fn latest(client: &Client, current: &Version) -> Result<Option<Candidate>, String> {
    let platform = platform().ok_or("No release packages for this platform")?;
    let mut releases = Vec::new();
    // Independent addon releases can occupy many pages. Inspect all published pages,
    // with an explicit bound to avoid an unbounded background operation.
    for page in 1..=100 {
        let batch: Vec<Release> = serde_json::from_slice(&metadata(
            client,
            &format!("{API}?per_page=100&page={page}"),
        )?)
        .map_err(|e| e.to_string())?;
        let last = batch.len() < 100;
        releases.extend(batch);
        if last {
            return Ok(select(releases, current, platform));
        }
    }
    Err("Editor release lookup exceeded its page limit".into())
}

pub(super) fn checksum(bytes: &[u8], name: &str) -> Result<String, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    let mut matching = text.lines().filter_map(|line| {
        let mut words = line.split_whitespace();
        let hash = words.next()?;
        let file = words.next()?.trim_start_matches('*');
        (file == name && words.next().is_none()).then_some(hash)
    });
    let hash = matching.next().ok_or("Missing archive checksum")?;
    if matching.next().is_some() || hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("Invalid or duplicate archive checksum".into());
    }
    Ok(hash.to_ascii_lowercase())
}

pub(super) fn download(
    client: &Client,
    candidate: &Candidate,
    path: &std::path::Path,
) -> Result<(), String> {
    let expected = checksum(
        &metadata(client, &candidate.checksums.browser_download_url)?,
        &candidate.archive.name,
    )?;
    if candidate.archive.size == 0 || candidate.archive.size > MAX_DOWNLOAD {
        return Err("Invalid update archive size".into());
    }
    let reader = response(client, &candidate.archive.browser_download_url)?;
    let mut file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    copy_verified(reader, &mut file, candidate.archive.size, &expected)?;
    file.sync_all().map_err(|e| e.to_string())
}

fn copy_verified(
    mut reader: impl Read,
    mut file: impl Write,
    size: u64,
    expected: &str,
) -> Result<(), String> {
    let mut hash = Sha256::new();
    let mut count = 0;
    let mut buffer = [0; 65536];
    loop {
        let n = reader.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        count += n as u64;
        if count > size {
            return Err("Update download exceeds advertised size".into());
        }
        hash.update(&buffer[..n]);
        file.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
    }
    if count != size || super::hex(hash.finalize()) != expected {
        return Err("Update archive checksum or size mismatch".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn downloads_reject_corruption_truncation_and_extra_data() {
        let contents = b"verified contents";
        let hash = super::super::hex(Sha256::digest(contents));
        assert!(
            copy_verified(
                contents.as_slice(),
                Vec::new(),
                contents.len() as u64,
                &hash
            )
            .is_ok()
        );
        assert!(
            copy_verified(
                b"corrupt".as_slice(),
                Vec::new(),
                contents.len() as u64,
                &hash
            )
            .is_err()
        );
        assert!(
            copy_verified(
                contents.as_slice(),
                Vec::new(),
                contents.len() as u64 + 1,
                &hash
            )
            .is_err()
        );
        assert!(
            copy_verified(
                contents.as_slice(),
                Vec::new(),
                contents.len() as u64 - 1,
                &hash
            )
            .is_err()
        );
        assert!(
            copy_verified(
                contents.as_slice(),
                Vec::new(),
                contents.len() as u64,
                &"0".repeat(64)
            )
            .is_err()
        );
    }
    fn release(tag: &str, prerelease: bool, assets: bool) -> Release {
        Release {
            tag_name: tag.into(),
            draft: false,
            prerelease,
            assets: if assets {
                [
                    format!("focus-editor-{tag}-linux-amd64.tar.gz"),
                    "SHA256SUMS".into(),
                ]
                .into_iter()
                .map(|name| Asset {
                    name,
                    browser_download_url: "https://example.invalid".into(),
                    size: 10,
                })
                .collect()
            } else {
                vec![]
            },
        }
    }
    #[test]
    fn newest_complete_stable_editor_package_wins() {
        let releases = vec![
            release("v0.9.0", false, false),
            release("addon_codex_9.0.0", false, true),
            release("v0.8.0", false, true),
            release("v1.0.0-rc.1", true, true),
            release("v0.7.0", false, true),
        ];
        let result = select(
            releases,
            &Version::new(0, 7, 0),
            ("linux-amd64", "tar.gz", "SHA256SUMS"),
        )
        .unwrap();
        assert_eq!(result.version, Version::new(0, 8, 0));
        assert!(
            select(
                vec![release("v0.7.0", false, true)],
                &Version::new(0, 7, 0),
                ("linux-amd64", "tar.gz", "SHA256SUMS")
            )
            .is_none()
        );
    }
    #[test]
    fn architecture_checksums_allow_independent_publication_and_legacy_fallback() {
        let current = Version::new(0, 7, 0);
        let linux = ("linux-amd64", "tar.gz", "SHA256SUMS");
        let mut partial = release("v0.9.0", false, true);
        partial.assets[1].name = "SHA256SUMS-linux-amd64".into();
        let selected = select(vec![partial], &current, linux).unwrap();
        assert_eq!(selected.version, Version::new(0, 9, 0));
        assert_eq!(selected.checksums.name, "SHA256SUMS-linux-amd64");

        let mut other_arch = release("v0.9.0", false, true);
        other_arch.assets[0].name = "focus-editor-v0.9.0-linux-arm64.tar.gz".into();
        other_arch.assets[1].name = "SHA256SUMS-linux-arm64".into();
        let selected = select(
            vec![other_arch, release("v0.8.0", false, true)],
            &current,
            linux,
        )
        .unwrap();
        assert_eq!(selected.version, Version::new(0, 8, 0));
        assert_eq!(selected.checksums.name, "SHA256SUMS");

        let mut duplicate = release("v0.9.0", false, true);
        duplicate.assets[1].name = "SHA256SUMS-linux-amd64".into();
        duplicate.assets.push(duplicate.assets[1].clone());
        assert!(select(vec![duplicate], &current, linux).is_none());

        let mut mac = release("v0.9.0", false, true);
        mac.assets[0].name = "focus-editor-v0.9.0-macos-arm64.dmg".into();
        mac.assets[1].name = "SHA256SUMS-macos-arm64".into();
        assert!(
            select(
                vec![mac],
                &current,
                ("macos-arm64", "dmg", "SHA256SUMS-macos")
            )
            .is_some()
        );
    }

    #[test]
    fn checksum_requires_one_valid_exact_filename() {
        let line = format!("{}  archive.tar.gz\n", "a".repeat(64));
        assert_eq!(
            checksum(line.as_bytes(), "archive.tar.gz").unwrap(),
            "a".repeat(64)
        );
        assert!(checksum(line.repeat(2).as_bytes(), "archive.tar.gz").is_err());
        assert!(checksum(b"bad  archive.tar.gz", "archive.tar.gz").is_err());
        assert!(checksum(line.as_bytes(), "other.tar.gz").is_err());
    }

    #[test]
    fn macos_uses_only_existing_matching_dmg_and_checksum_assets() {
        let current = Version::new(0, 7, 0);
        let mac = ("macos-arm64", "dmg", "SHA256SUMS-macos");
        assert!(select(vec![release("v0.8.0", false, true)], &current, mac).is_none());
        let mut published = release("v0.8.0", false, true);
        published.assets[0].name = "focus-editor-v0.8.0-macos-arm64.dmg".into();
        assert!(select(vec![published], &current, mac).is_none());
        let mut published = release("v0.8.0", false, true);
        published.assets[0].name = "focus-editor-v0.8.0-macos-arm64.dmg".into();
        published.assets[1].name = "SHA256SUMS-macos".into();
        assert_eq!(
            select(vec![published], &current, mac).unwrap().version,
            Version::new(0, 8, 0)
        );
        let mut draft = release("v0.8.0", false, true);
        draft.draft = true;
        assert!(
            select(
                vec![draft],
                &current,
                ("linux-amd64", "tar.gz", "SHA256SUMS")
            )
            .is_none()
        );
    }
}
