use std::fs;
use std::io;
use std::ptr::null_mut;

use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard,
};
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

use crate::{check, process};

fn check_marker(marker: &[u16]) -> io::Result<()> {
    // SAFETY: The clipboard stays open until the borrowed text is unlocked. Compare
    // only the expected prefix, including its terminator, within the allocation.
    let matches = unsafe {
        check(OpenClipboard(null_mut()))?;
        let data = GetClipboardData(CF_UNICODETEXT.into());
        let matches = if data.is_null() || GlobalSize(data) < size_of_val(marker) {
            false
        } else {
            let text = GlobalLock(data).cast::<u16>();
            if text.is_null() {
                false
            } else {
                let equal = std::slice::from_raw_parts(text, marker.len()) == marker;
                GlobalUnlock(data);
                equal
            }
        };
        check(CloseClipboard())?;
        matches
    };
    assert!(matches, "Expected the disposable clipboard marker");
    Ok(())
}

fn probe() -> io::Result<()> {
    // SAFETY: No window is needed to open the clipboard for the current thread.
    if let Err(err) = check(unsafe { OpenClipboard(null_mut()) }) {
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        return Ok(());
    }

    // SAFETY: Only the disposable runner's test marker is present. No data handle
    // is dereferenced or retained after closing the clipboard.
    let (read, cleared) = unsafe {
        let read = !GetClipboardData(CF_UNICODETEXT.into()).is_null();
        let cleared = EmptyClipboard() != 0;
        check(CloseClipboard())?;
        (read, cleared)
    };
    assert!(!read, "Client could read the clipboard");
    assert!(!cleared, "Client could clear the clipboard");
    Ok(())
}

#[test]
#[ignore = "requires a disposable Windows session with a clipboard marker"]
fn clipboard_is_isolated() -> io::Result<()> {
    if process::probe::is_child() {
        probe()?;
        return fs::write("../data/checked", []);
    }

    let marker = std::env::var("HONEYCOMB_TEST_CLIPBOARD").map_err(io::Error::other)?;
    assert_ne!(marker, "");
    let text: Vec<_> = marker.encode_utf16().chain([0]).collect();
    check_marker(&text)?;
    super::run_probe(super::current_test()?)?;
    check_marker(&text)
}
