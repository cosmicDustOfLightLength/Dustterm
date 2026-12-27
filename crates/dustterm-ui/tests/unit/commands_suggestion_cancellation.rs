
use tokio_util::sync::CancellationToken;

use super::cancel_owned_suggestion_request;

#[test]
fn cancelling_owned_request_notifies_provider_and_releases_slot() {
    let request = CancellationToken::new();
    let provider = request.clone();
    let mut owned = Some(request);

    cancel_owned_suggestion_request(&mut owned);

    assert!(provider.is_cancelled());
    assert!(owned.is_none());
}
