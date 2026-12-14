use super::*;
use serde_json::json;
#[test]
fn chunks_preserve_payload_and_redact_before_splitting_without_mutating_wire_data() {
    let text = format!(
        "{}secret-across-boundary{}",
        "é".repeat(690),
        "tail".repeat(500)
    );
    let original = json!({"id":42,"method":"turn/start","params":{"input":text,"nested":{"api_key":"unlisted-key"},"tokenUsage":{"inputTokens":123}}});
    let lines = records("OUT", 7, &original, &["secret-across-boundary".into()]);
    assert!(lines.len() > 3);
    assert!(
        lines
            .iter()
            .all(|line| line.contains("Codex OUT #7 id=42") && line.chars().count() < 1000)
    );
    let combined = lines
        .iter()
        .map(|line| {
            line.split_once(" part=")
                .unwrap()
                .1
                .split_once(' ')
                .unwrap()
                .1
        })
        .collect::<String>();
    let payload: Value = serde_json::from_str(&combined).unwrap();
    assert!(!combined.contains("secret-across-boundary") && !combined.contains("unlisted-key"));
    assert_eq!(payload["params"]["tokenUsage"]["inputTokens"], 123);
    assert_eq!(original["params"]["nested"]["api_key"], "unlisted-key");
    assert!(
        records("IN", 8, &json!({"id":42,"result":{"text":"reply"}}), &[])[0].contains("reply")
    );
}
