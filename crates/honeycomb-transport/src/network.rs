use std::io;
use tokio::sync::watch;

use super::budget::Budget;

#[derive(Clone)]
pub(super) struct Network {
    pub(super) budget: Budget,
    online: watch::Sender<bool>,
}

impl Network {
    #[cfg(test)]
    pub(super) fn new() -> Self {
        Self::with_budget(Budget::new(crate::NetworkLimits::default(), false))
    }

    pub(super) fn with_budget(budget: Budget) -> Self {
        Self {
            budget,
            online: watch::Sender::new(true),
        }
    }

    pub(super) fn subscribe(&self) -> watch::Receiver<bool> {
        self.online.subscribe()
    }

    pub(super) fn online(&self) -> bool {
        *self.online.borrow()
    }

    fn set_online(&self, online: bool) {
        self.online.send_if_modified(|current| {
            let changed = *current != online;
            *current = online;
            changed
        });
    }

    // Only the broker can reopen the session, after checking every original route.
    pub(super) fn refresh(&self, checks: impl Iterator<Item = io::Result<()>>) -> io::Result<()> {
        let mut online = true;
        for check in checks {
            if let Err(error) = check {
                self.set_online(false);
                if !unavailable(&error) {
                    return Err(error);
                }
                online = false;
            }
        }
        self.set_online(online);
        Ok(())
    }

    pub(super) fn socket<T>(&self, result: io::Result<T>) -> io::Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(error) if unavailable(&error) || interrupted(&error) => {
                self.set_online(false);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub(super) async fn wait_online(&self) {
        let mut state = self.online.subscribe();
        let _ = state.wait_for(|online| *online).await;
    }

    pub(super) async fn while_online<T>(&self, operation: impl Future<Output = T>) -> Option<T> {
        let mut state = self.online.subscribe();
        if !*state.borrow() {
            return None;
        }
        tokio::select! {
            biased;
            _ = state.changed() => None,
            result = operation => Some(result),
        }
    }
}

fn interrupted(error: &io::Error) -> bool {
    #[cfg(windows)]
    if error.raw_os_error() == Some(windows_sys::Win32::Networking::WinSock::WSAENETRESET) {
        return true;
    }
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::TimedOut
    )
}

pub(super) fn unavailable(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Networking::WinSock::{
            WSAEADDRNOTAVAIL, WSAEHOSTDOWN, WSAEHOSTUNREACH, WSAENETDOWN, WSAENETUNREACH,
        };
        if matches!(
            error.raw_os_error(),
            Some(WSAEADDRNOTAVAIL | WSAEHOSTDOWN | WSAEHOSTUNREACH | WSAENETDOWN | WSAENETUNREACH)
        ) {
            return true;
        }
    }
    matches!(
        error.kind(),
        io::ErrorKind::NetworkDown
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::HostUnreachable
            | io::ErrorKind::AddrNotAvailable
    )
}

// A paused TCP write may already have sent a prefix. Resume the same future.
pub(super) async fn transfer<T>(
    network: Option<&Network>,
    operation: impl Future<Output = T>,
) -> T {
    let Some(network) = network else {
        return operation.await;
    };
    tokio::pin!(operation);
    loop {
        if let Some(result) = network.while_online(&mut operation).await {
            return result;
        }
        network.wait_online().await;
    }
}

#[cfg(test)]
#[path = "../tests/unit/network.rs"]
mod tests;
