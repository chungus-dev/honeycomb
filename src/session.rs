mod broker;
mod config;
mod control;
mod launch;

pub use config::WindowsSandbox;
pub(crate) use control::Signals;
pub use control::{ExitReason, NetworkState, SessionControl};
pub(crate) use launch::SuspendedClient;

use std::io::{self, Read};
use std::net::SocketAddr;
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use honeycomb_core::{SandboxSession, SessionPaths};
use honeycomb_transport::{HostDatagram, HostEndpoint, ProtectedUdp};
use tokio::io::DuplexStream;

use crate::{
    OutputPolicy, OutputReport, PresentationOptions, PresentationResult, disk, files::Files,
    process,
};

#[cfg(test)]
#[path = "../tests/unit/session/mod.rs"]
mod tests;

/// Owns the client, its helpers and the temporary workspace.
#[must_use]
pub struct WindowsSession {
    signals: Arc<Signals>,
    process: OwnedHandle,
    job: Option<Arc<crate::job::Client>>,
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
        self.signals.revoke_network();
        let stopped = self.signals.stop_tree();
        if stopped.is_ok() {
            self.job.take();
        }
        let broker = self.broker.take().map_or(Ok(()), broker::Broker::stop);
        crate::cleanup::finish(stopped, broker)
    }

    fn cleanup(&mut self) -> io::Result<()> {
        if self.job.is_some() {
            // Leave the lease for recovery if the tree could still be writing.
            return Ok(());
        }
        self.desktop.take();
        let result = self.finish_monitor();
        crate::cleanup::finish(result, self.files.cleanup())
    }

    fn finish_monitor(&mut self) -> io::Result<()> {
        self.monitor.take().map_or(Ok(()), disk::Monitor::finish)
    }

    /// Wait for a clean exit and collect untrusted bytes from named files in data.
    /// Use the exact long names, including case. Results follow request order.
    /// The byte limit covers all requested files together.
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
            let mut walk = crate::files::walk::Walk::new(root)?;
            crate::output::collect(names, max_bytes, |name| {
                let mut output = None;
                walk.visit(
                    name,
                    None,
                    || Ok(()),
                    |_, file, size| {
                        output = Some((file, size));
                        Ok(())
                    },
                )?;
                output.ok_or_else(|| io::ErrorKind::NotFound.into())
            })
        })
    }

    /// Consume the session and stream selected files after the client and helper exit.
    /// The callback receives the relative path, logical size and a bounded reader.
    /// Read each file completely before returning success. All contents are untrusted.
    ///
    /// The deadline covers waiting and export. Set the cancellation flag to stop
    /// between reads. A blocking callback must implement its own timeout.
    /// Check the report for the original exit, partial progress and cleanup errors.
    pub fn finish_with_outputs(
        mut self,
        policy: &OutputPolicy<'_>,
        timeout: Duration,
        cancel: &AtomicBool,
        consume: impl FnMut(&Path, u64, &mut dyn Read) -> io::Result<()>,
    ) -> OutputReport {
        let mut report = OutputReport::new();
        report.export = (|| {
            process::finite_timeout(timeout)?;
            let deadline = crate::output::Deadline {
                end: Instant::now() + timeout,
                cancel,
            };
            policy.validate()?;
            loop {
                deadline.check()?;
                let remaining = deadline.end.saturating_duration_since(Instant::now());
                let wait = remaining.clamp(Duration::from_millis(1), Duration::from_millis(25));
                if let Some(reason) = self.wait_for_exit(wait)? {
                    report.reason = Some(reason);
                    if let ExitReason::Exited(status) = reason {
                        report.status = Some(status);
                    }
                    break;
                }
            }
            self.prepare_output()?;
            deadline.check()?;
            report.collect(self.paths().writable_session, policy, &deadline, consume)
        })();
        report.cleanup = self.stop();
        if report.status.is_none() {
            match process::wait_status(&self.process, 0) {
                Ok(Some(status)) => {
                    report.status = Some(status);
                    self.signals.finish(ExitReason::Exited(status));
                }
                Ok(None) => (),
                Err(err) => report.cleanup = crate::cleanup::finish(report.cleanup, Err(err)),
            }
        }
        report.reason = self.signals.reason.get().copied();
        report
    }

    fn prepare_output(&mut self) -> io::Result<()> {
        if self.monitor.is_none() {
            return Err(io::Error::other("Session output is no longer available"));
        }
        let tree = self.signals.tree.upgrade();
        self.release_jobs()?;
        self.finish_monitor()?;
        tree.map_or(Ok(()), |job| job.verify_export())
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
        let reason = self
            .signals
            .wait(&self.process, timeout_ms)?
            .ok_or(io::ErrorKind::TimedOut)?;
        self.prepare_output()?;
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

    /// Take the host controller for the dynamic CONNECT listener once.
    /// Dropping the controller denies new requests and revokes existing tunnels.
    ///
    /// # Errors
    /// Fails if the session stopped or the controller is absent or already taken.
    pub fn connect_proxy(&mut self) -> io::Result<crate::ConnectProxy> {
        if self.network_state()? == NetworkState::Stopped {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.broker
            .as_mut()
            .and_then(|broker| broker.proxy.take())
            .ok_or_else(|| io::ErrorKind::NotConnected.into())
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
        let Some(HostEndpoint::Datagram { channel, .. }) = self.host_endpoint(index)? else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        channel
            .take()
            .ok_or_else(|| io::ErrorKind::InvalidInput.into())
    }

    /// Take the protected socket paired with a host datagram channel.
    /// Packets are never forwarded between the two handles automatically.
    ///
    /// # Errors
    /// Fails for a stopped session, invalid index, missing peer or previously taken socket.
    pub fn host_udp(&mut self, index: usize) -> io::Result<ProtectedUdp> {
        let Some(HostEndpoint::Datagram { peer, .. }) = self.host_endpoint(index)? else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        peer.take()
            .ok_or_else(|| io::ErrorKind::InvalidInput.into())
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
            self.signals.finish(ExitReason::Stopped);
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
