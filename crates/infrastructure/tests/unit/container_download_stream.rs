
use std::{io, path::PathBuf};

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::send_archive_chunk;

#[tokio::test]
async fn trailing_archive_bytes_use_successful_extractor_receipt() {
    let (sender, receiver) = mpsc::channel(1);
    drop(receiver);
    let expected = PathBuf::from("staged-file");
    let result = expected.clone();
    let mut extractor = Some(tokio::spawn(async move { Ok(result) }));
    let actual = send_archive_chunk(
        &sender,
        &mut extractor,
        vec![0; 1024],
        &CancellationToken::new(),
    )
    .await
    .expect("finished extractor permits trailing archive bytes");
    assert_eq!(actual, Some(expected));
    assert!(extractor.is_none(), "completion is consumed exactly once");
}

#[tokio::test]
async fn closed_reader_preserves_extractor_error() {
    let (sender, receiver) = mpsc::channel(1);
    drop(receiver);
    let mut extractor = Some(tokio::spawn(async {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid archive",
        ))
    }));
    let error = send_archive_chunk(
        &sender,
        &mut extractor,
        vec![0; 512],
        &CancellationToken::new(),
    )
    .await
    .expect_err("a failed extractor must not be accepted");
    assert_eq!(
        error.public_message(),
        "The container tar archive is incomplete or contains an unsafe path"
    );
    assert!(extractor.is_none(), "failed completion is consumed once");
}
