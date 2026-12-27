
use super::{OUTPUT_CHUNK_BYTES, OUTPUT_QUEUE_CHUNKS, output_reader_channel, spawn_pty_reader};

use std::io::Cursor;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use tokio::io::AsyncReadExt;
use tokio::time::{Duration, sleep, timeout};

fn patterned_output(chunks: usize) -> Vec<u8> {
    (0..(chunks * OUTPUT_CHUNK_BYTES + 137))
        .map(|index| (index % 251) as u8)
        .collect()
}

#[tokio::test]
async fn running_output_backpressure_preserves_order_without_loss() {
    let expected = patterned_output(OUTPUT_QUEUE_CHUNKS + 3);
    let (mut output, sender) = output_reader_channel();
    let closing = Arc::new(AtomicBool::new(false));
    let child_exited = Arc::new(AtomicBool::new(false));
    let reader = spawn_pty_reader(
        Box::new(Cursor::new(expected.clone())),
        sender,
        Arc::clone(&closing),
        Arc::clone(&child_exited),
    );

    sleep(Duration::from_millis(20)).await;
    assert!(
        !reader.is_finished(),
    );

    let mut actual = Vec::new();
    timeout(Duration::from_secs(2), output.read_to_end(&mut actual))
        .await
        .unwrap()
        .unwrap();
    let stats = timeout(Duration::from_secs(2), reader)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(actual, expected);
    assert_eq!(stats.bytes_read, expected.len() as u64);
    assert_eq!(stats.bytes_queued, expected.len() as u64);
    assert_eq!(stats.end_tail_discarded_bytes, 0);
}

#[tokio::test]
async fn natural_exit_preserves_large_output_until_consumer_drains() {
    let expected = patterned_output(OUTPUT_QUEUE_CHUNKS + 7);
    let (mut output, sender) = output_reader_channel();
    let closing = Arc::new(AtomicBool::new(false));
    let child_exited = Arc::new(AtomicBool::new(true));
    let reader = spawn_pty_reader(
        Box::new(Cursor::new(expected.clone())),
        sender,
        Arc::clone(&closing),
        Arc::clone(&child_exited),
    );

    sleep(Duration::from_millis(20)).await;
    assert!(
        !reader.is_finished(),
    );

    let mut actual = Vec::new();
    timeout(Duration::from_secs(2), output.read_to_end(&mut actual))
        .await
        .unwrap()
        .unwrap();
    let stats = timeout(Duration::from_secs(2), reader)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(actual, expected);
    assert_eq!(stats.bytes_read, expected.len() as u64);
    assert_eq!(stats.bytes_queued, expected.len() as u64);
    assert_eq!(stats.end_tail_discarded_bytes, 0);
}

#[tokio::test]
async fn close_drain_keeps_queued_prefix_and_counts_discarded_tail() {
    let expected = patterned_output(OUTPUT_QUEUE_CHUNKS + 5);
    let (mut output, sender) = output_reader_channel();
    let closing = Arc::new(AtomicBool::new(false));
    let child_exited = Arc::new(AtomicBool::new(false));
    let reader = spawn_pty_reader(
        Box::new(Cursor::new(expected.clone())),
        sender,
        Arc::clone(&closing),
        Arc::clone(&child_exited),
    );

    sleep(Duration::from_millis(20)).await;
    closing.store(true, Ordering::Release);
    let stats = timeout(Duration::from_secs(2), reader)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    let mut queued = Vec::new();
    timeout(Duration::from_secs(2), output.read_to_end(&mut queued))
        .await
        .unwrap()
        .unwrap();
    assert!(!queued.is_empty());
    assert_eq!(queued, expected[..queued.len()]);
    assert_eq!(queued.len() as u64, stats.bytes_queued);
    assert_eq!(stats.bytes_read, expected.len() as u64);
    assert_eq!(
        stats.bytes_read,
        stats.bytes_queued + stats.end_tail_discarded_bytes
    );
    assert!(stats.end_tail_discarded_bytes > 0);
}
