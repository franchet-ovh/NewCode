use super::*;
#[test]
fn preferences_use_only_advertised_choices() {
    let mut caps = AssistantCapabilities {
        models: vec![AssistantModel {
            id: "model".into(),
            reasoning: vec!["low".into(), "high".into()],
            default_reasoning: Some("low".into()),
            ..Default::default()
        }],
        modes: vec![
            AssistantChoice {
                id: "build".into(),
                label: "Default".into(),
            },
            AssistantChoice {
                id: "plan".into(),
                label: "Plan".into(),
            },
        ],
        ..Default::default()
    };
    let preferred = caps.preferred();
    assert_eq!(preferred.mode, "plan");
    assert_eq!(preferred.reasoning.as_deref(), Some("high"));
    caps.validate(&preferred).unwrap();
    caps.models[0].reasoning.retain(|r| r != "high");
    caps.modes.retain(|m| m.id != "plan");
    assert!(caps.validate(&preferred).is_err());
    assert_eq!(caps.preferred().mode, "build");
    assert_eq!(caps.preferred().reasoning.as_deref(), Some("low"));
    caps.models[0].reasoning.clear();
    caps.models[0].default_reasoning = None;
    assert_eq!(caps.preferred().reasoning, None);
}
