//! Errors are sent to the window as a code, which it translates, plus an untranslated detail.

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Error {
    pub code: &'static str,
    pub detail: String,
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn err(code: &'static str, detail: impl ToString) -> Error {
    Error { code, detail: detail.to_string() }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        err("io", e)
    }
}
