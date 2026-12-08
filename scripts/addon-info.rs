use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=addon.toml");
    println!("cargo:rerun-if-env-changed=FOCUS_LOCAL_BUILD_TIMESTAMP");
    println!("cargo:rerun-if-changed=../../scripts/addon-info.rs");
    let source = fs::read_to_string("addon.toml").expect("read addon.toml");
    let source: toml::Table = toml::from_str(&source).expect("parse addon.toml");
    let mut manifest = serde_json::to_value(source).expect("convert addon manifest to JSON");
    let version = env::var("CARGO_PKG_VERSION").expect("Cargo package version");
    let target = env::var("TARGET").expect("Cargo build target");
    assert_eq!(
        manifest["version"].as_str(),
        Some(version.as_str()),
        "Cargo and addon versions differ"
    );
    if let Some(declared) = manifest.get("target") {
        assert_eq!(
            declared.as_str(),
            Some(target.as_str()),
            "Addon target differs from build target"
        );
    }
    let display_version = if let Ok(timestamp) = env::var("FOCUS_LOCAL_BUILD_TIMESTAMP") {
        let separator = if version.contains('+') { "." } else { "+" };
        let display = format!("{version}{separator}local.{timestamp}");
        manifest["local_build"] = timestamp.into();
        display
    } else {
        version.clone()
    };
    manifest["version"] = version.into();
    manifest["target"] = target.into();
    let info = serde_json::json!({"schema": 1, "manifest": manifest}).to_string();
    assert!(
        info.len() <= 64 * 1024,
        "Embedded addon manifest is too large"
    );
    let source = format!(
        r#"
#[used]
#[cfg_attr(target_os = "linux", unsafe(link_section = ".focus_addon"))]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__focus_addon"))]
static ADDON_INFO: [u8; {len}] = {bytes};
const ADDON_BUILD_VERSION: &str = {display_version:?};

fn print_addon_info() -> bool {{
    if !std::env::args_os().nth(1).is_some_and(|arg| arg == "--info") {{
        return false;
    }}
    let info = std::hint::black_box(&ADDON_INFO);
    println!("{{}}", std::str::from_utf8(info).expect("embedded addon metadata is UTF-8"));
    true
}}
"#,
        len = info.len(),
        bytes = format_args!("{:?}", info.as_bytes()),
    );
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"))
            .join("addon_info.rs"),
        source,
    )
    .expect("write embedded addon metadata");
}
