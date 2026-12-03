use std::fmt::{self, Formatter};

pub type Result<T> = std::result::Result<T, self::Error>;

#[derive(Debug)]
pub struct Error {
    kind: ErrorKind,
}

#[derive(Debug)]
pub enum ErrorKind {
    Decoder(String),
    Parser(String),
    Io(std::io::Error),
    Fmt(std::fmt::Error),
}

impl Error {
    pub fn new_decoder(message: impl ToString) -> Self {
        Error {
            kind: ErrorKind::Decoder(message.to_string()),
        }
    }

    pub fn new_parser(message: impl ToString) -> Self {
        Error {
            kind: ErrorKind::Parser(message.to_string()),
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
        }
    }
}

impl From<std::fmt::Error> for self::Error {
    fn from(err: std::fmt::Error) -> Self {
        Error {
            kind: ErrorKind::Fmt(err),
        }
    }
}

/// Allow `error.into()` where a failed [`Result`] is expected.
impl<T> From<Error> for Result<T> {
    fn from(error: Error) -> Self {
        Err(error)
    }
}
