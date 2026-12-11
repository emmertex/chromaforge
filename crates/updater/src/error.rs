pub const NO_KEY: &str = "this build can't verify updates (it was made without an update key), so it does not download or install them; get the new version from its release page";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    Unsupported(String),
    Net(String),
    Http { code: u16, what: String },
    Parse(String),
    Insecure(String),
    NoAssetFor { version: String, target: String },
    Verify(String),
    Signature(String),
    NoKey,
    Io(String),
    Install(String),
    Cancelled,
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UpdateError::Unsupported(why) => write!(f, "{why}"),
            UpdateError::Net(why) => write!(f, "could not reach the release server: {why}"),
            UpdateError::Http { code, what } => write!(f, "the release server answered {code} ({what})"),
            UpdateError::Parse(why) => write!(f, "the release information could not be read: {why}"),
            UpdateError::Insecure(what) => write!(f, "refusing {what}: https is required"),
            UpdateError::NoAssetFor { version, target } => {
                write!(f, "release {version} has no download for this system ({target}); get it from the releases page instead")
            }
            UpdateError::Verify(why) => write!(f, "the downloaded update did not check out: {why}"),
            UpdateError::Signature(why) => write!(f, "the update could not be verified, so it was not installed: {why}"),
            UpdateError::NoKey => write!(f, "{NO_KEY}"),
            UpdateError::Io(why) => write!(f, "{why}"),
            UpdateError::Install(why) => write!(f, "the update could not be installed: {why}"),
            UpdateError::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl std::error::Error for UpdateError {}

impl From<lcc_net::NetError> for UpdateError {
    fn from(e: lcc_net::NetError) -> Self {
        match e {
            lcc_net::NetError::Status { code, reason } => UpdateError::Http { code, what: reason },
            other => UpdateError::Net(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_maps_to_http() {
        let e: UpdateError = lcc_net::NetError::Status { code: 404, reason: "Not Found".into() }.into();
        assert_eq!(e, UpdateError::Http { code: 404, what: "Not Found".into() });
        let e: UpdateError = lcc_net::NetError::Cancelled.into();
        assert!(matches!(e, UpdateError::Net(_)));
    }
}
