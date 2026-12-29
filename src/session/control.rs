use honeycomb_transport::UdpControl;
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::process::ExitStatus;
use std::sync::{Arc, OnceLock, Weak};
use tokio::sync::watch;
use windows_sys::Win32::System::Threading::TerminateProcess;

use crate::{check, desktop::Presentation, job, process};

/// Forwarding status, independent of the remote server's availability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkState {
    /// The policy has no routes.
    Offline,
    /// The broker can forward traffic.
    Online,
    /// Forwarding is suspended until all original routes are available.
    Paused,
    /// The process exited or the broker stopped.
    Stopped,
}

/// The first termination decision, or the native exit status for an independent exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExitReason {
    /// The process exited independently. Check the status for success.
    Exited(ExitStatus),
    /// The host requested termination.
    Stopped,
    /// The session exceeded a size or scan limit, or free space fell below the reserve.
    DiskLimit,
    /// The client exceeded a network rate limit.
    NetworkLimit,
    /// A protected UDP route disappeared or changed.
    RouteLost,
    /// The broker lost its connection to the transport helper.
    TransportLost,
    /// A runtime policy check failed.
    PolicyDenied,
    /// The broker or disk monitor could no longer enforce the policy.
    Infrastructure,
}

#[derive(Default)]
pub(crate) struct Signals {
    pub(super) tree: Weak<job::Client>,
    pub(super) reason: OnceLock<ExitReason>,
    pub(super) proxy: OnceLock<honeycomb_transport::ProxyControl>,
    pub(super) udp: OnceLock<UdpControl>,
    pub(super) online: OnceLock<watch::Receiver<bool>>,
    pub(super) presentation: Presentation,
}

impl Signals {
    pub(crate) fn stop_tree(&self) -> io::Result<()> {
        self.tree.upgrade().map_or(Ok(()), |tree| tree.stop_tree())
    }

    pub(crate) fn terminate(&self, process: &OwnedHandle) -> io::Result<()> {
        if let Some(tree) = self.tree.upgrade() {
            return tree.terminate();
        }
        // SAFETY: The handle targets only this session's client.
        let result = check(unsafe { TerminateProcess(process.as_raw_handle(), 1) });
        if result.is_err() && process::exited(process, 0)? {
            return Ok(());
        }
        result
    }

    pub(crate) fn finish(&self, reason: ExitReason) -> ExitReason {
        self.revoke_network();
        *self.reason.get_or_init(|| {
            // A host operation can fail before the broker observes the closed socket.
            self.udp
                .get()
                .and_then(UdpControl::failure)
                .as_ref()
                .map_or(reason, super::broker::failure)
        })
    }

    pub(super) fn revoke_network(&self) {
        if let Some(proxy) = self.proxy.get() {
            proxy.close();
        }
        if let Some(udp) = self.udp.get() {
            udp.revoke();
        }
    }

    pub(super) fn network(&self, process: &OwnedHandle) -> io::Result<NetworkState> {
        if process::exited(process, 0)? {
            self.revoke_network();
            return Ok(NetworkState::Stopped);
        }
        if self.udp.get().is_some_and(|udp| !udp.is_open()) {
            return Ok(NetworkState::Stopped);
        }
        let Some(online) = self.online.get() else {
            return Ok(NetworkState::Offline);
        };
        Ok(if online.has_changed().is_err() {
            NetworkState::Stopped
        } else if *online.borrow() {
            NetworkState::Online
        } else {
            NetworkState::Paused
        })
    }

    pub(super) fn wait(
        &self,
        process: &OwnedHandle,
        timeout_ms: u32,
    ) -> io::Result<Option<ExitReason>> {
        Ok(process::wait_status(process, timeout_ms)?
            .map(|status| self.finish(ExitReason::Exited(status))))
    }
}

/// A control handle never owns the job or the workspace.
#[derive(Clone)]
pub struct SessionControl {
    pub(super) process: Arc<OwnedHandle>,
    pub(super) signals: Arc<Signals>,
}

impl SessionControl {
    /// Read the same forwarding state as the owning session.
    ///
    /// # Errors
    /// Fails if the process cannot be queried.
    pub fn network_state(&self) -> io::Result<NetworkState> {
        self.signals.network(&self.process)
    }

    /// Returns None while the process is running. Cleanup belongs to the session.
    ///
    /// # Errors
    /// Fails if the exit status cannot be queried.
    pub fn exit_reason(&self) -> io::Result<Option<ExitReason>> {
        self.signals.wait(&self.process, 0)
    }

    /// Cancel only the current presentation. Returns false if none is in progress.
    ///
    /// # Errors
    /// Fails if the return event cannot be signalled.
    pub fn dismiss(&self) -> io::Result<bool> {
        self.signals.presentation.dismiss()
    }

    /// Request termination without waiting. The owner still calls `try_wait` or `stop`.
    ///
    /// # Errors
    /// Fails if Windows cannot query or stop the process.
    pub fn request_stop(&self) -> io::Result<()> {
        if self.exit_reason()?.is_some() {
            return self
                .signals
                .tree
                .upgrade()
                .map_or(Ok(()), |tree| tree.terminate());
        }
        self.signals.finish(ExitReason::Stopped);
        self.signals.terminate(&self.process)
    }
}
