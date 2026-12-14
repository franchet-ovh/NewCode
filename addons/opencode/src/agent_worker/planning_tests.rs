use super::*;
#[test]
fn planning_uses_the_shared_schema_and_denies_writing_tools() {
    let input = AgentWorkerInput {
        session_name: Some("#164 [open] Agents addon".into()),
        settings: Value::Null,
        resume: None,
        directory: "/tmp/job".into(),
        writable_roots: vec![],
        skill: "/tmp/skill".into(),
        session: focus_addon_sdk::AssistantSession {
            selection: focus_addon_sdk::AssistantSelection {
                mode: "plan".into(),
                ..Default::default()
            },
            prompt: "Plan issue".into(),
        },
    };
    let body = prompt_body(&input).unwrap();
    assert_eq!(body["agent"], "plan");
    assert_eq!(body["format"]["schema"], plan_schema());
    assert!(
        body["parts"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Do not edit files")
    );
    let options = session_options(&input, std::path::Path::new("/repo"));
    assert_eq!(options["title"], "#164 [open] Agents addon");
    for tool in ["edit", "write", "bash", "task"] {
        assert!(
            options["permission"]
                .as_array()
                .unwrap()
                .iter()
                .any(|rule| rule["permission"] == tool && rule["action"] == "deny")
        );
    }
}
