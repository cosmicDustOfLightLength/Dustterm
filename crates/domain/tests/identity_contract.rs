
use dustterm_domain::identity::{HostId, PaneId, SessionId, TabId, TransferId};

#[test]
fn parses_opaque_ids_without_uuid_or_path_normalization() {
    let original = "legacy:group/host\\alias";
    let host_id = HostId::parse(original).expect("opaque id should remain readable");

    assert_eq!(host_id.as_str(), original);
    assert_eq!(host_id.to_string(), original);
}

#[test]
fn all_identity_types_roundtrip_as_strings() {
    let ids = [
        serde_json::to_string(&SessionId::new()).unwrap(),
        serde_json::to_string(&PaneId::new()).unwrap(),
        serde_json::to_string(&TabId::new()).unwrap(),
        serde_json::to_string(&TransferId::new()).unwrap(),
    ];

    assert!(
        ids.iter()
            .all(|value| value.starts_with('"') && value.ends_with('"'))
    );
    assert!(serde_json::from_str::<SessionId>(&ids[0]).is_ok());
}

#[test]
fn rejects_empty_and_control_characters() {
    assert!(HostId::parse("").is_err());
    assert!(HostId::parse("host\nname").is_err());
}
