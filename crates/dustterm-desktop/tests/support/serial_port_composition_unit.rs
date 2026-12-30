
use super::{SerialRuntimeConfig, SerialSessionTransportFactory, create_serial_port_service};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn composed_serial_port_service_rejects_cancelled_enumeration() {
    let factory = SerialSessionTransportFactory::new(SerialRuntimeConfig::default()).unwrap();
    let service = create_serial_port_service(&factory);
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    let error = service
        .list(cancellation)
        .await
        .expect_err("cancelled enumeration must not query platform devices");
    assert_eq!(error.public_code().as_str(), "cancelled");
}
