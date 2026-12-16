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
    mac.assets[0].name = "focus-editor-v0.9.0-macos-arm64.tar.gz".into();
    mac.assets[1].name = "SHA256SUMS-macos-arm64".into();
    assert!(
        select(
            vec![mac],
            &current,
            ("macos-arm64", "tar.gz", "SHA256SUMS-macos")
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
fn macos_uses_only_existing_matching_archive_and_checksum_assets() {
    let current = Version::new(0, 7, 0);
    let mac = ("macos-arm64", "tar.gz", "SHA256SUMS-macos");
    assert!(select(vec![release("v0.8.0", false, true)], &current, mac).is_none());
    let mut published = release("v0.8.0", false, true);
    published.assets[0].name = "focus-editor-v0.8.0-macos-arm64.dmg".into();
    published.assets[1].name = "SHA256SUMS-macos".into();
    assert!(select(vec![published], &current, mac).is_none());
    let mut published = release("v0.8.0", false, true);
    published.assets[0].name = "focus-editor-v0.8.0-macos-amd64.tar.gz".into();
    published.assets[1].name = "SHA256SUMS-macos".into();
    assert!(select(vec![published], &current, mac).is_none());
    let mut published = release("v0.8.0", false, true);
    published.assets[0].name = "focus-editor-v0.8.0-macos-arm64.tar.gz".into();
    assert!(select(vec![published], &current, mac).is_none());
    let mut published = release("v0.8.0", false, true);
    published.assets[0].name = "focus-editor-v0.8.0-macos-arm64.tar.gz".into();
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
