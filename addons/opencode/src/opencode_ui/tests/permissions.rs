use super::*;
use crate::opencode_server::{Event, Request};

fn permission(session: &str) -> Value {
    json!({"sessionID":session,"id":"per_1","action":"bash","resources":["./check.sh"]})
}

fn asked(session: &str) -> Value {
    json!({"type":"permission.v2.asked","properties":permission(session)})
}

fn key(session: &str) -> (String, String) {
    (session.into(), "per_1".into())
}

fn take_snapshot(rx: &mpsc::Receiver<Request>, session: &str) -> Request {
    let path = format!("/api/session/{session}/permission");
    rx.try_iter().find(|request| request.path == path).unwrap()
}

#[test]
fn permissions_and_in_flight_answers_stay_with_their_session() {
    let (mut ui, rx, _) = connected();
    ui.busy = true;
    ui.event(asked("session2"));
    assert!(!ui.has_permissions());
    ui.event(asked("session1"));
    assert!(ui.has_permissions());
    ui.answer_permission(key("session1"), "once");
    let reply = rx.try_recv().unwrap();

    ui.select_session(Some("session2".into()));
    assert_eq!(ui.session_id(), Some("session2"));
    assert!(ui.has_permissions());
    let snapshot = take_snapshot(&rx, "session2");
    ui.reply(snapshot.id, Ok(json!({"data":[permission("session2")]})));
    while rx.try_recv().is_ok() {}
    ui.answer_permission(key("session1"), "always");
    assert!(rx.try_recv().is_err());
    ui.reply(reply.id, Ok(Value::Null));
    assert!(ui.has_permissions());
    ui.answer_permission(key("session2"), "reject");
    let reply = rx.try_recv().unwrap();
    assert_eq!(reply.path, "/api/session/session2/permission/per_1/reply");
    assert_eq!(reply.body.unwrap(), json!({"reply":"reject"}));

    ui.select_session(Some("session1".into()));
    assert_eq!(ui.session_id(), Some("session1"));
    ui.event(asked("session1"));
    assert!(!ui.has_permissions());
    let snapshot = take_snapshot(&rx, "session1");
    ui.reply(snapshot.id, Ok(json!({"data":[permission("session1")]})));
    assert!(!ui.has_permissions());
}

#[test]
fn reconnect_uses_the_pending_list_without_losing_new_events_or_replaying_resolved_asks() {
    let (mut ui, rx, tx) = connected();
    tx.send(Event::Disconnected("temporary".into())).unwrap();
    tx.send(Event::Reconnected).unwrap();
    ui.process_events();
    let snapshot = take_snapshot(&rx, "session1");
    ui.event(asked("session1"));
    ui.reply(snapshot.id, Ok(json!({"data":[]})));
    assert!(ui.has_permissions());

    tx.send(Event::Reconnected).unwrap();
    ui.process_events();
    let snapshot = take_snapshot(&rx, "session1");
    ui.event(json!({"type":"permission.v2.replied","data":{
        "sessionID":"session1","requestID":"per_1","reply":"once"
    }}));
    ui.event(asked("session1"));
    ui.reply(snapshot.id, Ok(json!({"data":[permission("session1")]})));
    assert!(!ui.has_permissions());

    tx.send(Event::Reconnected).unwrap();
    ui.process_events();
    let snapshot = take_snapshot(&rx, "session1");
    let mut row = permission("session1");
    row["id"] = json!("per_missed");
    ui.reply(snapshot.id, Ok(json!({"data":[row, permission("other")]})));
    assert_eq!(ui.permissions.pending(Some("session1")).count(), 1);
    assert_eq!(ui.permissions.pending(Some("other")).count(), 0);

    tx.send(Event::Reconnected).unwrap();
    ui.process_events();
    let snapshot = take_snapshot(&rx, "session1");
    ui.reply(snapshot.id, Ok(json!({"data":[]})));
    ui.event(json!({"type":"permission.v2.asked","data":row}));
    assert!(!ui.has_permissions());
}

#[test]
fn ambiguous_reply_failure_requires_a_fresh_snapshot_before_retry() {
    let (mut ui, rx, _) = connected();
    ui.event(asked("session1"));
    ui.refresh_permissions("session1", false);
    let stale = take_snapshot(&rx, "session1");
    ui.answer_permission(key("session1"), "once");
    let reply = rx.try_recv().unwrap();
    ui.reply(reply.id, Err("reply timed out".into()));
    let check = take_snapshot(&rx, "session1");
    ui.reply(stale.id, Ok(json!({"data":[permission("session1")]})));
    ui.answer_permission(key("session1"), "reject");
    assert!(rx.try_recv().is_err());
    ui.reply(check.id, Err("list timed out".into()));
    ui.answer_permission(key("session1"), "reject");
    assert!(rx.try_recv().is_err());

    ui.refresh_permissions("session1", true);
    let check = take_snapshot(&rx, "session1");
    ui.reply(check.id, Ok(json!({"data":[permission("session1")]})));
    ui.answer_permission(key("session1"), "reject");
    let retry = rx.try_recv().unwrap();
    assert_eq!(retry.body.unwrap(), json!({"reply":"reject"}));

    ui.reply(retry.id, Err("reply timed out".into()));
    let check = take_snapshot(&rx, "session1");
    ui.reply(check.id, Ok(json!({"data":[]})));
    ui.event(asked("session1"));
    assert!(!ui.has_permissions());
    ui.answer_permission(key("session1"), "once");
    assert!(rx.try_recv().is_err());
}
