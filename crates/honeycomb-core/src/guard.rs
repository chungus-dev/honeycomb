use std::io;

use crate::{EmergencyShortcut, PresentationResult};

pub const STARTUP_MS: u32 = 10_000;
pub const SHORTCUT_BUSY: u8 = 20;
pub const UNSUPPORTED: u8 = 21;
pub const VERSION: &str = "HoneycombDesktop/2";

/// # Errors
/// Rejects function keys outside F1 through F11.
pub fn shortcut_code(key: Option<EmergencyShortcut>) -> io::Result<u8> {
    match key {
        None => Ok(0),
        Some(EmergencyShortcut::CtrlShift(n @ 1..=11)) => Ok(n),
        Some(EmergencyShortcut::CtrlAlt(n @ 1..=11)) => Ok(n + 12),
        Some(_) => Err(io::ErrorKind::InvalidInput.into()),
    }
}

/// # Errors
/// Rejects unknown shortcuts and unbounded presentations without a shortcut.
pub fn shortcut(code: u8, timeout: u32) -> io::Result<Option<EmergencyShortcut>> {
    match code {
        0 if timeout != u32::MAX => Ok(None),
        1..=11 => Ok(Some(EmergencyShortcut::CtrlShift(code))),
        13..=23 => Ok(Some(EmergencyShortcut::CtrlAlt(code - 12))),
        _ => Err(io::ErrorKind::InvalidInput.into()),
    }
}

// Neither an ordinary exit nor a failed helper can report a successful presentation.
#[must_use]
pub const fn exit_code(result: PresentationResult) -> u8 {
    match result {
        PresentationResult::Exited => 10,
        PresentationResult::Dismissed => 11,
        PresentationResult::EmergencyReturn => 12,
        PresentationResult::TimedOut => 13,
    }
}

/// # Errors
/// Rejects exit codes outside the guard protocol.
pub fn outcome(code: u32) -> io::Result<PresentationResult> {
    [
        PresentationResult::Exited,
        PresentationResult::Dismissed,
        PresentationResult::EmergencyReturn,
        PresentationResult::TimedOut,
    ]
    .into_iter()
    .find(|result| u32::from(exit_code(*result)) == code)
    .ok_or_else(|| io::Error::other("Desktop guard failed"))
}

#[cfg(test)]
#[path = "../tests/unit/guard.rs"]
mod tests;
