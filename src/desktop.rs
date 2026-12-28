mod guard;

use crate::{
    check,
    files::acl::Descriptor,
    profile::{self, ProfileSid},
    token,
};
pub use guard::CancelPresentation;
pub(crate) use guard::Presentation;
use honeycomb_core::{EmergencyShortcut, PresentationResult, guard as protocol};
use std::io;
use std::os::windows::io::OwnedHandle;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, DESKTOP_CREATEMENU, DESKTOP_CREATEWINDOW, DESKTOP_READOBJECTS,
    DESKTOP_SWITCHDESKTOP, DESKTOP_WRITEOBJECTS, GetThreadDesktop, GetUserObjectInformationW,
    HDESK, SwitchDesktop, UOI_IO,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

/// Select where the client can create windows and receive input.
#[derive(Clone, Debug)]
pub enum DesktopMode {
    /// Block Win32k calls. GUI-dependent programs may fail to load.
    Headless,
    /// Use the caller's desktop. The client may read screen contents.
    Shared,
    /// Run GUI code on a private desktop that cannot be shown.
    Hidden,
    /// Allow presentation with a host-verified honeycomb-desktop executable.
    Guarded(PathBuf),
}

pub(crate) struct Desktop {
    pub(crate) name: Vec<u16>,
    handle: HDESK,
    guard_image: Option<PathBuf>,
}

// SAFETY: An owned desktop handle is process-wide. No host thread attaches to it.
unsafe impl Send for Desktop {}

fn active(handle: HDESK) -> io::Result<bool> {
    let mut value = 0i32;
    // SAFETY: UOI_IO writes one BOOL. The desktop handle is valid for this query.
    check(unsafe {
        GetUserObjectInformationW(
            handle,
            UOI_IO,
            (&raw mut value).cast(),
            crate::win32_size(size_of_val(&value))?,
            null_mut(),
        )
    })?;
    Ok(value != 0)
}

impl Desktop {
    pub(crate) fn create(sid: &ProfileSid, mode: &DesktopMode) -> io::Result<Option<Self>> {
        let guard_image = match mode {
            DesktopMode::Headless | DesktopMode::Shared => return Ok(None),
            DesktopMode::Hidden => None,
            DesktopMode::Guarded(image) => Some(image.clone()),
        };
        let name: Vec<_> = format!("Honeycomb-{:032x}", profile::new_id()?)
            .encode_utf16()
            .chain([0])
            .collect();
        let user = token::current_user_sid()?;
        let package = token::package_sid(sid)?;
        let access =
            DESKTOP_CREATEWINDOW | DESKTOP_CREATEMENU | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS;
        let descriptor = Descriptor::parse(&format!(
            "D:P(A;;GA;;;SY)(A;;GA;;;{user})(A;;0x{access:x};;;{package})(A;;RC;;;OW)S:(ML;;NW;;;LW)"
        ))?;
        let attributes = descriptor.attributes()?;
        // SAFETY: The unique name and security descriptor live through desktop creation.
        let handle = unsafe {
            CreateDesktopW(
                name.as_ptr(),
                null(),
                null(),
                0,
                access | DESKTOP_SWITCHDESKTOP,
                &raw const attributes,
            )
        };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(Self {
            name,
            handle,
            guard_image,
        }))
    }

    pub(crate) fn present(
        &self,
        client: &OwnedHandle,
        timeout_ms: u32,
        shortcut: Option<EmergencyShortcut>,
        presentation: &Presentation,
        cancel: Option<&CancelPresentation>,
    ) -> io::Result<PresentationResult> {
        let image = self
            .guard_image
            .as_deref()
            .ok_or(io::ErrorKind::Unsupported)?;
        let key = protocol::shortcut_code(shortcut)?;
        let event = presentation.begin()?;
        let cancel = cancel.unwrap_or(&event);
        if let Some(result) = guard::pending(client, &event, cancel)? {
            return Ok(result);
        }
        // SAFETY: The borrowed handle belongs to the calling thread.
        let original = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
        if original.is_null() || !active(original)? || active(self.handle)? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let guard =
            guard::Guard::start(image, &self.name, client, &event, cancel, timeout_ms, key)?;
        if !active(original)? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let result = guard.show();
        // Recover if the guard itself died while our desktop still has input.
        if active(self.handle)? {
            // SAFETY: The caller is still attached to its original desktop.
            check(unsafe { SwitchDesktop(original) })?;
        }
        result
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // SAFETY: Only CreateDesktopW returned this owned handle.
        unsafe { CloseDesktop(self.handle) };
    }
}
