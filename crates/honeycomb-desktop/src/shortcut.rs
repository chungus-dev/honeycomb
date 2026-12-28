use std::io;
use std::ptr::null_mut;
use std::sync::mpsc::{self, TryRecvError, TrySendError};
use std::time::{Duration, Instant};

use honeycomb_core::EmergencyShortcut;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey,
    UnregisterHotKey, VK_CONTROL, VK_F1, VK_MENU, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW, WM_HOTKEY};

const ID: i32 = 1;

struct Shortcut {
    modifier: u16,
    key: u16,
}

impl Shortcut {
    fn register(shortcut: EmergencyShortcut) -> io::Result<Self> {
        let (modifier, flag, number) = match shortcut {
            EmergencyShortcut::CtrlShift(n) => (VK_SHIFT, MOD_SHIFT, n),
            EmergencyShortcut::CtrlAlt(n) => (VK_MENU, MOD_ALT, n),
        };
        let key = VK_F1 + u16::from(number) - 1;
        // SAFETY: The guard thread is already on the private desktop and owns the registration.
        if unsafe {
            RegisterHotKey(
                null_mut(),
                ID,
                MOD_CONTROL | flag | MOD_NOREPEAT,
                key.into(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { modifier, key })
    }

    fn pressed(&self) -> bool {
        let mut msg = MSG::default();
        // SAFETY: Peek only at this thread's hotkey notifications. There are no guard windows.
        let posted =
            unsafe { PeekMessageW(&raw mut msg, null_mut(), WM_HOTKEY, WM_HOTKEY, PM_REMOVE) };
        if posted != 0 && msg.message == WM_HOTKEY && msg.wParam == ID as usize {
            return true;
        }

        // Foreground raw input can suppress WM_HOTKEY. A held chord still counts.
        [VK_CONTROL, self.modifier, self.key]
            .into_iter()
            .all(|key| {
                // SAFETY: The high bit reports the current state of this virtual key.
                unsafe { GetAsyncKeyState(key.into()) < 0 }
            })
    }
}

impl Drop for Shortcut {
    fn drop(&mut self) {
        // SAFETY: Registration and removal happen on this same thread.
        unsafe { UnregisterHotKey(null_mut(), ID) };
    }
}

pub(super) fn require_keyboard() -> io::Result<()> {
    use windows_sys::Win32::UI::Input::{
        GetRawInputDeviceList, RAWINPUTDEVICELIST, RIM_TYPEKEYBOARD,
    };

    let size = u32::try_from(size_of::<RAWINPUTDEVICELIST>()).map_err(io::Error::other)?;
    let mut count = 0;
    // SAFETY: A null buffer requests the number of device records.
    if unsafe { GetRawInputDeviceList(null_mut(), &raw mut count, size) } == u32::MAX {
        return Err(io::Error::last_os_error());
    }
    let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize];
    // SAFETY: The allocated list has capacity for count records.
    let n = unsafe { GetRawInputDeviceList(list.as_mut_ptr(), &raw mut count, size) };
    if n == u32::MAX {
        return Err(io::Error::last_os_error());
    }
    if !list[..n as usize]
        .iter()
        .any(|d| d.dwType == RIM_TYPEKEYBOARD)
    {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(())
}

fn attach(name: &[u16], key: EmergencyShortcut) -> io::Result<Shortcut> {
    use windows_sys::Win32::System::StationsAndDesktops::{
        DESKTOP_HOOKCONTROL, DESKTOP_READOBJECTS, OpenDesktopW, SetThreadDesktop,
    };

    // SAFETY: The name is terminated. This thread owns no hooks or windows.
    // Its desktop remains attached for the lifetime of the single-use guard.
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
        crate::guard::check(SetThreadDesktop(desktop))?;
    }
    Shortcut::register(key)
}

pub(super) struct Listener {
    pulse: mpsc::Receiver<io::Result<Instant>>,
    last: Instant,
}

impl Listener {
    pub(super) fn start(name: Vec<u16>, key: EmergencyShortcut) -> io::Result<Self> {
        let (tx, pulse) = mpsc::sync_channel(1);
        // Only this thread joins the client's desktop. The guard keeps its own input queue.
        std::thread::Builder::new().spawn(move || {
            let shortcut = match attach(&name, key) {
                Ok(shortcut) => shortcut,
                Err(error) => {
                    let _ = tx.send(Err(error));
                    return;
                }
            };
            let mut checked = Instant::now();
            while !shortcut.pressed() {
                if checked.elapsed() >= Duration::from_secs(1) {
                    if require_keyboard().is_err() {
                        return;
                    }
                    checked = Instant::now();
                }
                if let Err(TrySendError::Disconnected(_)) = tx.try_send(Ok(Instant::now())) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(32));
            }
        })?;
        let last = pulse.recv().map_err(io::Error::other)??;
        Ok(Self { pulse, last })
    }

    pub(super) fn returning(&mut self) -> bool {
        // A pressed shortcut closes the channel. A stalled input queue must also release the user.
        match self.pulse.try_recv() {
            Ok(Ok(at)) => self.last = at,
            Err(TryRecvError::Empty) => (),
            _ => return true,
        }
        self.last.elapsed() >= Duration::from_secs(2)
    }
}
