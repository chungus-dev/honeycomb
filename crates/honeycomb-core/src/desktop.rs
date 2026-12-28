use std::time::Duration;

/// Press the modifiers with a function key from F1 through F11. Windows reserves F12.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EmergencyShortcut {
    /// Control + Shift + the numbered function key.
    CtrlShift(u8),
    /// Control + Alt + the numbered function key.
    CtrlAlt(u8),
}

/// Settings for one visit to a private desktop.
#[derive(Clone, Copy, Debug)]
pub struct PresentationOptions {
    /// Fail before switching if Windows cannot reserve this shortcut.
    pub shortcut: EmergencyShortcut,
    /// None keeps the desktop visible until exit, dismissal or emergency return.
    pub timeout: Option<Duration>,
}

/// Why the private desktop stopped being visible.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentationResult {
    /// The client process ended.
    Exited,
    /// The host dismissed this presentation.
    Dismissed,
    /// The shortcut was used, input changed desktops, or keyboard monitoring stopped.
    EmergencyReturn,
    /// The presentation reached its time limit.
    TimedOut,
}
