//! OpenCode 2 form replies retain the server's field keys and option values.
use super::string;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Answers {
    values: Map<String, Value>,
    numbers: HashMap<String, String>,
}

pub(super) fn form(
    ui: &mut egui::Ui,
    form: &Value,
    answers: &mut Answers,
) -> Option<(&'static str, Option<Value>)> {
    ui.strong(string(form, "title"));
    let Some(fields) = form["fields"].as_array() else {
        ui.label("OpenCode returned an invalid form");
        return None;
    };
    for field in fields {
        let key = string(field, "key");
        if let Some(default) = field.get("default") {
            answers
                .values
                .entry(key.to_owned())
                .or_insert_with(|| default.clone());
        }
    }

    let mut complete = true;
    let mut has_inputs = false;
    let mut submitted = Map::new();
    for field in fields {
        let key = string(field, "key");
        if key.is_empty() || !visible(field, &answers.values) {
            continue;
        }
        let title = field["title"].as_str().unwrap_or(key);
        ui.push_id(key, |ui| {
            ui.label(title);
            if let Some(description) = field["description"].as_str() {
                ui.label(description);
            }
            if field["type"] == "external" {
                if let Some(url) = field["url"].as_str().filter(|url| {
                    reqwest::Url::parse(url)
                        .is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
                }) {
                    ui.hyperlink_to("Open form", url);
                }
                return;
            }

            has_inputs = true;
            let value = answers.values.entry(key.to_owned()).or_insert(Value::Null);
            match string(field, "type") {
                "string" => {
                    let has_options = options(ui, field, value, false);
                    if !has_options || field["custom"] == true {
                        let mut text = value.as_str().unwrap_or_default().to_owned();
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut text)
                                    .hint_text(string(field, "placeholder")),
                            )
                            .changed()
                        {
                            *value = if text.is_empty() {
                                Value::Null
                            } else {
                                json!(text)
                            };
                        }
                    }
                }
                "multiselect" => {
                    options(ui, field, value, true);
                    if field["custom"] == true {
                        let text = answers.numbers.entry(key.into()).or_default();
                        ui.horizontal(|ui| {
                            ui.text_edit_singleline(text);
                            if ui.button("Add").clicked() && !text.trim().is_empty() {
                                toggle_option(value, text.trim(), true);
                                text.clear();
                            }
                        });
                        let choices = value.as_array().cloned().unwrap_or_default();
                        for choice in choices.iter().filter_map(Value::as_str) {
                            if !field["options"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .any(|option| option["value"] == choice)
                                && ui.button(format!("Remove {choice}")).clicked()
                            {
                                toggle_option(value, choice, true);
                            }
                        }
                    }
                }
                "boolean" => {
                    for (label, choice) in [("Yes", true), ("No", false)] {
                        if ui
                            .selectable_label(value.as_bool() == Some(choice), label)
                            .clicked()
                        {
                            *value = json!(choice);
                        }
                    }
                }
                "integer" | "number" => {
                    let text = answers.numbers.entry(key.into()).or_insert_with(|| {
                        if value.is_number() {
                            value.to_string()
                        } else {
                            String::new()
                        }
                    });
                    if ui.text_edit_singleline(text).changed() {
                        *value = if field["type"] == "integer" {
                            text.parse::<i64>().ok().map_or(Value::Null, |v| json!(v))
                        } else {
                            text.parse::<f64>().ok().map_or(Value::Null, |v| json!(v))
                        };
                    }
                    complete &= text.trim().is_empty() || !value.is_null();
                }
                _ => {
                    ui.label("This field requires the OpenCode client");
                    complete = false;
                }
            }
            complete &= valid(field, value);
        });
    }
    // A changed answer can hide a dependent field during the same frame.
    for field in fields
        .iter()
        .filter(|field| visible(field, &answers.values))
    {
        let key = string(field, "key");
        if let Some(value) = answers.values.get(key).filter(|value| !value.is_null()) {
            submitted.insert(key.to_owned(), value.clone());
        }
    }
    ui.horizontal(|ui| {
        if ui
            .add_enabled(complete && has_inputs, egui::Button::new("Submit answer"))
            .clicked()
        {
            Some(("POST", Some(json!({"answer":submitted}))))
        } else if ui.button("Dismiss").clicked() {
            Some(("DELETE", None))
        } else {
            None
        }
    })
    .inner
}

fn visible(field: &Value, answers: &Map<String, Value>) -> bool {
    field["hidden"] != true
        && field["when"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|condition| {
                let matches = answers.get(string(condition, "key")) == condition.get("value");
                if condition["op"] == "neq" {
                    !matches
                } else {
                    matches
                }
            })
}

fn options(ui: &mut egui::Ui, field: &Value, value: &mut Value, multiple: bool) -> bool {
    let Some(options) = field["options"].as_array() else {
        return false;
    };
    for option in options {
        let Some(choice) = option["value"].as_str() else {
            continue;
        };
        let selected = if multiple {
            value
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item == choice))
        } else {
            value == choice
        };
        if ui
            .selectable_label(selected, option["label"].as_str().unwrap_or(choice))
            .on_hover_text(string(option, "description"))
            .clicked()
        {
            toggle_option(value, choice, multiple);
        }
    }
    !options.is_empty()
}

fn toggle_option(value: &mut Value, choice: &str, multiple: bool) {
    if !multiple {
        *value = if value == choice {
            Value::Null
        } else {
            json!(choice)
        };
        return;
    }
    let mut choices = value.as_array().cloned().unwrap_or_default();
    if let Some(index) = choices.iter().position(|item| item == choice) {
        choices.remove(index);
    } else {
        choices.push(json!(choice));
    }
    *value = Value::Array(choices);
}

fn valid(field: &Value, value: &Value) -> bool {
    let empty = value.is_null() || value.as_str().is_some_and(|text| text.trim().is_empty());
    let within = |n: f64, min: &str, max: &str| {
        field[min].as_f64().is_none_or(|bound| n >= bound)
            && field[max].as_f64().is_none_or(|bound| n <= bound)
    };
    if field["type"] == "multiselect" {
        let count = value.as_array().map_or(0, Vec::len);
        return (field["required"] != true || count > 0)
            && within(count as f64, "minItems", "maxItems");
    }
    if empty {
        return field["required"] != true;
    }
    if let Some(text) = value.as_str() {
        return within(text.chars().count() as f64, "minLength", "maxLength")
            && field["pattern"].as_str().is_none_or(|pattern| {
                regex::Regex::new(pattern).is_ok_and(|expression| expression.is_match(text))
            });
    }
    value
        .as_f64()
        .is_none_or(|number| within(number, "minimum", "maximum"))
}
