use crate::process::{self, Command};
use honeycomb_core::{PresentationResult, guard as protocol};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use windows_sys::Win32::Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, TerminateProcess, WaitForMultipleObjects,
};

fn event() -> io::Result<OwnedHandle> {
    // SAFETY: An unnamed, non-inheritable manual-reset event. Only success transfers ownership.
    unsafe {
        let raw = CreateEventW(null(), 1, 0, null());
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(raw))
    }
}

fn signal(event: &OwnedHandle) -> io::Result<()> {
    // SAFETY: The event is live and was created with EVENT_MODIFY_STATE.
    crate::check(unsafe { SetEvent(event.as_raw_handle()) })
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
        Ok(Self(Arc::new(event()?)))
    }

    /// End the presentation without stopping the client.
    ///
    /// # Errors
    /// Fails if Windows cannot signal the event.
    pub fn cancel(&self) -> io::Result<()> {
        signal(&self.0)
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

fn handle(handle: &OwnedHandle) -> String {
    (handle.as_raw_handle() as usize).to_string()
}

pub(super) fn pending(
    client: &OwnedHandle,
    dismiss: &CancelPresentation,
    cancel: &CancelPresentation,
) -> io::Result<Option<PresentationResult>> {
    let handles = [
        client.as_raw_handle(),
        dismiss.0.as_raw_handle(),
        cancel.0.as_raw_handle(),
    ];
    let handles = if handles[1] == handles[2] {
        &handles[..2]
    } else {
        &handles[..]
    };
    Ok(wait(handles, 0)?.map(|h| {
        if h == handles[0] {
            PresentationResult::Exited
        } else {
            PresentationResult::Dismissed
        }
    }))
}

pub(super) struct Guard {
    child: OwnedHandle,
    commit: OwnedHandle,
    committed: bool,
}

impl Guard {
    pub(super) fn start(
        image: &Path,
        name: &[u16],
        client: &OwnedHandle,
        dismiss: &CancelPresentation,
        cancel: &CancelPresentation,
        timeout: u32,
        shortcut: u8,
    ) -> io::Result<Self> {
        let name = String::from_utf16(&name[..name.len() - 1]).map_err(io::Error::other)?;
        let ready = event()?;
        let commit = event()?;
        let child = Command::new(image)?
            .arguments(&[
                protocol::VERSION,
                &name,
                &std::process::id().to_string(),
                &handle(client),
                &handle(&dismiss.0),
                &handle(&cancel.0),
                &handle(&ready),
                &handle(&commit),
                &timeout.to_string(),
                &shortcut.to_string(),
            ])?
            .spawn_guard(image.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let guard = Self {
            child,
            commit,
            committed: false,
        };
        match wait(
            &[ready.as_raw_handle(), guard.child.as_raw_handle()],
            protocol::STARTUP_MS,
        )? {
            Some(h) if h == ready.as_raw_handle() => Ok(guard),
            None => Err(io::ErrorKind::TimedOut.into()),
            _ => match process::wait_status(&guard.child, 0)?.and_then(|status| status.code()) {
                Some(code) if code == i32::from(protocol::SHORTCUT_BUSY) => Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "Emergency shortcut in use",
                )),
                Some(code) if code == i32::from(protocol::UNSUPPORTED) => {
                    Err(io::ErrorKind::Unsupported.into())
                }
                _ => Err(io::Error::other("Desktop guard failed to start")),
            },
        }
    }

    pub(super) fn show(mut self) -> io::Result<PresentationResult> {
        signal(&self.commit)?;
        self.committed = true;
        let status = process::wait_status(&self.child, INFINITE)?.ok_or(io::ErrorKind::TimedOut)?;
        protocol::outcome(
            status
                .code()
                .ok_or(io::ErrorKind::InvalidData)?
                .cast_unsigned(),
        )
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // Only an uncommitted guard can still be importing our handle values.
        // SAFETY: The child has no permission to switch before the commit signal.
        if !self.committed && unsafe { TerminateProcess(self.child.as_raw_handle(), 1) } != 0 {
            let _ = process::exited(&self.child, process::STOP_TIMEOUT_MS);
        }
    }
}
