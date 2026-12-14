use super::*;
#[test]
fn sse_handles_comments_multiline_crlf_and_utf8() {
    let bytes =
        b":heartbeat\r\nid: 1\r\ndata: {\"type\":\"test\",\r\ndata: \"text\":\"\xc3\xa9\"}\r\n\r\n";
    let mut events = Vec::new();
    read(
        BufReader::with_capacity(1, &bytes[..]),
        |v| events.push(v),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(events[0]["text"], "é");
    assert_eq!(events.len(), 1);
}
