
use super::{SerialPortListState, serial_port_list_state};
use crate::features::connections::panel::SerialPortScanIssue;

#[test]
fn missing_service_is_not_reported_as_an_empty_directory() {
    assert_eq!(
        serial_port_list_state(false, false, false, None, 0),
        SerialPortListState::ServiceUnavailable
    );
}

#[test]
fn scan_feedback_preserves_each_completion_state() {
    assert_eq!(
        serial_port_list_state(true, true, false, None, 0),
        SerialPortListState::Loading
    );
    assert_eq!(
        serial_port_list_state(true, false, true, Some(SerialPortScanIssue::Cancelled), 0),
        SerialPortListState::Cancelled
    );
    assert_eq!(
        serial_port_list_state(
            true,
            false,
            true,
            Some(SerialPortScanIssue::EnumerationFailed),
            0
        ),
        SerialPortListState::Failed
    );
    assert_eq!(
        serial_port_list_state(true, false, false, None, 0),
        SerialPortListState::NotEnumerated
    );
    assert_eq!(
        serial_port_list_state(true, false, true, None, 0),
        SerialPortListState::Empty
    );
    assert_eq!(
        serial_port_list_state(true, false, true, None, 1),
        SerialPortListState::Available
    );
}
