//! Permission state belongs to the owned server connection, across session selections.
use super::{OpenCodeUi, Operation, string};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

pub(super) type PermissionKey = (String, String);

#[derive(Default)]
pub(super) struct Permissions {
    entries: BTreeMap<PermissionKey, Permission>,
    resolved: HashSet<PermissionKey>,
    revision: u64,
}

pub(super) struct Permission {
    pub data: Value,
    v2: bool,
    state: ReplyState,
    revision: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplyState {
    Ready,
    Sending,
    Checking,
}

impl Permission {
    pub(super) fn can_answer(&self) -> bool {
        self.state == ReplyState::Ready
    }
}

impl Permissions {
    pub(super) fn pending(
        &self,
        session: Option<&str>,
    ) -> impl Iterator<Item = (&PermissionKey, &Permission)> {
        self.entries
            .iter()
            .filter(move |((owner, _), _)| Some(owner.as_str()) == session)
    }

    fn insert(&mut self, data: &Value, v2: bool, revision: u64) {
        let session = string(data, "sessionID");
        let id = string(data, "id");
        if session.is_empty() || id.is_empty() {
            return;
        }
        let key = (session.into(), id.into());
        if !self.resolved.contains(&key) {
            self.entries.entry(key).or_insert_with(|| Permission {
                data: data.clone(),
                v2,
                state: ReplyState::Ready,
                revision,
            });
        }
    }

    fn resolve(&mut self, key: PermissionKey) {
        // Remember the identity so replayed asks and in-flight snapshots cannot revive it.
        self.entries.remove(&key);
        self.resolved.insert(key);
    }
}

impl OpenCodeUi {
    pub(super) fn has_permissions(&self) -> bool {
        self.permissions
            .pending(self.session.as_deref())
            .next()
            .is_some()
    }

    pub(super) fn permission_event(&mut self, kind: &str, data: &Value) -> bool {
        match kind {
            "permission.asked" | "permission.v2.asked" => {
                self.permissions.revision += 1;
                self.permissions.insert(
                    data,
                    self.uses_v2() || kind == "permission.v2.asked",
                    self.permissions.revision,
                );
            }
            "permission.replied" | "permission.v2.replied" => {
                let session = string(data, "sessionID");
                let id = string(data, "requestID");
                if !session.is_empty() && !id.is_empty() {
                    self.permissions.resolve((session.into(), id.into()));
                }
            }
            _ => return false,
        }
        true
    }

    pub(super) fn refresh_permissions(&mut self, session: &str, force: bool) {
        let protocols: &[bool] = if self.uses_v2() {
            &[true]
        } else {
            &[false, true]
        };
        for &v2 in protocols {
            if force || !self.requests.values().any(|p| {
                matches!(&p.operation, Operation::Permissions { session: owner, v2: version, .. }
                    if owner == session && *version == v2)
            }) {
                self.permission_snapshot(session, v2);
            }
        }
    }

    fn permission_snapshot(&mut self, session: &str, v2: bool) {
        let path = if v2 {
            format!("/api/session/{session}/permission")
        } else {
            "/permission".into()
        };
        self.request(
            Operation::Permissions {
                session: session.into(),
                v2,
                revision: self.permissions.revision,
            },
            "GET",
            path,
            None,
        );
    }

    pub(super) fn apply_permission_snapshot(
        &mut self,
        session: &str,
        v2: bool,
        revision: u64,
        value: Value,
    ) {
        // The v2 API returns { data: [...] }. Legacy servers return a plain array.
        let Some(rows) = value
            .as_array()
            .or_else(|| v2.then(|| value["data"].as_array()).flatten())
        else {
            self.error = Some("OpenCode returned an invalid permission list".into());
            return;
        };
        let pending: BTreeMap<_, _> = rows
            .iter()
            .filter(|row| row["sessionID"].as_str() == Some(session))
            .map(|row| (string(row, "id"), row))
            .collect();
        for row in pending.values() {
            self.permissions.insert(row, v2, revision);
        }
        self.permissions.entries.retain(|key, entry| {
            let (owner, id) = key;
            // Events or failed replies observed after this GET was queued take precedence.
            if owner != session
                || entry.v2 != v2
                || entry.revision > revision
                || entry.state == ReplyState::Sending
            {
                return true;
            }
            if pending.contains_key(id.as_str()) {
                entry.state = ReplyState::Ready;
                true
            } else {
                self.permissions.resolved.insert(key.clone());
                false
            }
        });
    }

    pub(super) fn answer_permission(&mut self, key: PermissionKey, reply: &str) {
        let (session, id) = &key;
        let Some(permission) = self.permissions.entries.get(&key) else {
            return;
        };
        if !self.stream_online || self.session.as_ref() != Some(session) || !permission.can_answer()
        {
            return;
        }
        let path = if permission.v2 {
            format!("/api/session/{session}/permission/{id}/reply")
        } else {
            format!("/permission/{id}/reply")
        };
        if self.request(
            Operation::PermissionAnswer(key.clone()),
            "POST",
            path,
            Some(if self.uses_v2() {
                json!({"decision":reply})
            } else {
                json!({"reply":reply})
            }),
        ) {
            self.permissions.entries.get_mut(&key).unwrap().state = ReplyState::Sending;
            self.error = None;
        }
    }

    pub(super) fn permission_answer_result(
        &mut self,
        key: PermissionKey,
        result: Result<Value, String>,
    ) {
        let error = match result {
            Ok(Value::Null | Value::Bool(true)) => {
                self.permissions.resolve(key);
                return;
            }
            Ok(_) => "OpenCode did not confirm the permission reply".into(),
            Err(error) => error,
        };
        let Some(entry) = self.permissions.entries.get_mut(&key) else {
            return;
        };
        self.permissions.revision += 1;
        entry.state = ReplyState::Checking;
        entry.revision = self.permissions.revision;
        let v2 = entry.v2;
        self.error = Some(error);
        self.permission_snapshot(&key.0, v2);
    }
}
