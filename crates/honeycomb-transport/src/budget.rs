use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

/// Both directions and all routes share one second of burst credit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetworkLimits {
    /// Stream openings per second.
    pub opens_per_second: u32,
    /// Transport frames per second.
    pub frames_per_second: u32,
    /// Payload bytes per second across both directions.
    pub bytes_per_second: u32,
}

impl Default for NetworkLimits {
    fn default() -> Self {
        Self {
            opens_per_second: 32,
            frames_per_second: 16_384,
            bytes_per_second: 64 * 1024 * 1024,
        }
    }
}

impl NetworkLimits {
    /// Check the rates before configuring the sandbox.
    ///
    /// # Errors
    /// Rates must be positive and the byte budget must fit a full datagram.
    pub fn validate(self) -> io::Result<()> {
        if self.opens_per_second == 0
            || self.frames_per_second == 0
            || self.bytes_per_second < 64 * 1024
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct RateLimitExceeded;

impl std::fmt::Display for RateLimitExceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Session rate limit exceeded")
    }
}

impl std::error::Error for RateLimitExceeded {}

struct Bucket {
    capacity: u64,
    credit: u64,
    last: Instant,
}

impl Bucket {
    const SCALE: u64 = 1_000_000_000;

    fn new(rate: u32) -> Self {
        let capacity = u64::from(rate);
        Self {
            capacity,
            credit: capacity * Self::SCALE,
            last: Instant::now(),
        }
    }

    fn delay(&mut self, units: u64, now: Instant) -> Duration {
        let elapsed = now.saturating_duration_since(self.last);
        let nanos = if elapsed.as_secs() > 0 {
            Self::SCALE
        } else {
            u64::from(elapsed.subsec_nanos())
        };
        self.last = self.last.max(now);
        self.credit = (self.credit + nanos * self.capacity).min(self.capacity * Self::SCALE);
        let missing = (units * Self::SCALE).saturating_sub(self.credit);
        Duration::from_nanos(missing.div_ceil(self.capacity))
    }

    fn debit(&mut self, units: u64) {
        self.credit -= units * Self::SCALE;
    }
}

struct Limits {
    opens: Bucket,
    frames: Bucket,
    bytes: Bucket,
}

#[derive(Clone)]
pub(super) struct Budget {
    limits: Arc<Mutex<Limits>>,
    pace: bool,
}

impl Budget {
    pub(super) fn new(rates: NetworkLimits, pace: bool) -> Self {
        Self {
            limits: Arc::new(Mutex::new(Limits {
                opens: Bucket::new(rates.opens_per_second),
                frames: Bucket::new(rates.frames_per_second),
                bytes: Bucket::new(rates.bytes_per_second),
            })),
            pace,
        }
    }

    fn reserve(&self, length: usize, opening: bool) -> io::Result<Duration> {
        let size = u16::try_from(length).map_err(|_| io::ErrorKind::InvalidData)?;
        let bytes = u64::from(size);
        let mut state = self
            .limits
            .lock()
            .map_err(|_| io::Error::other("Quota state unavailable"))?;
        let now = Instant::now();
        let opens = u64::from(opening);
        let delay = state
            .opens
            .delay(opens, now)
            .max(state.frames.delay(1, now))
            .max(state.bytes.delay(bytes, now));
        if delay.is_zero() {
            state.opens.debit(opens);
            state.frames.debit(1);
            state.bytes.debit(bytes);
        }
        Ok(delay)
    }

    pub(super) fn charge(&self, length: usize, opening: bool) -> io::Result<()> {
        if self.reserve(length, opening)?.is_zero() {
            Ok(())
        } else {
            Err(io::Error::other(RateLimitExceeded))
        }
    }

    pub(super) async fn stream(&self, length: usize) -> io::Result<()> {
        if !self.pace {
            return self.charge(length, false);
        }
        loop {
            let delay = self.reserve(length, false)?;
            if delay.is_zero() {
                return Ok(());
            }
            tokio::time::sleep(delay).await;
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/budget.rs"]
mod tests;
