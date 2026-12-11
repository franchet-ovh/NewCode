use super::*;
#[test]
fn appearance_defaults_and_round_trips_with_existing_workspace_data() {
    let legacy: Settings = toml::from_str("explorer_width = 275.0").unwrap();
    assert_eq!(legacy.appearance, crate::ui_theme::Appearance::Light);
    use crate::ui_theme::Appearance;
    for (appearance, name) in [
        (Appearance::Light, "light"),
        (Appearance::Dark, "dark"),
        (Appearance::Glacier, "glacier"),
        (Appearance::Linen, "linen"),
    ] {
        let input = format!("appearance = {name:?}\nexplorer_width = 275.0");
        let settings: Settings = toml::from_str(&input).unwrap();
        assert_eq!(settings.appearance, appearance);
        let serialized = toml::to_string(&settings).unwrap();
        assert!(
            serialized
                .lines()
                .any(|line| line == format!("appearance = {name:?}"))
        );
        let restored: Settings = toml::from_str(&serialized).unwrap();
        assert_eq!(restored.appearance, appearance);
        assert_eq!(restored.explorer_width, 275.0);
    }
}
