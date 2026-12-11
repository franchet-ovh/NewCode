use super::*;
#[test]
fn framing_is_bounded_and_round_trips_unicode() {
    let value = serde_json::json!({"jsonrpc":"2.0", "method":"hello", "params":"é🦀"});
    let mut wire = Vec::new();
    write(&mut wire, &value).unwrap();
    assert_eq!(read(&mut io::Cursor::new(wire)).unwrap(), Some(value));
    for wire in [
        "Content-Length: 999999999\r\n\r\n",
        "Content-Length: 1\r\nContent-Length: 1\r\n\r\nx",
        "Content-Length: 4\r\n\r\n{}",
    ] {
        assert!(read(&mut io::Cursor::new(wire)).is_err());
    }
}
