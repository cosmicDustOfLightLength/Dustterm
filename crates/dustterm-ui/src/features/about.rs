//! Version, license and source address for the About page, taken from the Cargo metadata.

use url::Url;

/// Version with the `v` prefix and the SPDX license name.
pub(crate) fn about_identity() -> (String, String) {
    (
        format!("v{}", env!("CARGO_PKG_VERSION")),
        env!("CARGO_PKG_LICENSE").to_owned(),
    )
}

/// The project address; anything but a plain HTTPS address is not offered for opening.
pub(crate) fn about_repository_url() -> Option<&'static str> {
    const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
    let url = Url::parse(REPOSITORY).ok()?;
    let plain = url.scheme() == "https"
        && url.host_str().is_some_and(|host| !host.is_empty())
        && url.username().is_empty()
        && url.password().is_none();
    plain.then_some(REPOSITORY)
}
