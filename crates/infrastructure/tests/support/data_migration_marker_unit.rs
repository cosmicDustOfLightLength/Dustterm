
use super::*;

#[test]
fn only_known_previous_contracts_are_migratable() {
    assert_eq!(
        classify_marker_bytes(&current_marker_bytes()).unwrap(),
        MarkerRead::Current
    );
    assert_eq!(
        classify_marker_bytes(&previous_marker_bytes()).unwrap(),
        MarkerRead::PreviousSupported(2)
    );
    assert_eq!(
        classify_marker_bytes(&earliest_marker_bytes()).unwrap(),
        MarkerRead::PreviousSupported(1)
    );
    assert_eq!(
        classify_marker_bytes(&file_tabs_marker_bytes()).unwrap(),
        MarkerRead::PreviousSupported(3)
    );
    assert_eq!(
        classify_marker_bytes(&legacy_git_sync_marker_bytes()).unwrap(),
        MarkerRead::PreviousSupported(4)
    );
    for (format, contract, expected) in [
        (
            4,
            0,
            DataMigrationBlocker::UnsupportedMigrationContract {
                migration_contract: 0,
            },
        ),
        (
            4,
            6,
            DataMigrationBlocker::FutureMigrationContract {
                migration_contract: 6,
            },
        ),
        (
            3,
            1,
            DataMigrationBlocker::UnsupportedDataFormat { data_format: 3 },
        ),
        (
            5,
            1,
            DataMigrationBlocker::FutureDataFormat { data_format: 5 },
        ),
    ] {
        let bytes = format!("data_format = {format}\nmigration_contract = {contract}\n");
        assert_eq!(
            classify_marker_bytes(bytes.as_bytes()).unwrap(),
            MarkerRead::Blocked(expected)
        );
    }
}

#[test]
fn future_marker_version_is_detected_before_unknown_field_validation() {
    let future_format = b"data_format = 9\nmigration_contract = 5\nfuture_field = true\n";
    let details = classify_marker_bytes_detailed(future_format).unwrap();
    assert_eq!(
        details.state,
        MarkerRead::Blocked(DataMigrationBlocker::FutureDataFormat { data_format: 9 })
    );
    assert_eq!(details.fields.data_format, Some(9));
    assert_eq!(details.fields.migration_contract, Some(5));

    let future_contract = b"data_format = 4\r\nmigration_contract = 6\r\nnew_field = 1\r\n";
    let details = classify_marker_bytes_detailed(future_contract).unwrap();
    assert_eq!(
        details.state,
        MarkerRead::Blocked(DataMigrationBlocker::FutureMigrationContract {
            migration_contract: 6
        })
    );
    assert_eq!(details.fields.data_format, Some(4));
    assert_eq!(details.fields.migration_contract, Some(6));

    let crlf_previous = b"migration_contract = 4\r\ndata_format = 4\r\n# comment\r\n";
    assert_eq!(
        classify_marker_bytes(crlf_previous).unwrap(),
        MarkerRead::PreviousSupported(4)
    );
}

#[test]
fn previous_marker_preserves_semantic_scope_without_accepting_unknown_fields() {
    let source = b"# previous candidate\r\nmigration_contract = 1\r\ndata_format = 4\r\n";
    assert_eq!(
        classify_marker_bytes(source).unwrap(),
        MarkerRead::PreviousSupported(1)
    );
    assert_eq!(
        classify_marker_bytes(b"data_format = 4\nmigration_contract = 1\nfuture = true\n")
            .unwrap(),
        MarkerRead::Blocked(DataMigrationBlocker::MarkerCorrupt),
    );
}

#[test]
fn future_marker_above_u32_is_saturated_not_corrupt() {
    let source = format!(
        "data_format = {}\nmigration_contract = 5\n",
        u64::from(u32::MAX) + 1
    );
    let details = classify_marker_bytes_detailed(source.as_bytes()).unwrap();
    assert_eq!(
        details.state,
        MarkerRead::Blocked(DataMigrationBlocker::FutureDataFormat {
            data_format: u32::MAX
        })
    );
    assert_eq!(details.fields.data_format, Some(u32::MAX));
    assert!(!details.protected_unclassifiable);
}

#[test]
fn oversized_marker_file_is_protected_unclassifiable() {
    let root = tempfile::tempdir().unwrap();
    let mut source = b"data_format = 5\nmigration_contract = 5\n".to_vec();
    source.extend_from_slice(&vec![b'#'; 5000]);
    source.push(b'\n');
    std::fs::write(root.path().join(MARKER_FILE_NAME), &source).unwrap();
    let details = read_marker_detailed(root.path()).unwrap();
    let direct = classify_marker_bytes_detailed(&source).unwrap();
    assert!(direct.protected_unclassifiable);
    assert!(details.protected_unclassifiable);
    assert_eq!(details.fields.data_format, Some(5));
    assert_eq!(details.fields.migration_contract, Some(5));
    assert_eq!(
        details.state,
        MarkerRead::Blocked(DataMigrationBlocker::MarkerCorrupt)
    );
}

#[test]
fn escaped_quoted_marker_key_is_decoded_before_future_classification() {
    let source = r#""data_\u0066ormat" = 18446744073709551616
migration_contract = 5
"#;
    let details = classify_marker_bytes_detailed(source.as_bytes()).unwrap();
    assert_eq!(
        details.state,
        MarkerRead::Blocked(DataMigrationBlocker::FutureDataFormat {
            data_format: u32::MAX
        })
    );
    assert_eq!(details.fields.data_format, Some(u32::MAX));
    assert!(!details.protected_unclassifiable);
}

#[test]
fn raw_toml_integer_overflow_is_future_protected() {
    for source in [
        "data_format = 18446744073709551616\nmigration_contract = 5\n",
        "\"data_format\" = 18446744073709551616\nmigration_contract = 5\n",
        "'data_format' = 18446744073709551616\nmigration_contract = 5\n",
        "data_format = 340282366920938463463374607431768211456\nmigration_contract = 5\n",
    ] {
        let details = classify_marker_bytes_detailed(source.as_bytes()).unwrap();
        assert_eq!(
            details.state,
            MarkerRead::Blocked(DataMigrationBlocker::FutureDataFormat {
                data_format: u32::MAX
            }),
            "{source}"
        );
        assert_eq!(details.fields.data_format, Some(u32::MAX));
        assert!(!details.protected_unclassifiable);
    }

    let contract = "'migration_contract' = 18446744073709551616\ndata_format = 4\n";
    let details = classify_marker_bytes_detailed(contract.as_bytes()).unwrap();
    assert_eq!(
        details.state,
        MarkerRead::Blocked(DataMigrationBlocker::FutureMigrationContract {
            migration_contract: u32::MAX
        })
    );
    assert_eq!(details.fields.migration_contract, Some(u32::MAX));
}
