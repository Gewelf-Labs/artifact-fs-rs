use std::{error::Error as StdError, fmt, io, sync::Arc};

/// Shared failure categories used by stores, workers, and filesystem adapters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Cancelled,
    DeadlineExceeded,
    Stopped,
    BlobTooLarge,
    RepoChanged,
    NotReady,
    Filesystem {
        errno: Option<i32>,
    },
    Sqlite,
    Git {
        exit_code: Option<i32>,
        signal: Option<i32>,
    },
    Other,
}

#[derive(Clone)]
pub struct Error(Arc<ErrorInner>);

struct ErrorInner {
    kind: ErrorKind,
    message: String,
    causes: Vec<Error>,
    source: Option<Arc<dyn StdError + Send + Sync>>,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self(Arc::new(ErrorInner {
            kind,
            message: message.into(),
            causes: Vec::new(),
            source: None,
        }))
    }
    pub fn cancelled() -> Self {
        Self::new(ErrorKind::Cancelled, "operation cancelled")
    }
    pub fn deadline_exceeded() -> Self {
        Self::new(ErrorKind::DeadlineExceeded, "deadline exceeded")
    }
    pub fn stopped() -> Self {
        Self::new(ErrorKind::Stopped, "operation stopped")
    }
    pub fn blob_too_large() -> Self {
        Self::new(ErrorKind::BlobTooLarge, "blob too large")
    }
    pub fn repo_changed(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::RepoChanged, message)
    }
    pub fn not_ready(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::NotReady, message)
    }
    pub fn sqlite(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Sqlite, message)
    }

    pub fn filesystem(error: io::Error) -> Self {
        let errno = error.raw_os_error();
        Self(Arc::new(ErrorInner {
            kind: ErrorKind::Filesystem { errno },
            message: error.to_string(),
            causes: Vec::new(),
            source: Some(Arc::new(error)),
        }))
    }

    pub fn with_source<E>(kind: ErrorKind, message: impl Into<String>, source: E) -> Self
    where
        E: StdError + Send + Sync + 'static,
    {
        Self(Arc::new(ErrorInner {
            kind,
            message: message.into(),
            causes: Vec::new(),
            source: Some(Arc::new(source)),
        }))
    }

    /// Retain both failures when reporting the primary operation and its cleanup/status error.
    pub fn combine(primary: Error, secondary: Error) -> Self {
        let kind = primary.kind().clone();
        let message = format!("{primary}; additionally: {secondary}");
        Self(Arc::new(ErrorInner {
            kind,
            message,
            causes: vec![primary, secondary],
            source: None,
        }))
    }

    pub fn kind(&self) -> &ErrorKind {
        &self.0.kind
    }
    pub fn message(&self) -> &str {
        &self.0.message
    }
    pub fn causes(&self) -> &[Error] {
        &self.0.causes
    }
    pub fn is_cancelled(&self) -> bool {
        matches!(self.kind(), ErrorKind::Cancelled)
    }
    pub fn is_deadline_exceeded(&self) -> bool {
        matches!(self.kind(), ErrorKind::DeadlineExceeded)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Error")
            .field("kind", self.kind())
            .field("message", &self.message())
            .field("causes", &self.causes())
            .finish()
    }
}
impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.0
            .source
            .as_deref()
            .map(|s| s as &(dyn StdError + 'static))
            .or_else(|| {
                self.causes()
                    .first()
                    .map(|cause| cause as &(dyn StdError + 'static))
            })
    }
}
impl From<io::Error> for Error {
    fn from(value: io::Error) -> Self {
        Self::filesystem(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_is_distinct() {
        let error = Error::deadline_exceeded();
        assert!(error.is_deadline_exceeded());
        assert!(!error.is_cancelled());
        assert_eq!(error.kind(), &ErrorKind::DeadlineExceeded);
    }

    #[test]
    fn combined_error_retains_both_causes() {
        let combined = Error::combine(
            Error::repo_changed("prepare failed"),
            Error::sqlite("status write failed"),
        );
        assert_eq!(combined.causes().len(), 2);
        assert_eq!(combined.causes()[0].kind(), &ErrorKind::RepoChanged);
        assert_eq!(combined.causes()[1].kind(), &ErrorKind::Sqlite);
    }
}
