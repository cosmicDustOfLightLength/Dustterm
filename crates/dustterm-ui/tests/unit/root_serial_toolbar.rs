
use super::*;
use dustterm_application::AppError;
use dustterm_domain::sessions::SessionOwner;

#[test]
fn delayed_outcome_unknown_survives_disconnect_without_touching_reconnected_toolbar() {
    let mut requests = SerialRequests::default();
    let old = UiSessionBinding {
        session_id: SessionId::new(),
        session_generation: 1,
        owner: SessionOwner::Service {
            name: "test".to_owned(),
        },
    };
    let new = UiSessionBinding {
        session_generation: 2,
        ..old.clone()
    };
    let first = requests.begin(&old).unwrap();
    assert_eq!(requests.begin(&old), None);
    let second = requests.begin(&new).unwrap();
    assert_eq!(requests.finish(&old, first, None), Some(false));
    let warning = serial_write_failure(&old, &AppError::outcome_unknown("write interrupted"));
    assert!(warning.contains(old.session_id.as_str()));
    assert!(warning.contains("partially written"));
    assert_eq!(requests.finish(&old, first, None), None);
    assert_eq!(requests.finish(&new, first, Some(second)), None);
    assert_eq!(requests.finish(&new, second, Some(second)), Some(true));
}
