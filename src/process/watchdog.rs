use std::io;
#[cfg(windows)]
use std::os::windows::io::OwnedHandle;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

pub(crate) const GRACE: Duration = Duration::from_secs(5);

pub(crate) struct Watchdog {
    pulse: SyncSender<Instant>,
    worker: thread::JoinHandle<io::Result<()>>,
}

impl Watchdog {
    #[cfg(windows)]
    pub(crate) fn start(
        client: OwnedHandle,
        helper: OwnedHandle,
        deadline: Instant,
        expired: impl FnOnce() + Send + 'static,
    ) -> io::Result<Self> {
        Self::spawn((client, helper), deadline, expired)
    }

    fn spawn(
        jobs: impl Send + 'static,
        deadline: Instant,
        expired: impl FnOnce() + Send + 'static,
    ) -> io::Result<Self> {
        let (pulse, rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("Honeycomb watchdog".into())
            .spawn(move || {
                // Only this thread holds the jobs. A stalled runtime cannot delay their release.
                let _jobs = jobs;
                let result = monitor(&rx, deadline);
                if result.is_err() {
                    expired();
                }
                result
            })?;
        Ok(Self { pulse, worker })
    }

    pub(crate) fn verified(&self) -> io::Result<()> {
        match self.pulse.try_send(Instant::now()) {
            Ok(()) | Err(TrySendError::Full(_)) => Ok(()),
            Err(TrySendError::Disconnected(_)) => Err(expired()),
        }
    }

    pub(crate) fn finish(self) -> io::Result<()> {
        drop(self.pulse);
        self.worker
            .join()
            .map_err(|_| io::Error::other("Watchdog panicked"))?
    }
}

fn monitor(rx: &mpsc::Receiver<Instant>, mut deadline: Instant) -> io::Result<()> {
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(at) if at < deadline => deadline = at + GRACE,
            Err(RecvTimeoutError::Disconnected) if Instant::now() < deadline => return Ok(()),
            _ => return Err(expired()),
        }
    }
}

fn expired() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "Transport watchdog expired")
}

#[cfg(test)]
#[path = "../../tests/unit/process/watchdog.rs"]
mod tests;
