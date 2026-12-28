mod broker;
mod config;
mod control;
mod launch;

pub use config::WindowsSandbox;
pub use control::{ExitReason, NetworkState, SessionControl};
pub(crate) use launch::SuspendedClient;

use std::io;
use std::net::SocketAddr;
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::process::ExitStatus;
use std::sync::Arc;
use std::time::Duration;

use honeycomb_core::{SandboxSession, SessionPaths};
use honeycomb_transport::{HostDatagram, HostEndpoint};
use tokio::io::DuplexStream;

use crate::{PresentationOptions, PresentationResult, disk, files::Files, process};

#[cfg(test)]
#[path = "../tests/unit/session/mod.rs"]
mod tests;

/// Owns the client, its helpers and the temporary workspace.
#[must_use]
pub struct WindowsSession {
    signals: Arc<control::Signals>,
    process: OwnedHandle,
    job: Option<OwnedHandle>,
    broker: Option<broker::Broker>,
    monitor: Option<disk::Monitor>,
    files: Files,
    desktop: Option<crate::desktop::Desktop>,
}

impl WindowsSession {
    /// Show a guarded desktop for at most the requested time, returning true on process exit.
    /// The caller must be on the active interactive desktop. Input goes to the client while visible.
    ///
    /// # Errors
    /// Fails for an unguarded desktop, invalid timeout, switch or wait error.
    pub fn present(&mut self, timeout: Duration) -> io::Result<bool> {
        self.show(timeout, None)
    }

    /// Show until exit, timeout or cancellation. Only process exit returns true.
    /// Cancellation returns control to the host without stopping the client.
    ///
    /// # Errors
    /// Fails if the desktop, guard, time limit or wait is invalid.
    pub fn present_until(
        &mut self,
        timeout: Duration,
        cancel: &crate::CancelPresentation,
    ) -> io::Result<bool> {
        self.show(timeout, Some(cancel))
    }

    /// Show a private desktop with an independent emergency shortcut. A missing
    /// timeout permits continuous use on the local console.
    ///
    /// # Errors
    /// Fails before switching if the guard cannot reserve the shortcut or run
    /// independently. Also fails on invalid options, switch or guard errors.
    pub fn present_guarded(
        &mut self,
        options: &PresentationOptions,
        cancel: &crate::CancelPresentation,
    ) -> io::Result<PresentationResult> {
        let timeout = options
            .timeout
            .map(process::finite_timeout)
            .transpose()?
            .unwrap_or(u32::MAX);
        let desktop = self.desktop.as_ref().ok_or(io::ErrorKind::Unsupported)?;
        desktop.present(
            &self.process,
            timeout,
            Some(options.shortcut),
            &self.signals.presentation,
            Some(cancel),
        )
    }

    fn show(
        &self,
        timeout: Duration,
        cancel: Option<&crate::CancelPresentation>,
    ) -> io::Result<bool> {
        let ms = process::finite_timeout(timeout)?;
        let desktop = self.desktop.as_ref().ok_or(io::ErrorKind::Unsupported)?;
        Ok(
            desktop.present(&self.process, ms, None, &self.signals.presentation, cancel)?
                == PresentationResult::Exited,
        )
    }

    fn release_jobs(&mut self) -> io::Result<()> {
        drop(self.job.take());
        self.broker.take().map_or(Ok(()), broker::Broker::stop)
    }

    fn cleanup(&mut self) -> io::Result<()> {
        self.desktop.take();
        let result = self.finish_monitor();
        crate::cleanup::finish(result, self.files.cleanup())
    }

    fn finish_monitor(&mut self) -> io::Result<()> {
        self.monitor.take().map_or(Ok(()), disk::Monitor::finish)
    }

    /// Wait for a clean exit and collect untrusted bytes from named files in data.
    /// The limit covers all files together. Results follow request order.
    /// Call before `try_wait` cleans the session. Timeout stops the client.
    ///
    /// # Errors
    /// Fails on an invalid timeout, failed session, missing or unsafe file,
    /// size overflow or cleanup failure. No partial results are returned.
    pub fn finish_with_files(
        self,
        names: &[&Path],
        max_bytes: usize,
        timeout: Duration,
    ) -> io::Result<Vec<Vec<u8>>> {
        let timeout_ms = process::finite_timeout(timeout)?;
        for name in names {
            crate::local_path::destination(name)?;
        }
        self.finish_output(timeout_ms, |root| {
            crate::output::collect(names, max_bytes, |name| {
                let file = crate::files::path::source(&root.join(name))?;
                let size = file.metadata()?.len();
                Ok((file, size))
            })
        })
    }

    pub(crate) fn finish_output<T>(
        mut self,
        timeout_ms: u32,
        read: impl FnOnce(&Path) -> io::Result<T>,
    ) -> io::Result<T> {
        let result = self
            .wait_for_output(timeout_ms)
            .and_then(|()| read(self.paths().writable_session));
        crate::cleanup::finish(result, self.stop())
    }

    fn wait_for_output(&mut self, timeout_ms: u32) -> io::Result<()> {
        if self.monitor.is_none() {
            return Err(io::Error::other("Session output is no longer available"));
        }
        let reason = self
            .signals
            .wait(&self.process, timeout_ms)?
            .ok_or(io::ErrorKind::TimedOut)?;
        self.finish_monitor()?;
        self.release_jobs()?;
        let message = match reason {
            ExitReason::Exited(status) if status.success() => return Ok(()),
            ExitReason::Exited(status) => format!("Session failed with {status}"),
            reason => format!("Session stopped: {reason:?}"),
        };
        Err(io::Error::new(io::ErrorKind::InvalidData, message))
    }

    /// Read the current forwarding state without waiting for a connection.
    ///
    /// # Errors
    /// Fails if Windows cannot query the client process.
    pub fn network_state(&self) -> io::Result<NetworkState> {
        self.signals.network(&self.process)
    }

    /// Poll for the cause of termination without removing the workspace.
    ///
    /// # Errors
    /// Fails if Windows cannot query the client exit status.
    pub fn exit_reason(&self) -> io::Result<Option<ExitReason>> {
        self.signals.wait(&self.process, 0)
    }

    /// Wait without cleaning up the workspace. A timeout returns `None` and leaves the client running.
    /// Use [`Self::exit_reason`] to poll without waiting.
    ///
    /// # Errors
    /// Fails if the timeout in whole milliseconds is outside `1..u32::MAX` or the query fails.
    pub fn wait_for_exit(&self, timeout: Duration) -> io::Result<Option<ExitReason>> {
        self.signals
            .wait(&self.process, process::finite_timeout(timeout)?)
    }

    /// Get a handle for monitoring or stopping the client from another thread.
    ///
    /// # Errors
    /// Fails if the process handle cannot be duplicated.
    pub fn control(&self) -> io::Result<SessionControl> {
        Ok(SessionControl {
            process: Arc::new(self.process.try_clone()?),
            signals: self.signals.clone(),
        })
    }

    /// Local listeners in policy order. Empty without a broker or after exit.
    ///
    /// # Errors
    /// Fails if the client process cannot be queried.
    pub fn endpoints(&self) -> io::Result<&[SocketAddr]> {
        let Some(broker) = &self.broker else {
            return Ok(&[]);
        };
        if self.network_state()? == NetworkState::Stopped {
            return Ok(&[]);
        }
        Ok(broker.endpoints())
    }

    fn host_endpoint(&mut self, index: usize) -> io::Result<&mut Option<HostEndpoint>> {
        if self.network_state()? == NetworkState::Stopped {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.broker
            .as_mut()
            .ok_or(io::ErrorKind::NotConnected)?
            .host(index)
    }

    /// Take the host end of one TCP channel by its position in the launch policy.
    /// The returned Tokio stream supports independent reads, writes and half-close.
    ///
    /// # Errors
    /// Fails for a stopped session, invalid index, wrong kind or previously taken channel.
    pub fn host_stream(&mut self, index: usize) -> io::Result<DuplexStream> {
        let slot = self.host_endpoint(index)?;
        let Some(HostEndpoint::Stream(stream)) =
            slot.take_if(|endpoint| matches!(endpoint, HostEndpoint::Stream(_)))
        else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        Ok(stream)
    }

    /// Take the host end of one UDP channel by its position in the launch policy.
    ///
    /// # Errors
    /// Fails for a stopped session, invalid index, wrong kind or previously taken channel.
    pub fn host_datagram(&mut self, index: usize) -> io::Result<HostDatagram> {
        let slot = self.host_endpoint(index)?;
        let Some(HostEndpoint::Datagram(datagram)) =
            slot.take_if(|endpoint| matches!(endpoint, HostEndpoint::Datagram(_)))
        else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        Ok(datagram)
    }
}

impl SandboxSession for WindowsSession {
    fn paths(&self) -> SessionPaths<'_> {
        self.files.paths()
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let Some(status) = process::wait_status(&self.process, 0)? else {
            return Ok(None);
        };
        crate::cleanup::finish(self.release_jobs(), self.cleanup())?;
        Ok(Some(status))
    }

    fn stop(&mut self) -> io::Result<()> {
        if matches!(process::exited(&self.process, 0), Ok(false)) {
            self.signals.reason.get_or_init(|| ExitReason::Stopped);
        }
        let stopped = self.release_jobs();
        let exited = process::exited(&self.process, process::STOP_TIMEOUT_MS);
        crate::cleanup::after_exit(stopped, exited, || self.cleanup())
    }
}

impl Drop for WindowsSession {
    fn drop(&mut self) {
        if self.job.is_some() || self.broker.is_some() {
            let _ = self.stop();
        } else if self.files.has_lease() {
            // Retry failed cleanup without waiting through a second stop timeout.
            let _ = self.try_wait();
        }
    }
}
