//! Keep execution errors in the transcript even when no assistant message was created.
use super::{Message, OpenCodeUi, string};
use crate::{agent_worker::error_message, logging::redaction::sanitize};
use serde_json::Value;

const FALLBACK: &str = "OpenCode session failed";

#[derive(Default)]
pub(super) struct Failures {
    prompt_after: Option<Option<String>>,
    current: Option<usize>,
    rows: Vec<Failure>,
}

struct Failure {
    after: Option<String>,
    from_execution: bool,
    detail: String,
}

impl Failures {
    pub(super) fn start(&mut self, messages: &[Message]) {
        self.prompt_after = Some(messages.last().map(|message| message.id.clone()));
        self.current = None;
    }

    pub(super) fn current_failed(&self) -> bool {
        self.current.is_some()
    }

    // The boundary precedes the prompt, so a later history snapshot can supply both
    // the user message and the assistant error without creating a second error row.
    pub(super) fn conversation_errors<'a>(
        &'a self,
        messages: &'a [Message],
    ) -> Vec<(usize, &'a str)> {
        let mut errors: Vec<_> = messages
            .iter()
            .enumerate()
            .filter_map(|(index, message)| Some((index + 1, message.error.as_deref()?)))
            .collect();
        let history_count = errors.len();
        for failure in &self.rows {
            let start = failure
                .after
                .as_ref()
                .and_then(|id| messages.iter().position(|message| &message.id == id))
                .map_or(0, |index| index + 1);
            if !failure.from_execution {
                errors.push((start, failure.detail.as_str()));
                continue;
            }
            let mut saw_prompt = false;
            let mut end = start;
            for message in &messages[start..] {
                if string(&message.info, "role") == "user" {
                    if saw_prompt {
                        break;
                    }
                    saw_prompt = true;
                }
                end += 1;
            }
            if let Some((_, detail)) = errors[..history_count]
                .iter_mut()
                .find(|(position, _)| start < *position && *position <= end)
            {
                if *detail == FALLBACK {
                    *detail = &failure.detail;
                }
            } else {
                errors.push((end, failure.detail.as_str()));
            }
        }
        errors.sort_by_key(|(position, _)| *position);
        errors
    }
}

pub(super) fn diagnostic(error: &Value) -> String {
    sanitize(error_message(error).unwrap_or(FALLBACK)).join("\n")
}

impl OpenCodeUi {
    pub(super) fn fail_turn(&mut self, error: &Value, from_execution: bool) {
        self.busy = false;
        self.queued_prompt = None;
        self.turn_cancelled = true;
        self.status = "Response failed".into();
        self.error = None;
        let detail = diagnostic(error);
        if let Some(index) = self.failures.current {
            let row = &mut self.failures.rows[index];
            if row.detail == FALLBACK || (from_execution && !row.from_execution) {
                row.detail = detail;
            }
            row.from_execution |= from_execution;
            return;
        }
        let after = self.failures.prompt_after.clone().unwrap_or_else(|| {
            self.messages
                .iter()
                .rposition(|message| string(&message.info, "role") == "user")
                .and_then(|index| index.checked_sub(1))
                .map(|index| self.messages[index].id.clone())
        });
        self.failures.current = Some(self.failures.rows.len());
        self.failures.rows.push(Failure {
            after,
            from_execution,
            detail,
        });
    }
}
