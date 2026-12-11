use super::*;

#[test]
fn central_index_filters_before_installation_and_rejects_bad_responses() {
    let catalog = index_catalog(include_bytes!("../../../addons.json").as_slice()).unwrap();
    assert!(catalog.packages.iter().all(|package| {
        Some(package.target.as_str()) == super::super::packages::target()
            && focus_addon_sdk::check_compatibility(
                package.editor_version_req.as_deref(),
                package.protocol,
                env!("CARGO_PKG_VERSION"),
            )
            .is_ok()
            && package.source_release.is_some()
    }));
    assert!(index_catalog(b"invalid JSON".as_slice()).is_err());
    assert!(index_catalog(b"{\"schema\":99,\"addons\":[]}".as_slice()).is_err());
    assert!(
        index_catalog(std::io::repeat(b' '))
            .unwrap_err()
            .contains("size limit")
    );
}

#[test]
fn diagnostic_urls_omit_credentials_and_signed_queries() {
    let url = reqwest::Url::parse(
        "https://user:password@release-assets.githubusercontent.com/file?sig=private#secret",
    )
    .unwrap();
    assert_eq!(
        diagnostic_url(&url),
        "https://release-assets.githubusercontent.com/file"
    );
}

#[test]
fn transport_errors_include_causes_without_request_url() {
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .build()
        .unwrap();
    let error = client
        .get("http://example.invalid/catalog?sig=private")
        .send()
        .unwrap_err();
    let detail = request_error(error);
    assert!(detail.contains(": "), "Expected underlying cause: {detail}");
    assert!(!detail.contains("sig=private"));
    assert!(!detail.contains("example.invalid"));
}
