#[cfg(windows)]
mod attributes;
#[cfg(windows)]
mod mitigations;
#[cfg(windows)]
mod native;
pub(crate) mod watchdog;

#[cfg(windows)]
pub(crate) use native::{STOP_TIMEOUT_MS, exited, resume, verify, wait_status};

use std::io;
use std::path::Path;
use std::time::Duration;

const MAX_COMMAND_UNITS: usize = 32_767;

pub(crate) struct Command {
    application: Vec<u16>,
    line: Vec<u16>,
}

impl Command {
    pub(crate) fn new(executable: &Path) -> io::Result<Self> {
        let path = crate::local_path::parse(executable)?;
        let mut application: Vec<_> = path
            .original
            .encode_utf16()
            .take(MAX_COMMAND_UNITS)
            .collect();
        if application.len() + 3 > MAX_COMMAND_UNITS {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let quote = u16::from(b'"');

        // CreateProcessW selects the image separately. Quote argv[0] for the client.
        let mut line = Vec::with_capacity(application.len() + 3);
        line.push(quote);
        line.extend_from_slice(&application);
        line.extend([quote, 0]);
        application.push(0);
        Ok(Self { application, line })
    }

    pub(crate) fn arguments(mut self, args: &[&str]) -> io::Result<Self> {
        const QUOTE: u16 = b'"' as u16;
        const SLASH: u16 = b'\\' as u16;
        self.line.pop();
        let line = &mut self.line;
        for arg in args {
            line.extend([u16::from(b' '), QUOTE]);
            // CRT quoting doubles backslashes before a quote, including the closing one.
            let mut slashes = 0;
            for unit in arg.encode_utf16() {
                if unit == 0 || line.len() >= MAX_COMMAND_UNITS {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                if unit == QUOTE {
                    line.extend(std::iter::repeat_n(SLASH, slashes + 1));
                }
                line.push(unit);
                slashes = if unit == SLASH { slashes + 1 } else { 0 };
            }
            line.extend(std::iter::repeat_n(SLASH, slashes));
            line.push(QUOTE);
            if line.len() >= MAX_COMMAND_UNITS {
                return Err(io::ErrorKind::InvalidInput.into());
            }
        }
        line.push(0);
        Ok(self)
    }
}

pub(crate) fn finite_timeout(duration: Duration) -> io::Result<u32> {
    let ms = u32::try_from(duration.as_millis()).map_err(|_| io::ErrorKind::InvalidInput)?;
    // Win32 treats zero as a poll and MAXDWORD as an infinite wait.
    if matches!(ms, 0 | u32::MAX) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(ms)
}

#[cfg(all(test, windows))]
#[path = "../tests/unit/process/probe.rs"]
pub(crate) mod probe;

#[cfg(test)]
#[path = "../tests/unit/process.rs"]
mod tests;
