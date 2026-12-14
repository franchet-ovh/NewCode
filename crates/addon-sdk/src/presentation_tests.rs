use super::*;
#[test]
fn legacy_widgets_receive_default_presentation() {
    let button: Widget =
        serde_json::from_str(r#"{"kind":"button","id":"go","label":"Go"}"#).unwrap();
    assert!(matches!(
        button,
        Widget::Button {
            enabled: true,
            style: ButtonStyle {
                role: ButtonRole::Secondary,
                selected: false,
                ..
            },
            ..
        }
    ));
    let row: Widget =
        serde_json::from_str(r#"{"kind":"row","children":[{"kind":"text","text":"hello"}]}"#)
            .unwrap();
    assert!(matches!(
        row,
        Widget::Row {
            layout: RowLayout::Wrap,
            ..
        }
    ));
    let input: Widget =
        serde_json::from_str(r#"{"kind":"input","id":"query","label":"Filter","value":""}"#)
            .unwrap();
    assert!(matches!(
        input,
        Widget::Input {
            options: InputOptions {
                on_change: None,
                ..
            },
            ..
        }
    ));
    let widget = Widget::button("go", "Go")
        .styled(ButtonRole::Primary)
        .selected(true)
        .description("Next step");
    let roundtrip: Widget = serde_json::from_str(&serde_json::to_string(&widget).unwrap()).unwrap();
    assert!(matches!(
        roundtrip,
        Widget::Button {
            style: ButtonStyle {
                role: ButtonRole::Primary,
                selected: true,
                ..
            },
            ..
        }
    ));
}
