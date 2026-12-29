use std::io;
use std::net::SocketAddr;
use std::sync::OnceLock;
use std::task::{Context, Poll, ready};

use tokio::io::ReadBuf;
use tokio::net::UdpSocket;
use tokio::sync::{Mutex, watch};

use super::{RateLimitExceeded, budget::Budget, datagram, network};

/// A session-bound UDP socket connected to one host-selected destination.
/// Reads and writes may run concurrently. Each direction serializes its callers.
pub struct ProtectedUdp {
    control: UdpControl,
    index: usize,
    target: SocketAddr,
    budget: Budget,
    send: Mutex<()>,
    receive: Mutex<Box<[u8]>>,
}

enum State {
    Open(Vec<OnceLock<UdpSocket>>),
    Revoked,
    Failed(Failure),
}

enum Failure {
    Limit,
    Route,
    Denied,
    Infrastructure,
}

impl State {
    fn failure(&self) -> Option<io::Error> {
        let Self::Failed(cause) = self else {
            return None;
        };
        Some(match cause {
            Failure::Limit => io::Error::other(RateLimitExceeded),
            Failure::Route => io::ErrorKind::NetworkDown.into(),
            Failure::Denied => io::ErrorKind::PermissionDenied.into(),
            Failure::Infrastructure => io::Error::other("Route verification failed"),
        })
    }
}

/// Closes every host UDP socket in a session, including during startup.
#[derive(Clone)]
pub struct UdpControl(watch::Sender<State>);

impl UdpControl {
    pub(super) fn new(count: usize) -> Self {
        let sockets = (0..count).map(|_| OnceLock::new()).collect();
        Self(watch::channel(State::Open(sockets)).0)
    }

    /// Revoke all peers synchronously. Pending operations wake with `BrokenPipe`.
    pub fn revoke(&self) {
        self.close(State::Revoked);
    }

    #[must_use]
    pub fn is_open(&self) -> bool {
        matches!(*self.0.borrow(), State::Open(_))
    }

    /// The first failure survives shutdown, even before the broker wakes.
    #[must_use]
    pub fn failure(&self) -> Option<io::Error> {
        self.0.borrow().failure()
    }

    pub(super) fn fail_route(&self, error: &io::Error) {
        let cause = if network::unavailable(error) {
            Failure::Route
        } else if error.kind() == io::ErrorKind::PermissionDenied {
            Failure::Denied
        } else {
            Failure::Infrastructure
        };
        self.close(State::Failed(cause));
    }

    fn close(&self, reason: State) {
        self.0.send_if_modified(|state| {
            if !matches!(state, State::Open(_)) {
                return false;
            }
            *state = reason;
            true
        });
    }

    pub(super) fn register(
        &self,
        index: usize,
        socket: UdpSocket,
        target: SocketAddr,
        budget: Budget,
    ) -> io::Result<ProtectedUdp> {
        let State::Open(sockets) = &*self.0.borrow() else {
            return Err(io::ErrorKind::BrokenPipe.into());
        };
        sockets
            .get(index)
            .ok_or(io::ErrorKind::InvalidInput)?
            .set(socket)
            .map_err(|_| io::ErrorKind::AlreadyExists)?;
        Ok(ProtectedUdp {
            control: self.clone(),
            index,
            target,
            budget,
            send: Mutex::new(()),
            receive: Mutex::new(vec![0; u16::MAX as usize].into_boxed_slice()),
        })
    }

    pub(super) async fn failed(&self) -> io::Error {
        let mut state = self.0.subscribe();
        let result = state.wait_for(|s| matches!(s, State::Failed(_))).await;
        result
            .as_deref()
            .ok()
            .and_then(State::failure)
            .unwrap_or_else(|| io::ErrorKind::BrokenPipe.into())
    }
}

impl ProtectedUdp {
    /// Send a single packet to the configured peer. Cancelling a pending send
    /// leaves no queued datagram.
    ///
    /// # Errors
    /// Rejects oversized packets, a revoked socket, exhausted quotas or socket errors.
    pub async fn send(&self, packet: &[u8]) -> io::Result<()> {
        let max = if self.target.is_ipv4() {
            datagram::MAX_V4
        } else {
            datagram::MAX_V6
        };
        if packet.len() > max {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut charged = false;
        self.access(&self.send, |socket, cx, ()| {
            if !charged {
                ready!(socket.poll_send_ready(cx))?;
                self.budget.charge(packet.len(), false)?;
                charged = true;
            }
            if ready!(socket.poll_send(cx, packet))? != packet.len() {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            Poll::Ready(Ok(()))
        })
        .await
    }

    /// Receive one complete datagram. An empty packet returns zero.
    ///
    /// # Errors
    /// An undersized buffer discards the packet and returns `InvalidInput`.
    /// Also fails on revocation, exhausted quotas or socket errors.
    pub async fn recv(&self, buffer: &mut [u8]) -> io::Result<usize> {
        self.access(&self.receive, |socket, cx, scratch| {
            let mut packet = ReadBuf::new(scratch);
            let source = ready!(socket.poll_recv_from(cx, &mut packet))?;
            if source != self.target {
                return Poll::Ready(Err(io::ErrorKind::PermissionDenied.into()));
            }
            let bytes = packet.filled();
            self.budget.charge(bytes.len(), false)?;
            buffer
                .get_mut(..bytes.len())
                .ok_or(io::ErrorKind::InvalidInput)?
                .copy_from_slice(bytes);
            Poll::Ready(Ok(bytes.len()))
        })
        .await
    }

    // Borrow only for one nonblocking poll. Revocation closes the socket even
    // when the application retains this endpoint or stops polling its futures.
    async fn access<T, D>(
        &self,
        direction: &Mutex<D>,
        mut poll: impl FnMut(&UdpSocket, &mut Context<'_>, &mut D) -> Poll<io::Result<T>>,
    ) -> io::Result<T> {
        let mut revoked = self.control.0.subscribe();
        if !matches!(*revoked.borrow(), State::Open(_)) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let operation = async {
            let mut guard = direction.lock().await;
            std::future::poll_fn(|cx| {
                let state = self.control.0.borrow();
                let State::Open(sockets) = &*state else {
                    return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
                };
                let socket = sockets[self.index].get().ok_or(io::ErrorKind::BrokenPipe)?;
                poll(socket, cx, &mut guard)
            })
            .await
        };
        let result = tokio::select! {
            biased;
            result = operation => result,
            _ = revoked.changed() => Err(io::ErrorKind::BrokenPipe.into()),
        };
        if let Err(error) = &result {
            if matches!(error.get_ref(), Some(e) if e.is::<RateLimitExceeded>()) {
                self.control.close(State::Failed(Failure::Limit));
            } else if network::unavailable(error) || error.kind() == io::ErrorKind::PermissionDenied
            {
                self.control.fail_route(error);
            }
        }
        result
    }
}

#[cfg(test)]
#[path = "../tests/unit/protected_udp.rs"]
mod tests;
