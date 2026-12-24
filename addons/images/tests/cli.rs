use std::process::Command;

#[test]
fn version_matches_the_packaging_contract() {
    let output = Command::new(env!("CARGO_BIN_EXE_focus-addon-images"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        format!("focus-addon-images {}", env!("CARGO_PKG_VERSION"))
    );
}
