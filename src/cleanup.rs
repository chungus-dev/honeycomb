use std::{error::Error, fmt, io};

#[derive(Debug)]
struct CleanupFailure {
    cause: io::Error,
    cleanup: io::Error,
}

impl fmt::Display for CleanupFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (cleanup also failed with {})",
            self.cause, self.cleanup
        )
    }
}

impl Error for CleanupFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.cause)
    }
}

pub(crate) fn report(cause: io::Error, cleanup: io::Result<()>) -> io::Error {
    match cleanup {
        Ok(()) => cause,
        Err(cleanup) => io::Error::new(cause.kind(), CleanupFailure { cause, cleanup }),
    }
}

pub(crate) fn finish<T>(result: io::Result<T>, cleanup: io::Result<()>) -> io::Result<T> {
    match result {
        Ok(value) => cleanup.map(|()| value),
        Err(error) => Err(report(error, cleanup)),
    }
}

pub(crate) fn after_exit(
    stopped: io::Result<()>,
    exited: io::Result<bool>,
    cleanup: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let result = match exited {
        Ok(true) => cleanup(),
        Ok(false) => Err(io::ErrorKind::TimedOut.into()),
        Err(error) => Err(error),
    };
    finish(stopped, result)
}

#[cfg(test)]
#[path = "../tests/unit/cleanup.rs"]
mod tests;
