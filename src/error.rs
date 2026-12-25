//! Small in-tree error type covering the subset of `anyhow`'s API used by this
//! program. The build environment for the shipped overlay has no crates.io
//! access, so keeping this in-tree avoids an extra dependency.
//!
//! `Error` deliberately does not implement `std::error::Error`, which lets the
//! blanket `From<E>` conversion stay coherent with the standard library. The
//! context chain is owned (`Box<Error>`) rather than type-erased and is printed
//! with `{:#}` / `{:?}`; `{}` prints only the outermost message.

use std::fmt::{self, Display};

pub struct Error {
    message: String,
    source: Option<Box<Error>>,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn msg<M: Display>(message: M) -> Self {
        Self { message: message.to_string(), source: None }
    }

    pub fn context<C: Display>(mut self, context: C) -> Self {
        // Preserve the previous chain under the new outer message.
        let previous = std::mem::replace(&mut self, Error { message: context.to_string(), source: None });
        Error { message: self.message, source: Some(Box::new(previous)) }
    }
}

impl Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if f.alternate() {
            write!(f, "{}", self.message)?;
            let mut source = self.source.as_deref();
            while let Some(err) = source {
                write!(f, ": {}", err.message)?;
                source = err.source.as_deref();
            }
            Ok(())
        } else {
            f.write_str(&self.message)
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `{:?}` mirrors `{:#}` so debug prints never hide the context chain.
        write!(f, "{self:#}")
    }
}

impl<E> From<E> for Error
where
    E: std::error::Error + Send + Sync + 'static,
{
    fn from(error: E) -> Self {
        Self { message: error.to_string(), source: None }
    }
}

pub trait Context<T> {
    fn context<C: Display>(self, context: C) -> Result<T>;
    fn with_context<C: Display, F: FnOnce() -> C>(self, f: F) -> Result<T>;
}

impl<T, E: Into<Error>> Context<T> for std::result::Result<T, E> {
    fn context<C: Display>(self, context: C) -> Result<T> {
        self.map_err(|error| error.into().context(context))
    }

    fn with_context<C: Display, F: FnOnce() -> C>(self, f: F) -> Result<T> {
        self.map_err(|error| error.into().context(f()))
    }
}

impl<T> Context<T> for Option<T> {
    fn context<C: Display>(self, context: C) -> Result<T> {
        self.ok_or_else(|| Error::msg(context))
    }

    fn with_context<C: Display, F: FnOnce() -> C>(self, f: F) -> Result<T> {
        self.ok_or_else(|| Error::msg(f()))
    }
}

#[macro_export]
macro_rules! anyhow {
    ($($arg:tt)*) => {
        $crate::error::Error::msg(format!($($arg)*))
    };
}

#[macro_export]
macro_rules! bail {
    ($($arg:tt)*) => {
        return Err($crate::error::Error::msg(format!($($arg)*)))
    };
}
