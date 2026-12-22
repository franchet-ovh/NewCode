use super::*;
#[test]
fn calls_keep_the_generation_at_submission_and_match_responses_by_id() {
    let mut bridge = Bridge::new();
    bridge.generation(7);
    let response = bridge.host.request(Service::Agents);
    bridge.generation(8);
    let mut output = Vec::new();
    bridge.flush(&mut output).unwrap();
    let message = focus_addon_sdk::read_message(&mut std::io::Cursor::new(output))
        .unwrap()
        .unwrap();
    assert_eq!(message.params.as_ref().unwrap()["generation"], 7);
    bridge.reply(Message::response(
        message.id.unwrap(),
        ServiceReply::success("[]"),
    ));
    assert_eq!(response.recv().unwrap().output, "[]");
}
#[test]
fn shutdown_unblocks_background_callers() {
    let mut bridge = Bridge::new();
    let response = bridge.host.request(Service::Agents);
    bridge.flush(&mut Vec::new()).unwrap();
    drop(bridge);
    assert!(response.recv().is_err());
}
