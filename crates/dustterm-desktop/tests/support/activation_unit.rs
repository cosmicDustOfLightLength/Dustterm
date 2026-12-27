use super::*;

#[test]
fn only_the_activation_message_is_accepted() {
    assert_eq!(decode_message(ACTIVATE_MESSAGE).expect("known message"), FocusRequest);
    for wire in ["", "dustterm://ssh?host=example.invalid", r#"{"version":1,"kind":"external"}"#] {
        assert!(decode_message(wire).is_err(), "{wire}");
    }
}

#[test]
fn full_and_closed_queues_report_errors() {
    let (sender, receiver) = activation_queue();
    for _ in 0..ACTIVATION_QUEUE_CAPACITY {
        sender.try_submit(FocusRequest).expect("free place");
    }
    assert!(sender.try_submit(FocusRequest).is_err());
    drop(receiver);
    assert!(sender.try_submit(FocusRequest).is_err());
}
