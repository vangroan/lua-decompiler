use std::fmt::{self, Formatter};

pub type Result<T> = std::result::Result<T, self::Error>;

#[derive(Debug)]
pub struct Error {
    kind: ErrorKind,
    /// Whether [`Error::at`] has recorded where the error occurred.
    located: bool,
}

/// Cause of an [`Error`], as returned by [`Error::kind`].
#[derive(Debug)]
pub enum ErrorKind {
    /// The chunk is malformed, or its layout is not supported. Holds the
    /// message.
    Decoder(String),
    /// The chunk was decoded, but its instructions could not be turned into
    /// Lua source. Holds the message.
    Parser(String),
    /// Reading or writing failed.
    Io(std::io::Error),
    /// Writing the source text failed.
    Fmt(std::fmt::Error),
}

impl Error {
    /// What caused the error.
    ///
    /// The messages inside do not name the kind; the [`Display`](fmt::Display)
    /// form of the error does.
    pub fn kind(&self) -> &ErrorKind {
        &self.kind
    }

    pub fn new_decoder(message: impl ToString) -> Self {
        Error {
            kind: ErrorKind::Decoder(message.to_string()),
            located: false,
        }
    }

    pub fn new_parser(message: impl ToString) -> Self {
        Error {
            kind: ErrorKind::Parser(message.to_string()),
            located: false,
        }
    }

    pub fn with_context(mut self, context: impl ToString) -> Self {
        let context = context.to_string();
        match &mut self.kind {
            ErrorKind::Decoder(message) | ErrorKind::Parser(message) => {
                *message = format!("{context}: {message}");
            }
            ErrorKind::Io(_) | ErrorKind::Fmt(_) => {}
        }
        self
    }

    /// Prefix the message with the location where the error occurred,
    /// unless an inner location was already recorded.
    ///
    /// Nested reconstruction steps can then each locate their errors without
    /// an error from deep inside being prefixed by every enclosing step.
    pub fn at(self, location: impl ToString) -> Self {
        if self.located {
            return self;
        }
        let mut error = self.with_context(location);
        error.located = true;
        error
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        use ErrorKind::*;

        match &self.kind {
            Decoder(msg) => write!(f, "decoder error: {msg}"),
            Parser(msg) => write!(f, "parser error: {msg}"),
            Io(err) => fmt::Display::fmt(err, f),
            Fmt(err) => fmt::Display::fmt(err, f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            ErrorKind::Io(err) => Some(err),
            ErrorKind::Fmt(err) => Some(err),
            ErrorKind::Decoder(_) | ErrorKind::Parser(_) => None,
        }
    }
}

impl From<std::io::Error> for self::Error {
    fn from(err: std::io::Error) -> Self {
        Error {
            kind: ErrorKind::Io(err),
            located: false,
        }
    }
}

impl From<std::fmt::Error> for self::Error {
    fn from(err: std::fmt::Error) -> Self {
        Error {
            kind: ErrorKind::Fmt(err),
            located: false,
        }
    }
}

/// Allow `error.into()` where a failed [`Result`] is expected.
impl<T> From<Error> for Result<T> {
    fn from(error: Error) -> Self {
        Err(error)
    }
}
