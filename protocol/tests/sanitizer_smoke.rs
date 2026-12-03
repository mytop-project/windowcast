use windowcast_protocol::{decode, encode, ControlMessage};

#[test]
fn list_windows_request_round_trips() {
    let bytes = encode(&ControlMessage::ListWindowsRequest).expect("encode request");
    assert!(matches!(
        decode(&bytes).expect("decode request"),
        ControlMessage::ListWindowsRequest
    ));
}

#[test]
fn empty_window_list_round_trips() {
    let bytes = encode(&ControlMessage::ListWindowsResponse(Vec::new()))
        .expect("encode empty response");
    match decode(&bytes).expect("decode empty response") {
        ControlMessage::ListWindowsResponse(windows) => assert!(windows.is_empty()),
        other => panic!("unexpected response: {other:?}"),
    }
}
