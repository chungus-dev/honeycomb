use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};

use windows_sys::Win32::System::SystemServices::{
    PROCESS_MITIGATION_CHILD_PROCESS_POLICY, PROCESS_MITIGATION_EXTENSION_POINT_DISABLE_POLICY,
    PROCESS_MITIGATION_SYSTEM_CALL_DISABLE_POLICY,
};
use windows_sys::Win32::System::Threading::{
    GetProcessMitigationPolicy, ProcessChildProcessPolicy, ProcessExtensionPointDisablePolicy,
    ProcessSystemCallDisablePolicy,
};

use crate::ProcessPolicy;

// PROCESS_CREATION_MITIGATION_POLICY_*_ALWAYS_ON from winbase.h.
const DISABLE_WIN32K: u64 = 1 << 28;
const DISABLE_EXTENSION_POINTS: u64 = 1 << 32;

pub(super) const fn creation_policy(headless: bool) -> u64 {
    if headless {
        DISABLE_EXTENSION_POINTS | DISABLE_WIN32K
    } else {
        DISABLE_EXTENSION_POINTS
    }
}

pub(super) fn verify(
    process: &OwnedHandle,
    headless: bool,
    processes: ProcessPolicy,
) -> io::Result<()> {
    let process = process.as_raw_handle();
    let mut child = PROCESS_MITIGATION_CHILD_PROCESS_POLICY::default();
    let mut extensions = PROCESS_MITIGATION_EXTENSION_POINT_DISABLE_POLICY::default();
    let mut calls = PROCESS_MITIGATION_SYSTEM_CALL_DISABLE_POLICY::default();
    // SAFETY: The writable buffers match the policy classes. Each enable bit is bit 0.
    unsafe {
        crate::check(GetProcessMitigationPolicy(
            process,
            ProcessChildProcessPolicy,
            (&raw mut child).cast(),
            size_of_val(&child),
        ))?;
        crate::check(GetProcessMitigationPolicy(
            process,
            ProcessExtensionPointDisablePolicy,
            (&raw mut extensions).cast(),
            size_of_val(&extensions),
        ))?;
        crate::check(GetProcessMitigationPolicy(
            process,
            ProcessSystemCallDisablePolicy,
            (&raw mut calls).cast(),
            size_of_val(&calls),
        ))?;
        let children_blocked = child.Anonymous.Flags & 1 != 0;
        if children_blocked != (processes == ProcessPolicy::Single)
            || extensions.Anonymous.Flags & 1 == 0
            || (headless && calls.Anonymous.Flags & 1 == 0)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Missing process mitigation",
            ));
        }
    }
    Ok(())
}
