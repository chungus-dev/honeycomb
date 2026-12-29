#![cfg(any(windows, test))]

mod cache_index;
mod cleanup;
mod local_path;
mod manifest;
mod output;
mod process;

#[cfg(windows)]
mod content;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod disk;
#[cfg(windows)]
mod files;
#[cfg(windows)]
mod job;
#[cfg(windows)]
mod network;
#[cfg(windows)]
mod profile;
#[cfg(windows)]
mod session;
#[cfg(windows)]
mod token;

#[cfg(all(test, windows))]
#[path = "../tests/unit/fixtures.rs"]
mod fixtures;

#[cfg(windows)]
use std::io;

#[cfg(windows)]
pub use self::{
    content::{ContentLimits, ContentStore, Download},
    desktop::{CancelPresentation, DesktopMode},
    files::cache::CachedBlob,
    job::ProcessPolicy,
    output::OutputReport,
    session::{ExitReason, NetworkState, SessionControl, WindowsSandbox, WindowsSession},
};
pub use cache_index::CacheUsage;
#[cfg(windows)]
pub use honeycomb_core::{
    CancelLaunch, ConnectProxyPolicy, ENDPOINTS_FILE, EmergencyShortcut, FileArea, HostChannel,
    Launch, LaunchArgument, PresentationOptions, PresentationResult, Protocol, Route, RouteScope,
    Sandbox, SandboxError, SandboxPolicy, SandboxSession, SessionPaths, StagedFile,
};
#[cfg(windows)]
pub use honeycomb_transport::{
    ConnectProxy, ConnectRequest, HostDatagram, MAX_SLOTS, NetworkLimits, ProtectedUdp,
};
pub use manifest::Blob;
pub use output::{OutputPolicy, OutputRule};

#[cfg(windows)]
fn check(success: i32) -> io::Result<()> {
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
fn win32_size(size: usize) -> io::Result<u32> {
    u32::try_from(size).map_err(|_| io::ErrorKind::InvalidInput.into())
}
