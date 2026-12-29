use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use honeycomb_core::ConnectProxyPolicy;
use tokio::sync::{Notify, watch};
use tokio::time::{Instant, timeout_at};

#[cfg(windows)]
use super::egress::Egress;
use super::rules;

/// Host approval queue for one CONNECT listener. Dropping it revokes all access.
pub struct ConnectProxy {
    control: ProxyControl,
}

/// A group of clients waiting for the same host and port.
/// Dropping the request denies the group.
#[must_use]
pub struct ConnectRequest {
    control: ProxyControl,
    authority: Arc<str>,
}

/// Broker handle for closing the proxy at session shutdown.
#[derive(Clone)]
pub struct ProxyControl(Arc<Shared>);

struct Shared {
    policy: ConnectProxyPolicy,
    ready: Notify,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    closed: bool,
    grants: HashMap<String, Grant>,
    pending: Vec<Pending>,
}

impl State {
    fn granted(
        &self,
        authority: &str,
        request: Option<&Arc<str>>,
        target: SocketAddr,
    ) -> io::Result<bool> {
        // A timeout or cancellation can leave a new request with the same spelling.
        if let Some(id) = request
            && !self.pending.iter().any(|p| Arc::ptr_eq(&p.authority, id))
        {
            return Err(io::ErrorKind::NotFound.into());
        }
        match self.grants.get(authority) {
            None => Ok(false),
            Some(grant) if grant.permit.target == target => Ok(true),
            Some(_) => Err(io::ErrorKind::AlreadyExists.into()),
        }
    }

    fn remove(&mut self, authority: &str) -> Option<Pending> {
        let index = self
            .pending
            .iter()
            .position(|p| p.authority.as_ref() == authority)?;
        Some(self.pending.remove(index))
    }
}

struct Pending {
    authority: Arc<str>,
    deadline: Instant,
    delivered: bool,
    decision: watch::Sender<Option<Permit>>,
}

impl Pending {
    fn join(&self) -> Option<(Instant, watch::Receiver<Option<Permit>>)> {
        let client = self.decision.subscribe();
        // The last waiter may have gone away since the queue was pruned.
        (self.decision.receiver_count() > 1).then_some((self.deadline, client))
    }
}

struct Grant {
    permit: Permit,
    // Removing the grant closes the channel for every tunnel, including late subscribers.
    _lifetime: watch::Sender<()>,
}

#[derive(Clone)]
pub(super) struct Permit {
    target: SocketAddr,
    #[cfg(windows)]
    path: Egress,
    lifetime: watch::Receiver<()>,
}

impl Permit {
    pub(super) const fn target(&self) -> SocketAddr {
        self.target
    }

    #[cfg(windows)]
    pub(super) const fn path(&self) -> Egress {
        self.path
    }

    pub(super) async fn revoked(&self) {
        let _ = self.lifetime.clone().changed().await;
    }
}

pub(super) fn pair(policy: ConnectProxyPolicy) -> io::Result<(ConnectProxy, ProxyControl)> {
    policy.validate()?;
    let control = ProxyControl(Arc::new(Shared {
        policy,
        ready: Notify::new(),
        state: Mutex::default(),
    }));
    Ok((
        ConnectProxy {
            control: control.clone(),
        },
        control,
    ))
}

impl ProxyControl {
    /// Deny waiting clients, revoke active tunnels and stop accepting approvals.
    pub fn close(&self) {
        {
            let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.closed = true;
            state.grants.clear();
            state.pending.clear();
        }
        self.0.ready.notify_one();
    }

    fn state(&self) -> io::Result<MutexGuard<'_, State>> {
        let mut state = self.0.state.lock().map_err(|_| io::ErrorKind::BrokenPipe)?;
        if state.closed {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let now = Instant::now();
        state
            .pending
            .retain(|p| p.deadline > now && !p.decision.is_closed());
        Ok(state)
    }

    pub(super) async fn authorize(&self, authority: &str) -> Option<Permit> {
        let (deadline, mut decision) = {
            let mut state = self.state().ok()?;
            if let Some(grant) = state.grants.get(authority) {
                return Some(grant.permit.clone());
            }
            // One receiver per client. Cancellation releases its slot without a background task.
            let waiting: usize = state
                .pending
                .iter()
                .map(|p| p.decision.receiver_count())
                .sum();
            if waiting >= self.0.policy.max_pending {
                return None;
            }
            if let Some(group) = state
                .pending
                .iter()
                .find(|p| p.authority.as_ref() == authority)
                .and_then(Pending::join)
            {
                group
            } else {
                state.remove(authority);
                let deadline = Instant::now() + self.0.policy.decision_timeout;
                let (decision, receiver) = watch::channel(None);
                state.pending.push(Pending {
                    authority: Arc::from(authority),
                    deadline,
                    delivered: false,
                    decision,
                });
                drop(state);
                self.0.ready.notify_one();
                (deadline, receiver)
            }
        };
        timeout_at(deadline, decision.changed()).await.ok()?.ok()?;
        let permit = decision.borrow().clone()?;
        permit.lifetime.has_changed().ok()?;
        Some(permit)
    }

    fn approve(
        &self,
        authority: &str,
        request: Option<&Arc<str>>,
        target: SocketAddr,
    ) -> io::Result<()> {
        if !rules::valid_proxy_target(authority, target) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        #[cfg(windows)]
        let path = {
            if self.state()?.granted(authority, request, target)? {
                return Ok(());
            }
            Egress::resolve(target.ip(), honeycomb_core::RouteScope::Public)?
        };

        let mut state = self.state()?;
        if state.granted(authority, request, target)? {
            return Ok(());
        }
        if state.grants.len() == self.0.policy.max_grants {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let (sender, lifetime) = watch::channel(());
        let permit = Permit {
            target,
            #[cfg(windows)]
            path,
            lifetime,
        };
        if let Some(pending) = state.remove(authority)
            && pending.decision.send(Some(permit.clone())).is_err()
            && request.is_some()
        {
            return Err(io::ErrorKind::NotFound.into());
        }
        state.grants.insert(
            authority.to_owned(),
            Grant {
                permit,
                _lifetime: sender,
            },
        );
        Ok(())
    }
}

impl ConnectProxy {
    /// Wait for the next undecided authority. Returns `None` when the session closes.
    pub async fn next_request(&mut self) -> Option<ConnectRequest> {
        loop {
            if let Some(pending) = self
                .control
                .state()
                .ok()?
                .pending
                .iter_mut()
                .find(|p| !p.delivered)
            {
                pending.delivered = true;
                return Some(ConnectRequest {
                    control: self.control.clone(),
                    authority: pending.authority.clone(),
                });
            }
            self.control.0.ready.notified().await;
        }
    }

    /// Pin an exact host:port to a public address and release any waiting clients.
    /// Repeating the same grant is harmless. Revoke before changing its address.
    ///
    /// # Errors
    /// Rejects invalid targets, unavailable routes, conflicting grants, a full table or a closed session.
    pub fn grant(&self, authority: &str, target: SocketAddr) -> io::Result<()> {
        let name = rules::normalize_authority(authority).ok_or(io::ErrorKind::InvalidInput)?;
        self.control.approve(&name, None, target)
    }

    /// Cancel pending requests and revoke all tunnels for this host:port.
    /// Returns whether a pending request or grant existed.
    ///
    /// # Errors
    /// Fails for an invalid authority or closed session.
    pub fn revoke(&self, authority: &str) -> io::Result<bool> {
        let name = rules::normalize_authority(authority).ok_or(io::ErrorKind::InvalidInput)?;
        let mut state = self.control.state()?;
        Ok(state.remove(&name).is_some() || state.grants.remove(&name).is_some())
    }

    /// Cancel all pending requests and revoke all grants. New requests are still accepted.
    ///
    /// # Errors
    /// Fails after session shutdown.
    pub fn revoke_all(&self) -> io::Result<()> {
        let mut state = self.control.state()?;
        state.pending.clear();
        state.grants.clear();
        Ok(())
    }
}

impl Drop for ConnectProxy {
    fn drop(&mut self) {
        self.control.close();
    }
}

impl ConnectRequest {
    /// Normalized ASCII host and port requested by the client.
    #[must_use]
    pub fn authority(&self) -> &str {
        &self.authority
    }

    /// Approve this group and future connections to the same authority until revocation.
    ///
    /// # Errors
    /// Fails for an expired or cancelled request, invalid target, unavailable route,
    /// full grant table or closed session. A failed approval denies the group.
    pub fn allow(self, target: SocketAddr) -> io::Result<()> {
        self.control
            .approve(&self.authority, Some(&self.authority), target)
    }

    /// Deny this group without blocking future requests.
    ///
    /// # Errors
    /// Fails if the request has expired or been cancelled, or the session has closed.
    pub fn deny(self) -> io::Result<()> {
        self.reject()
    }

    fn reject(&self) -> io::Result<()> {
        let mut state = self.control.state()?;
        let index = state
            .pending
            .iter()
            .position(|p| Arc::ptr_eq(&p.authority, &self.authority))
            .ok_or(io::ErrorKind::NotFound)?;
        state.pending.remove(index);
        Ok(())
    }
}

impl Drop for ConnectRequest {
    fn drop(&mut self) {
        let _ = self.reject();
    }
}

#[cfg(test)]
#[path = "../tests/unit/proxy.rs"]
mod tests;
