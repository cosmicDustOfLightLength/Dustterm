
use std::time::Duration;

use dustterm_ui::QuitIntent;
use single_application::SingleApplication;
use tokio::{
    sync::mpsc,
    time::{Instant, timeout},
};

use super::{HostCommand, HostCoordinatorSender, HostRequest, HostResponse, PrimaryListener};
use crate::activation::{ACTIVATE_MESSAGE, FocusRequest, activation_queue};

#[tokio::test]
async fn bounded_host_sender_waits_for_queue_capacity() {
    let (sender, mut receiver) = mpsc::channel(1);
    let sender = HostCoordinatorSender { sender };
    let (first_reply, _first_receiver) = tokio::sync::oneshot::channel();
    assert!(
        sender
            .sender
            .send(HostRequest {
                command: HostCommand::Quit {
                    intent: QuitIntent::Exit,
                    deadline: Instant::now() + Duration::from_secs(1),
                },
                completion: first_reply,
            })
            .await
            .is_ok()
    );

    let pending_sender = sender.clone();
    let pending = tokio::spawn(async move {
        pending_sender
            .submit(HostCommand::Finalize {
                deadline: Instant::now() + Duration::from_secs(1),
            })
            .await
    });
    tokio::task::yield_now().await;
    assert!(!pending.is_finished());

    let _first_request = receiver
        .recv()
        .await
        .unwrap_or_else(|| panic!("Test text"));
    let queued_request = receiver
        .recv()
        .await
        .unwrap_or_else(|| panic!("Test text 2"));
    assert!(
        queued_request
            .completion
            .send(HostResponse::Finalized(Ok(())))
            .is_ok()
    );
    assert!(matches!(
        pending.await.unwrap().unwrap(),
        HostResponse::Finalized(Ok(()))
    ));
}

#[tokio::test]
async fn primary_listener_forwards_messages_and_releases_the_instance() {
    let instance_id = format!(
        "dustterm-host-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after unix epoch")
            .as_nanos()
    );
    let primary = match SingleApplication::<String>::new(&instance_id) {
        SingleApplication::PrimaryInstance(primary) => primary,
        SingleApplication::SecondaryInstance(_) => {
            panic!("new test instance ID should not already be occupied")
        }
    };
    let (activation_sender, mut activation_receiver) = activation_queue();
    let mut listener = PrimaryListener::new(
        activation_sender,
        tokio::runtime::Handle::current(),
        primary,
    );

    let second_instance = match SingleApplication::<String>::new(&instance_id) {
        SingleApplication::SecondaryInstance(secondary) => secondary,
        SingleApplication::PrimaryInstance(_) => {
            panic!("the live listener should own the test instance ID")
        }
    };
    second_instance
        .send_message(ACTIVATE_MESSAGE.to_owned())
        .await;
    assert_eq!(
        timeout(Duration::from_secs(2), activation_receiver.recv())
            .await
            .expect("message should reach the original queue"),
        Some(FocusRequest)
    );

    listener
        .stop_until(Instant::now() + Duration::from_secs(2))
        .await
        .expect("old listener and consumer should join");
    assert!(matches!(
        SingleApplication::<String>::new(&instance_id),
        SingleApplication::PrimaryInstance(_)
    ));
}


#[test]
fn a_second_request_closes_the_program_even_when_something_is_stuck() {
    let stuck = || Err(dustterm_application::AppError::infrastructure("stuck"));
    let (mut quit_failed, mut quiesced) = (false, false);
    assert!(super::allow_exit_after_retry(Ok(()), &mut quit_failed, &mut quiesced).is_ok());
    assert!(!quit_failed);

    assert!(super::allow_exit_after_retry(stuck(), &mut quit_failed, &mut quiesced).is_err());
    assert!(!quiesced);
    assert!(super::allow_exit_after_retry(stuck(), &mut quit_failed, &mut quiesced).is_ok());
    // The final step must not try to stop the stuck part once more.
    assert!(quiesced);
}
