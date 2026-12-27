
use std::{
    fs,
    io::Write,
    path::Path,
    sync::{Arc, Mutex},
};

use dustterm_application::data_migration::{
    DataMigrationReadiness, DataMigrationRepository, DataMigrationSubsystem,
};
use dustterm_infrastructure::data_migration::FileDataMigrationRepository;

#[derive(Clone, Default)]
struct LogCapture(Arc<Mutex<Vec<u8>>>);

impl Write for LogCapture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn write_invalid_fixture(root: &Path, relative: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "schema_version = [VERY_SECRET_CONFIG_TOKEN\n").unwrap();
}

#[test]
fn data_migration_planner_failures_are_sanitized_and_self_heal() {
    for (relative, expected_code, subsystem) in [
        (
            "profiles/example.toml",
            "corrupt_profile",
            DataMigrationSubsystem::Configuration,
        ),
        (
            "settings.toml",
            "corrupt_configuration_document",
            DataMigrationSubsystem::Configuration,
        ),
    ] {
        let root = tempfile::Builder::new()
            .prefix("sensitive-path-")
            .tempdir()
            .unwrap();
        fs::write(
            root.path().join(".kerminal-format.toml"),
            b"data_format = 4\nmigration_contract = 3\n",
        )
        .unwrap();
        write_invalid_fixture(root.path(), relative);
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer({
                let capture = capture.clone();
                move || capture.clone()
            })
            .finish();
        let repository = FileDataMigrationRepository::new(root.path());
        let inspection =
            tracing::subscriber::with_default(subscriber, || repository.inspect().unwrap());
        assert_eq!(inspection.readiness, DataMigrationReadiness::Legacy);
        assert!(inspection.blockers.is_empty(), "{relative}");
        assert!(
            inspection
                .issues
                .iter()
                .any(|issue| { issue.code == expected_code && issue.subsystem == subsystem }),
            "{relative}: {:?}",
            inspection.issues
        );
        let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        assert!(!log.contains("VERY_SECRET_CONFIG_TOKEN"));
        assert!(!log.contains(&root.path().to_string_lossy().to_string()));
        assert!(!root.path().join(".storage.lock").exists());

        let report = repository.migrate().unwrap();
        let originals = report
            .recovery_summary
            .as_ref()
            .and_then(|summary| summary.recovery_dir_relative_path.as_deref())
            .map(|dir| root.path().join(dir).join("originals"))
            .unwrap();
        assert_eq!(
            fs::read(originals.join(relative)).unwrap(),
            b"schema_version = [VERY_SECRET_CONFIG_TOKEN\n"
        );
        assert!(!root.path().join(relative).exists());
    }
}
