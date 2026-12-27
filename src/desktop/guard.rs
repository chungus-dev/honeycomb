use crate::process::{self, Command};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, SetEvent, TerminateProcess, WaitForMultipleObjects,
};

fn event(name: Option<&str>) -> io::Result<OwnedHandle> {
    let wide = name.map(|n| n.encode_utf16().chain([0]).collect::<Vec<_>>());
    let name = wide.as_ref().map_or(null(), Vec::as_ptr);
    // SAFETY: The optional name is terminated. No handle is inherited.
    unsafe {
        let handle = CreateEventW(null(), 1, 0, name);
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let exists = !name.is_null() && GetLastError() == ERROR_ALREADY_EXISTS;
        let handle = OwnedHandle::from_raw_handle(handle);
        if exists {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        Ok(handle)
    }
}

/// One-shot cancellation shared with the host's UI or safety thread.
#[derive(Clone)]
pub struct CancelPresentation(Arc<OwnedHandle>);

impl CancelPresentation {
    /// Create an unsignalled event for one presentation.
    ///
    /// # Errors
    /// Fails if Windows cannot allocate an event.
    pub fn new() -> io::Result<Self> {
        Ok(Self(Arc::new(event(None)?)))
    }

    /// End the presentation without stopping the client.
    ///
    /// # Errors
    /// Fails if Windows cannot signal the event.
    pub fn cancel(&self) -> io::Result<()> {
        // SAFETY: The event is owned by this cancellation handle.
        crate::check(unsafe { SetEvent(self.0.as_raw_handle()) })
    }
}

#[derive(Default)]
pub(crate) struct Presentation(Mutex<Weak<OwnedHandle>>);

impl Presentation {
    fn current(&self) -> io::Result<MutexGuard<'_, Weak<OwnedHandle>>> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("Desktop state unavailable"))
    }

    pub(super) fn begin(&self) -> io::Result<CancelPresentation> {
        let event = CancelPresentation::new()?;
        *self.current()? = Arc::downgrade(&event.0);
        Ok(event)
    }

    pub(crate) fn dismiss(&self) -> io::Result<bool> {
        let Some(event) = self.current()?.upgrade() else {
            return Ok(false);
        };
        CancelPresentation(event).cancel()?;
        Ok(true)
    }
}

fn wait(handles: &[HANDLE], timeout: u32) -> io::Result<Option<HANDLE>> {
    // SAFETY: Callers retain each distinct handle until the wait completes.
    match unsafe {
        WaitForMultipleObjects(
            crate::win32_size(handles.len())?,
            handles.as_ptr(),
            0,
            timeout,
        )
    } {
        WAIT_FAILED => Err(io::Error::last_os_error()),
        WAIT_TIMEOUT => Ok(None),
        value => handles
            .get((value - WAIT_OBJECT_0) as usize)
            .copied()
            .map(Some)
            .ok_or_else(|| io::Error::other("Unexpected wait result")),
    }
}

pub(super) struct Guard {
    child: OwnedHandle,
    pub(super) armed: bool,
}

impl Guard {
    pub(super) fn start(image: &Path, name: &[u16], timeout: u32) -> io::Result<Self> {
        let name = String::from_utf16(&name[..name.len() - 1]).map_err(io::Error::other)?;
        let signal = event(Some(&format!(r"Local\{name}")))?;
        let deadline = timeout.saturating_add(1000).min(u32::MAX - 1);
        let guard = Self {
            armed: false,
            child: Command::new(image)?
                .arguments(&[
                    &name,
                    &std::process::id().to_string(),
                    &deadline.to_string(),
                ])?
                .spawn_guard(image.parent().ok_or(io::ErrorKind::InvalidInput)?)?,
        };
        match wait(
            &[guard.child.as_raw_handle(), signal.as_raw_handle()],
            process::STOP_TIMEOUT_MS,
        )? {
            Some(handle) if handle == signal.as_raw_handle() => Ok(guard),
            None => Err(io::ErrorKind::TimedOut.into()),
            _ => Err(io::Error::other("Desktop guard failed to start")),
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // Leave the fallback running if restoring the original desktop failed.
        // SAFETY: Only our own guard is terminated and the handle remains live.
        if !self.armed && unsafe { TerminateProcess(self.child.as_raw_handle(), 0) } != 0 {
            let _ = process::exited(&self.child, process::STOP_TIMEOUT_MS);
        }
    }
}

pub(super) fn wait_for(
    client: &OwnedHandle,
    event: &CancelPresentation,
    cancel: Option<&CancelPresentation>,
    guard: Option<&Guard>,
    timeout: u32,
) -> io::Result<Option<bool>> {
    let client = client.as_raw_handle();
    let event = event.0.as_raw_handle();
    let cancel = cancel.map(|c| c.0.as_raw_handle());
    let guard = guard.map(|g| g.child.as_raw_handle());
    let handles: &[HANDLE] = match (cancel, guard) {
        (None, None) => &[client, event],
        (Some(c), None) => &[client, event, c],
        (None, Some(g)) => &[client, event, g],
        (Some(c), Some(g)) => &[client, event, c, g],
    };
    match wait(handles, timeout)? {
        None => Ok(None),
        Some(handle) if Some(handle) == guard => Err(io::Error::other("Desktop guard exited")),
        Some(handle) => Ok(Some(handle == client)),
    }
}
