#![forbid(unsafe_code)]

mod desktop;
pub mod guard;
mod launch;
mod network;
mod sandbox;
pub mod worker;

pub use desktop::{EmergencyShortcut, PresentationOptions, PresentationResult};
pub use launch::{CancelLaunch, Launch};
pub use network::{
    ConnectProxyPolicy, ENDPOINTS_FILE, HostChannel, MAX_DECISION_TIMEOUT, MAX_SLOTS, Protocol,
    Route, RouteScope, valid_connect_host,
};
pub use sandbox::{
    FileArea, LaunchArgument, Sandbox, SandboxError, SandboxPolicy, SandboxSession, SessionPaths,
    StagedFile,
};
