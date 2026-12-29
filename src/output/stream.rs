use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub(crate) struct Deadline<'a> {
    pub(crate) end: Instant,
    pub(crate) cancel: &'a AtomicBool,
}

impl Deadline<'_> {
    pub(crate) fn check(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            // io::copy retries Interrupted indefinitely.
            return Err(io::Error::other("Output cancelled"));
        }
        if Instant::now() >= self.end {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }

    pub(super) fn stream(
        &self,
        file: &mut impl Read,
        size: u64,
        consume: impl FnOnce(&mut dyn Read) -> io::Result<()>,
    ) -> io::Result<()> {
        self.check()?;
        let mut reader = Reader {
            source: file.take(size),
            deadline: self,
        };
        consume(&mut reader)?;
        self.check()?;
        if reader.source.limit() != 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Incomplete output",
            ));
        }
        if file.read(&mut [0])? != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }
}

struct Reader<'a, R> {
    source: io::Take<R>,
    deadline: &'a Deadline<'a>,
}

impl<R: Read> Read for Reader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.deadline.check()?;
        let len = buf.len().min(64 * 1024);
        let n = self.source.read(&mut buf[..len])?;
        if n == 0 && len != 0 && self.source.limit() != 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(n)
    }
}
