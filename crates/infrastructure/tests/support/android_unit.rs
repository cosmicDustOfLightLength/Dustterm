use tokio::net::TcpListener;

use super::*;

#[test]
fn phones_are_read_with_their_state_and_model() {
    let devices = read_devices(
        "R58M123ABC             device usb:1-1 product:panther model:Pixel_7 device:panther transport_id:1\n\
         192.168.1.20:5555      offline transport_id:4\n\
         0123456789             unauthorized usb:1-2 transport_id:2\n\
         ????????????           no permissions (missing udev rules?); see [http://developer.android.com]\n",
    );
    let read = devices
        .iter()
        .map(|device| (device.serial.as_str(), device.model.as_deref(), device.state))
        .collect::<Vec<_>>();
    assert_eq!(
        read,
        [
            ("R58M123ABC", Some("Pixel 7"), AndroidDeviceState::Ready),
            ("192.168.1.20:5555", None, AndroidDeviceState::Offline),
            ("0123456789", None, AndroidDeviceState::Unauthorized),
            ("????????????", None, AndroidDeviceState::NoPermission),
        ]
    );
    assert!(read_devices("").is_empty());
}

#[test]
fn the_version_of_new_and_old_programs_is_read() {
    let new = "Android Debug Bridge version 1.0.41\nVersion 36.0.0-13206524\nInstalled as /x/adb\n";
    assert_eq!(read_version(new).as_deref(), Some("36.0.0"));
    let old = "Android Debug Bridge version 1.0.32\n";
    assert_eq!(read_version(old).as_deref(), Some("1.0.32"));
    assert_eq!(read_version("something else"), None);
}

#[test]
fn a_file_and_its_folder_both_lead_to_adb() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join(FILE);
    let repository = AdbDeviceRepository::default();
    let find = |path: &Path| repository.find(path.to_str().unwrap());
    // A wrong path of the user is not replaced with another program silently.
    assert_eq!(find(folder.path()), None);
    std::fs::write(&file, "").unwrap();
    assert_eq!(find(folder.path()), Some(file.clone()));
    assert_eq!(find(&file), Some(file));
}

#[tokio::test]
async fn the_server_is_asked_in_its_own_language() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        for answer in ["OKAY000aabc device", "FAIL0005error"] {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut question = [0_u8; 18];
            stream.read_exact(&mut question).await.unwrap();
            assert_eq!(&question, b"000ehost:devices-l");
            stream.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    assert_eq!(ask_server(port, "host:devices-l").await.unwrap(), "abc device");
    let refused = ask_server(port, "host:devices-l").await.unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::InvalidData);
    server.await.unwrap();
}

#[test]
fn the_server_is_not_started_again_at_once() {
    let repository = AdbDeviceRepository::default();
    assert!(repository.may_start(Path::new("/a/adb")));
    assert!(!repository.may_start(Path::new("/a/adb")));
    // Another program chosen in the settings does not wait.
    assert!(repository.may_start(Path::new("/b/adb")));
}
