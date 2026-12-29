mod interactive;

use std::fs;
use std::io;
use std::ptr::{null, null_mut};

use honeycomb_core::SandboxSession;
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_WINDOW_HANDLE, HWND};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, DESKTOP_CREATEWINDOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, PostMessageW, WM_NULL,
};
use windows_sys::core::w;

use crate::{DesktopMode, WindowsSandbox, check, process, profile};

struct Window(HWND);

impl Window {
    fn create() -> io::Result<Self> {
        // SAFETY: STATIC is a system class. The hidden window has no parent or user data.
        let handle = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                null(),
                0,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: The owning thread destroys its window exactly once.
        unsafe { DestroyWindow(self.0) };
    }
}

fn post(window: HWND) -> io::Result<()> {
    // SAFETY: WM_NULL carries no pointers. The host keeps its window alive through the probe.
    check(unsafe { PostMessageW(window, WM_NULL, 0, 0) })
}

fn create_desktop(id: u128) -> io::Result<()> {
    let name: Vec<_> = format!("Honeycomb-{id:032x}")
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: The name is terminated. The desktop uses the default device and security.
    let desktop = unsafe {
        CreateDesktopW(
            name.as_ptr(),
            null(),
            null(),
            0,
            DESKTOP_CREATEWINDOW,
            null(),
        )
    };
    if desktop.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The new desktop was never assigned to a thread.
    assert_ne!(unsafe { CloseDesktop(desktop) }, 0);
    Ok(())
}

#[test]
fn client_cannot_post_to_host_or_create_desktops() -> io::Result<()> {
    let window = Window::create()?;
    post(window.0)?;
    let id = profile::new_id()?;
    if process::probe::is_child() {
        let host = usize::from_le_bytes(
            fs::read("window")?
                .try_into()
                .map_err(|_| io::ErrorKind::InvalidData)?,
        );
        let error = post(host as HWND)
            .err()
            .ok_or_else(|| io::Error::other("Client posted to host window"))?;
        assert!(
            matches!(
                error.raw_os_error().map(i32::cast_unsigned),
                Some(ERROR_ACCESS_DENIED | ERROR_INVALID_WINDOW_HANDLE)
            ),
            "{error}"
        );
        let error = create_desktop(id)
            .err()
            .ok_or_else(|| io::Error::other("Client created a desktop"))?;
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        return fs::write("../data/checked", []);
    }

    create_desktop(id)?;
    let client = super::current_test()?;
    fs::write(
        client.session.paths().read_only_build.join("window"),
        (window.0 as usize).to_le_bytes(),
    )?;
    super::run_probe(client)?;
    post(window.0)
}

#[test]
fn background_policy_requires_win32k_lockdown() -> io::Result<()> {
    let mut ordinary = super::probe()?;
    ordinary.headless = true;
    assert!(matches!(
        ordinary.start(),
        Err(honeycomb_core::SandboxError::PolicyDenied(_))
    ));

    let sandbox = WindowsSandbox::new("tests", DesktopMode::Headless)?;
    let client = super::probe_in(&sandbox)?;
    assert!(client.session.desktop.is_none());
    assert!(client.headless);
    client.verify()
}

#[test]
fn cancelled_presentation_skips_guard_startup() -> io::Result<()> {
    let missing = std::env::current_exe()?.with_extension("missing");
    let sandbox = WindowsSandbox::new("tests", DesktopMode::Guarded(missing))?;
    let mut client = super::probe_in(&sandbox)?;
    let cancel = crate::CancelPresentation::new()?;
    cancel.cancel()?;
    assert!(
        !client
            .session
            .present_until(std::time::Duration::from_secs(1), &cancel)?
    );
    client.session.stop()
}

#[test]
fn client_uses_a_private_atom_table() -> io::Result<()> {
    use windows_sys::Win32::System::DataExchange::{
        GlobalAddAtomW, GlobalDeleteAtom, GlobalFindAtomW,
    };
    let child = process::probe::is_child();
    let id = if child {
        fs::read_to_string("atom")?
    } else {
        format!("{:032x}", profile::new_id()?)
    };
    let name: Vec<_> = format!("Honeycomb-{id}")
        .encode_utf16()
        .chain([0])
        .collect();
    if child {
        // SAFETY: The terminated string remains valid during lookup.
        assert_eq!(unsafe { GlobalFindAtomW(name.as_ptr()) }, 0);
        return fs::write("../data/checked", []);
    }
    let client = super::current_test()?;
    fs::write(client.session.paths().read_only_build.join("atom"), id)?;
    // SAFETY: The unique string is terminated and within the atom length limit.
    let atom = unsafe { GlobalAddAtomW(name.as_ptr()) };
    if atom == 0 {
        return Err(io::Error::last_os_error());
    }
    let result = super::run_probe(client);
    // SAFETY: Check visibility on the host and release the atom reference.
    unsafe {
        let control = GlobalFindAtomW(name.as_ptr());
        GlobalDeleteAtom(atom);
        assert_eq!(control, atom);
    }
    result
}

#[test]
fn presentation_requires_a_guard() -> io::Result<()> {
    let invalid = DesktopMode::Guarded("relative.exe".into());
    assert!(
        matches!(WindowsSandbox::new("tests", invalid), Err(e) if e.kind() == io::ErrorKind::InvalidInput)
    );

    let host = WindowsSandbox::new("tests", DesktopMode::Hidden)?;
    let mut client = super::probe_in(&host)?;
    let timeout = std::time::Duration::from_secs(1);
    assert!(
        matches!(client.session.present(timeout), Err(e) if e.kind() == io::ErrorKind::Unsupported)
    );
    client.session.stop()
}

fn private_window() -> io::Result<Window> {
    use windows_sys::Win32::System::StationsAndDesktops::{
        DESKTOP_HOOKCONTROL, DESKTOP_SWITCHDESKTOP, GetThreadDesktop, GetUserObjectInformationW,
        OpenDesktopW, UOI_NAME,
    };
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    let window = Window::create()?;
    let mut name = [0u16; 128];
    let mut size = 0;
    // SAFETY: The caller owns this thread and the buffer has 256 bytes.
    check(unsafe {
        GetUserObjectInformationW(
            GetThreadDesktop(GetCurrentThreadId()),
            UOI_NAME,
            name.as_mut_ptr().cast(),
            256,
            &raw mut size,
        )
    })?;
    let expected = fs::read("desktop")?;
    assert_eq!(size as usize, expected.len());
    assert_eq!(
        name.iter()
            .copied()
            .flat_map(u16::to_le_bytes)
            .take(size as usize)
            .collect::<Vec<_>>(),
        expected
    );
    for access in [DESKTOP_HOOKCONTROL, DESKTOP_SWITCHDESKTOP] {
        // SAFETY: UOI_NAME returned the terminated name of this desktop.
        let handle = unsafe { OpenDesktopW(name.as_ptr(), 0, 0, access) };
        assert!(handle.is_null());
        assert_eq!(
            io::Error::last_os_error().kind(),
            io::ErrorKind::PermissionDenied
        );
    }
    Ok(window)
}

fn private_client(sandbox: &WindowsSandbox) -> io::Result<super::SuspendedClient> {
    let client = sandbox
        .suspend(process::probe::stage)
        .map_err(io::Error::other)?;
    let name = &client
        .session
        .desktop
        .as_ref()
        .ok_or(io::ErrorKind::NotFound)?
        .name;
    fs::write(
        client.session.paths().read_only_build.join("desktop"),
        name.iter()
            .copied()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    )?;
    Ok(client)
}

#[test]
fn private_desktop_is_assigned_before_window_creation() -> io::Result<()> {
    if process::probe::is_child() {
        let _window = private_window()?;
        return fs::write("../data/checked", []);
    }
    let sandbox = WindowsSandbox::new("tests", DesktopMode::Hidden)?;
    super::run_probe(private_client(&sandbox)?)
}

#[test]
fn guarded_presentation_validates_options_before_switching() -> io::Result<()> {
    use crate::{CancelPresentation, EmergencyShortcut, PresentationOptions, PresentationResult};
    use std::time::Duration;

    let missing = std::env::current_exe()?.with_extension("missing");
    let sandbox = WindowsSandbox::new("tests", DesktopMode::Guarded(missing))?;
    let mut client = super::probe_in(&sandbox)?;
    let cancel = CancelPresentation::new()?;
    let mut options = PresentationOptions {
        shortcut: EmergencyShortcut::CtrlShift(12),
        timeout: None,
    };
    let session = &mut client.session;
    assert!(
        matches!(session.present_guarded(&options, &cancel), Err(e) if e.kind() == io::ErrorKind::InvalidInput)
    );
    options.shortcut = EmergencyShortcut::CtrlShift(9);
    options.timeout = Some(Duration::ZERO);
    assert!(
        matches!(session.present_guarded(&options, &cancel), Err(e) if e.kind() == io::ErrorKind::InvalidInput)
    );
    options.timeout = None;
    assert!(session.present_guarded(&options, &cancel).is_err());
    cancel.cancel()?;
    assert_eq!(
        session.present_guarded(&options, &cancel)?,
        PresentationResult::Dismissed
    );
    session.stop()
}
