use thiserror::Error;

/// What went wrong. More variants may be added.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum MdfError {
    /// No channel with that name (optionally: in that group) exists.
    ///
    /// Raised by every data operation (`read`, `values`, `time_range`,
    /// `conversion`, `byte_ranges`). Metadata lookups (`group`, `channel`)
    /// return `None` instead.
    #[error("{}", channel_not_found_message(.name, .group))]
    ChannelNotFound {
        /// The channel name looked up.
        name: String,
        /// The group the lookup was restricted to: its name, or
        /// `#<position>` for a [`GroupRef::Index`](crate::GroupRef::Index).
        group: Option<String>,
    },

    /// A `ReadOptions` value (or another argument) is not usable, or a method
    /// was called at the wrong time (a record written before its data block
    /// is started).
    #[error("Invalid argument: {0}")]
    InvalidArgument(String),

    /// The file, or a part of it that was read, ends too early.
    #[error("Buffer too small at {file}:{line}: need at least {expected} bytes, got {actual}")]
    TooShortBuffer {
        /// Bytes there are.
        actual: usize,
        /// Bytes needed.
        expected: usize,
        /// Source file of this crate that noticed it.
        file: &'static str,
        /// Line in that source file.
        line: u32,
    },

    /// The file does not start with `MDF     `.
    #[error(r#"Invalid file identifier: Expected "MDF     ", found {0}"#)]
    FileIdentifierError(String),

    /// The file is an MDF version older than 4.1.
    #[error(r#"File version too low: Expected "> 4.1", found {0}"#)]
    FileVersioningError(String),

    /// A link leads to a block of another type.
    #[error("Invalid block identifier: Expected {expected:?}, got {actual:?}")]
    BlockIDError {
        /// The id found.
        actual: String,
        /// The id or ids allowed.
        expected: String,
    },

    /// The file is damaged or breaks the MDF specification.
    #[error("Invalid file: {0}")]
    InvalidFile(String),

    /// A valid file, or request, that this crate cannot handle.
    #[error("Not supported: {0}")]
    Unsupported(String),

    /// An index that is damaged or was made by an older version. (A source
    /// of the wrong size is an `InvalidArgument`.)
    #[error("Invalid index: {0}")]
    InvalidIndex(String),

    /// A request to a file's URL failed.
    #[error("{message}")]
    Http {
        /// What failed.
        message: String,
        /// Status of the response, if the server's answer was the problem.
        status: Option<u16>,
        /// The underlying transport or TLS error, if there was one. Left out
        /// when its text would show a part of the URL that `message` hides
        /// (query, user info).
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    },

    /// JSON that could not be read or written.
    #[error("JSON error: {0}")]
    Json(#[source] serde_json::Error),

    /// Reading or writing a file failed.
    #[error("I/O error: {0}")]
    IOError(#[from] std::io::Error),

    /// The version in the file's first block is not a number.
    #[error("Invalid version string: {0}")]
    InvalidVersionString(String),

    /// Links that form a cycle, or a block that cannot hold its links.
    #[error("Block linking error: {0}")]
    BlockLinkError(String),

    /// A block with contradictory fields cannot be written.
    #[error("Block serialization error: {0}")]
    BlockSerializationError(String),

    /// Conversions refer to each other over too many levels.
    #[error("Conversion chain too deep: maximum depth of {max_depth} exceeded")]
    ConversionChainTooDeep {
        /// Levels allowed.
        max_depth: usize,
    },

    /// A conversion refers to itself.
    #[error("Conversion chain cycle detected at block address {address:#x}")]
    ConversionChainCycle {
        /// File offset of the conversion.
        address: u64,
    },
}

fn channel_not_found_message(name: &str, group: &Option<String>) -> String {
    match group {
        Some(g) => format!("Channel '{}' not found in group '{}'", name, g),
        None => format!("Channel '{}' not found", name),
    }
}

impl MdfError {
    /// The error for bytes `[.., expected)` of a buffer or file that holds only
    /// `actual`.
    #[track_caller]
    pub(crate) fn too_short(actual: usize, expected: u64) -> Self {
        let caller = std::panic::Location::caller();
        MdfError::TooShortBuffer {
            actual,
            expected: usize::try_from(expected).unwrap_or(usize::MAX),
            file: caller.file(),
            line: caller.line(),
        }
    }

    /// This error about a part of the file, saying where: a kind with a
    /// message keeps its kind, any other becomes `InvalidFile`.
    pub(crate) fn within(&self, place: impl std::fmt::Display) -> Self {
        match self {
            MdfError::Unsupported(message) => MdfError::Unsupported(format!("{place}: {message}")),
            MdfError::InvalidFile(message) => MdfError::InvalidFile(format!("{place}: {message}")),
            other => MdfError::InvalidFile(format!("{place}: {other}")),
        }
    }

    /// A failure to `action` ("open", "create") the file at `path`, which the
    /// operating system's text does not name.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn at_path(e: std::io::Error, action: &str, path: impl AsRef<std::path::Path>) -> Self {
        let path = path.as_ref().display();
        MdfError::IOError(std::io::Error::new(e.kind(), format!("cannot {action} '{path}': {e}")))
    }

    /// This error, of the same kind, naming the file it is about where the
    /// kind has a text.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn in_file(self, path: &str) -> Self {
        match self {
            MdfError::FileIdentifierError(found) => MdfError::FileIdentifierError(format!("{found} in '{path}'")),
            MdfError::FileVersioningError(found) => MdfError::FileVersioningError(format!("{found} in '{path}'")),
            MdfError::InvalidFile(text) => MdfError::InvalidFile(format!("'{path}': {text}")),
            MdfError::Unsupported(text) => MdfError::Unsupported(format!("'{path}': {text}")),
            other => other,
        }
    }

    /// The error whose text an index keeps: `error.to_string()` with its kind
    /// back, as far as the text tells it.
    pub(crate) fn from_text(text: &str) -> Self {
        let kinds: [(&str, fn(String) -> MdfError); 3] = [
            ("Invalid file: ", MdfError::InvalidFile),
            ("Not supported: ", MdfError::Unsupported),
            ("Block linking error: ", MdfError::BlockLinkError),
        ];
        kinds
            .iter()
            .find_map(|(prefix, kind)| text.strip_prefix(prefix).map(|message| kind(message.to_string())))
            .unwrap_or_else(|| MdfError::InvalidFile(text.to_string()))
    }

    /// An [`MdfError::Http`] without a status or source.
    #[cfg(feature = "http")]
    pub(crate) fn http(message: impl Into<String>) -> Self {
        MdfError::Http {
            message: message.into(),
            status: None,
            source: None,
        }
    }

    /// The error for a response with a failure `status`.
    #[cfg(feature = "http")]
    pub(crate) fn http_status(status: u16, url: &str) -> Self {
        MdfError::Http {
            message: format!("HTTP request failed with status {status}: {url}"),
            status: Some(status),
            source: None,
        }
    }

    /// The conversion at `address` refers to `link`, which no reader can use.
    /// A copy without it would give other values instead of an error.
    pub(crate) fn broken_reference(address: u64, link: u64) -> Self {
        MdfError::BlockLinkError(format!(
            "the conversion at {address:#x} refers to {link:#x}, where there is no text or conversion"
        ))
    }

    /// Build a [`MdfError::ChannelNotFound`].
    pub fn channel_not_found(name: &str, group: Option<&str>) -> Self {
        MdfError::ChannelNotFound {
            name: name.to_string(),
            group: group.map(str::to_string),
        }
    }
}
