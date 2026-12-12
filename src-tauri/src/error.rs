use serde::{Serialize, Serializer};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Keychain error: {0}")]
    Keychain(#[from] keyring::Error),
    #[error("Couldn't read the Keychain ({0}). Gossamr won't ask again until it is restarted")]
    KeychainUnavailable(String),
    #[error("Network error: {}", describe(.0))]
    Http(#[from] reqwest::Error),
    #[error("Unexpected response: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("Add a GitHub Project or a Jira account in Settings first")]
    NotSignedIn,
    /// A Jira connection whose token Gossamr no longer holds.
    #[error("Gossamr has no Jira token for this account. Make a new one in Settings")]
    NoJiraToken,
    /// The connection a piece of work was started for was removed, or now signs in as another account.
    #[error("The account this was for was removed or changed, so this was cancelled")]
    SiteChanged,
    /// Work that needs a tracker, asked of a GitHub account's scope, which has none.
    #[error("This needs a tracker. Add a GitHub Project or a Jira account in Settings")]
    NoTracker,
    /// A GitHub connection Gossamr holds no session for: removed, or not loaded at launch. Holds the login.
    #[error("The GitHub account {0} isn't connected to Gossamr. Connect it in Settings")]
    GithubNotConnected(String),
    #[error("Sign-in failed: {0}")]
    Auth(String),
    /// Something the person typed into a form, with the message written for them.
    #[error("{0}")]
    Input(String),
    /// Jira turned down the API token (revoked or expired), so only a new one restores the connection.
    #[error("Jira turned down your token. Make a new one to keep syncing")]
    ReauthRequired,
    #[error("{0}")]
    Claude(String),
    #[error("{0}")]
    Proposal(String),
    /// `gh` could not give a token, so nothing was sent to the host. `message` is already written for the person.
    #[error("{0}")]
    Credentials(String),
    /// A code host refused or failed a request; `message` is already written for the person.
    #[error("{message}")]
    CodeHost { status: u16, message: String },
    #[error("{message}")]
    RateLimited { message: String, retry_after_secs: u64 },
    /// GitHub refused a review because its commit or lines no longer match the pull request; already worded for the person.
    #[error("{0}")]
    ReviewOutdated(String),
    #[error("Jira returned {status}: {message}")]
    Api { status: u16, message: String },
}

/// The request's message with its causes appended ("connection reset", "dns error", "timed out"). Query strings are
/// dropped from the URL, and headers are never read.
fn describe(e: &reqwest::Error) -> String {
    let mut text = e.to_string();
    if let Some(url) = e.url().filter(|u| u.query().is_some()) {
        let mut bare = url.clone();
        bare.set_query(None);
        text = text.replace(url.as_str(), bare.as_str());
    }
    let mut cause = std::error::Error::source(e);
    while let Some(c) = cause {
        let part = c.to_string();
        if !text.contains(&part) {
            text.push_str(": ");
            text.push_str(&part);
        }
        cause = c.source();
    }
    text
}

/// Failures of the connection itself, which a later attempt may not see.
pub fn is_transport_failure(e: &reqwest::Error) -> bool {
    e.is_connect() || e.is_timeout() || e.is_request() || e.is_body()
}

impl From<harness::env::CaptureError> for Error {
    fn from(e: harness::env::CaptureError) -> Self {
        Error::Claude(e.to_string())
    }
}

impl Error {
    /// A failure of the network or of the server's availability, which says nothing a person can act on.
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Http(e) => is_transport_failure(e),
            Error::CodeHost { status, .. } => (500..600).contains(status),
            _ => false,
        }
    }
}

impl Error {
    pub fn needs_reauth(&self) -> bool {
        matches!(self, Error::ReauthRequired)
    }

    /// A provider refused the credentials, which is the cue to ask the connection how it stands.
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Error::ReauthRequired | Error::Api { status: 401, .. } | Error::CodeHost { status: 401, .. })
    }
}

// Commands return errors to the frontend as plain messages.
impl Serialize for Error {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_network_and_availability_failures_are_transient() {
        let host = |status| Error::CodeHost { status, message: String::new() };
        assert!(host(502).is_transient() && host(503).is_transient());
        assert!(!host(401).is_transient() && !host(403).is_transient() && !host(404).is_transient());
        assert!(!Error::RateLimited { message: String::new(), retry_after_secs: 5 }.is_transient());
        assert!(!Error::NotSignedIn.is_transient() && !Error::Auth("no".into()).is_transient());
        assert!(!Error::ReauthRequired.is_transient() && Error::ReauthRequired.needs_reauth() && !Error::NotSignedIn.needs_reauth());
    }

    #[test]
    fn a_refused_credential_is_unauthorized_and_a_failing_server_is_not() {
        assert!(Error::ReauthRequired.is_unauthorized());
        assert!(Error::Api { status: 401, message: String::new() }.is_unauthorized());
        assert!(Error::CodeHost { status: 401, message: String::new() }.is_unauthorized());
        assert!(!Error::Api { status: 503, message: String::new() }.is_unauthorized());
        assert!(!Error::CodeHost { status: 403, message: String::new() }.is_unauthorized());
    }
}
