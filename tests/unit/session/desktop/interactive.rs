use std::io;
use std::ptr::null_mut;
use std::time::Duration;

use super::super::{probe_in, tree};
use super::Window;
use crate::{
    CancelPresentation, DesktopMode, EmergencyShortcut, PresentationOptions, PresentationResult,
    ProcessPolicy, WindowsSandbox, WindowsSession, check, process,
};
use honeycomb_core::SandboxSession;

fn sandbox() -> io::Result<WindowsSandbox> {
    let image = std::env::var_os("HONEYCOMB_TEST_DESKTOP").ok_or(io::ErrorKind::NotFound)?;
    WindowsSandbox::new("tests", DesktopMode::Guarded(image.into()))
}

fn start(policy: ProcessPolicy) -> io::Result<WindowsSession> {
    super::private_client(&sandbox()?.with_process_policy(policy)?)?
        .start()
        .map_err(io::Error::other)
}

#[test]
#[ignore = "requires an interactive console and HONEYCOMB_TEST_DESKTOP"]
fn guarded_desktop_can_be_dismissed_and_shown_again() -> io::Result<()> {
    if process::probe::is_child() {
        if std::env::var_os(tree::ROLE).is_none() {
            tree::spawn("window")?.wait()?;
            return Ok(());
        }
        let _window = super::private_window()?;
        std::fs::write("../data/ready", [])?;
        std::thread::sleep(Duration::from_secs(60));
        return Ok(());
    }

    let mut session = start(ProcessPolicy::Tree { max_processes: 2 })?;
    tree::wait_ready(&session)?;
    let mut options = PresentationOptions {
        shortcut: EmergencyShortcut::CtrlShift(9),
        timeout: Some(Duration::from_millis(300)),
    };
    let cancel = CancelPresentation::new()?;
    assert_eq!(
        session.present_guarded(&options, &cancel)?,
        PresentationResult::TimedOut
    );
    options.timeout = None;
    let control = session.control()?;
    let dismiss = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        control.dismiss()
    });
    let outcome = session.present_guarded(&options, &cancel)?;
    assert!(
        dismiss
            .join()
            .map_err(|_| io::Error::other("Dismiss thread failed"))??
    );
    assert_eq!(outcome, PresentationResult::Dismissed);
    assert_eq!(session.exit_reason()?, None);
    assert!(!session.present(Duration::from_millis(200))?);
    session.stop()
}

#[test]
#[ignore = "requires an interactive console and HONEYCOMB_TEST_DESKTOP"]
fn reserved_shortcut_prevents_switching() -> io::Result<()> {
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, DESKTOP_HOOKCONTROL, DESKTOP_READOBJECTS, OpenDesktopW, SetThreadDesktop,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOD_CONTROL, MOD_SHIFT, RegisterHotKey, UnregisterHotKey, VK_F9,
    };

    let mut client = probe_in(&sandbox()?)?;
    let session = &mut client.session;
    let name = session
        .desktop
        .as_ref()
        .ok_or(io::ErrorKind::NotFound)?
        .name
        .clone();
    let (ready, start) = std::sync::mpsc::channel();
    let (release, stop) = std::sync::mpsc::channel::<()>();
    let owner = std::thread::spawn(move || -> io::Result<()> {
        // SAFETY: Only this thread attaches to the named test desktop.
        unsafe {
            let desktop = OpenDesktopW(
                name.as_ptr(),
                0,
                0,
                DESKTOP_READOBJECTS | DESKTOP_HOOKCONTROL,
            );
            if desktop.is_null() {
                return Err(io::Error::last_os_error());
            }
            check(SetThreadDesktop(desktop))?;
            check(RegisterHotKey(
                null_mut(),
                1,
                MOD_CONTROL | MOD_SHIFT,
                VK_F9.into(),
            ))?;
            ready.send(desktop as usize).map_err(io::Error::other)?;
            let _ = stop.recv_timeout(Duration::from_secs(15));
            check(UnregisterHotKey(null_mut(), 1))
        }
    });
    let desktop = start
        .recv_timeout(Duration::from_secs(5))
        .map_err(io::Error::other)?;
    let options = PresentationOptions {
        shortcut: EmergencyShortcut::CtrlShift(9),
        timeout: Some(Duration::from_secs(1)),
    };
    let result = session.present_guarded(&options, &CancelPresentation::new()?);
    drop(release);
    owner
        .join()
        .map_err(|_| io::Error::other("Registration thread failed"))??;
    // SAFETY: The registration thread has exited and transferred its desktop handle.
    check(unsafe { CloseDesktop(desktop as _) })?;
    assert_eq!(
        result.err().map(|e| e.kind()),
        Some(io::ErrorKind::AlreadyExists)
    );
    session.stop()
}

#[test]
#[ignore = "set HONEYCOMB_TEST_DESKTOP and hold Ctrl+Shift+F9 when the client appears"]
fn held_shortcut_returns_when_foreground_suppresses_hotkeys() -> io::Result<()> {
    use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RIDEV_NOHOTKEYS, RegisterRawInputDevices};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, SW_SHOW, SetForegroundWindow, ShowWindow,
    };

    if process::probe::is_child() {
        let window = Window::create()?;
        let keyboard = RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 6,
            dwFlags: RIDEV_NOHOTKEYS,
            hwndTarget: null_mut(),
        };
        // SAFETY: The record describes the keyboard for this process's foreground window.
        unsafe {
            check(RegisterRawInputDevices(
                &raw const keyboard,
                1,
                crate::win32_size(size_of_val(&keyboard))?,
            ))?;
            ShowWindow(window.0, SW_SHOW);
        }
        // Keep the foreground window unresponsive until the host stops the session.
        for _ in 0..200 {
            // SAFETY: The window lives through activation and the foreground check.
            let active = unsafe {
                SetForegroundWindow(window.0);
                GetForegroundWindow() == window.0
            };
            if active {
                std::fs::write("../data/foreground", [])?;
                std::thread::sleep(Duration::from_secs(30));
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        return Err(io::ErrorKind::TimedOut.into());
    }

    let mut session = start(ProcessPolicy::Single)?;
    let options = PresentationOptions {
        shortcut: EmergencyShortcut::CtrlShift(9),
        timeout: Some(Duration::from_secs(15)),
    };
    let result = session.present_guarded(&options, &CancelPresentation::new()?)?;
    assert!(
        session
            .paths()
            .writable_session
            .join("foreground")
            .is_file()
    );
    assert_eq!(result, PresentationResult::EmergencyReturn);
    assert_eq!(session.exit_reason()?, None);
    session.stop()
}
