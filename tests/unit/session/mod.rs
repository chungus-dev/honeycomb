mod clipboard;
mod desktop;
mod files;
mod host;
mod isolation;
mod job;
mod lifecycle;
mod network;
mod outputs;
mod profile;
mod proxy;
mod restricted;
mod system;
mod tree;

use honeycomb_core::{Sandbox, SandboxError, SandboxPolicy};

use super::*;
use crate::DesktopMode;
pub(super) use job::disable_cpu_limit;

pub(super) fn sandbox() -> io::Result<WindowsSandbox> {
    WindowsSandbox::new("tests", DesktopMode::Shared)
}

fn current_test() -> io::Result<SuspendedClient> {
    sandbox()?
        .suspend(process::probe::stage)
        .map_err(io::Error::other)
}

fn run_probe(client: SuspendedClient) -> io::Result<()> {
    finish_probe(client.start().map_err(io::Error::other)?)
}

fn finish_probe(session: WindowsSession) -> io::Result<()> {
    session.finish_output(process::STOP_TIMEOUT_MS, |data| {
        assert!(data.join("checked").is_file());
        Ok(())
    })
}

fn probe() -> io::Result<SuspendedClient> {
    probe_in(&sandbox()?)
}

fn probe_in(sandbox: &WindowsSandbox) -> io::Result<SuspendedClient> {
    sandbox
        .suspend(|_| process::Command::new(&process::probe::path()?))
        .map_err(io::Error::other)
}
