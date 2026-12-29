use std::ffi::c_void;
use std::io;
use std::ptr::null_mut;
use std::sync::Arc;

use honeycomb_transport::UdpControl;
use tokio::sync::Notify;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, MIB_NOTIFICATION_TYPE, NotifyIpInterfaceChange, NotifyRouteChange2,
    NotifyUnicastIpAddressChange,
};
use windows_sys::Win32::Networking::WinSock::AF_UNSPEC;

pub(super) struct Changes {
    peers: UdpControl,
    wake: Arc<Notify>,
    handles: [HANDLE; 3],
}

unsafe extern "system" fn changed<T>(
    context: *const c_void,
    _: *const T,
    _: MIB_NOTIFICATION_TYPE,
) {
    // SAFETY: Changes holds this allocation until all callbacks have been cancelled.
    unsafe { &*context.cast::<Notify>() }.notify_one();
}

impl Changes {
    pub(super) fn subscribe(peers: UdpControl) -> io::Result<Self> {
        let mut changes = Self {
            peers,
            wake: Arc::new(Notify::new()),
            handles: [null_mut(); 3],
        };
        let context = Arc::as_ptr(&changes.wake).cast();
        let [route, interface, address] = &mut changes.handles;
        // SAFETY: Each registration uses the same stable context and a separate output handle.
        unsafe {
            check(NotifyRouteChange2(
                AF_UNSPEC,
                Some(changed),
                context,
                false,
                route,
            ))?;
            check(NotifyIpInterfaceChange(
                AF_UNSPEC,
                Some(changed),
                context,
                false,
                interface,
            ))?;
            check(NotifyUnicastIpAddressChange(
                AF_UNSPEC,
                Some(changed),
                context,
                false,
                address,
            ))?;
        }
        Ok(changes)
    }

    pub(super) async fn wait(changes: Option<&Self>) {
        match changes {
            Some(changes) => changes.wake.notified().await,
            None => std::future::pending().await,
        }
    }
}

fn check(code: u32) -> io::Result<()> {
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code.cast_signed()));
    }
    Ok(())
}

impl Drop for Changes {
    fn drop(&mut self) {
        // Cancelling subscriptions may block on an in-flight callback.
        self.peers.revoke();
        for handle in self.handles {
            // SAFETY: Only the broker thread cancels registrations, outside their callbacks.
            if !handle.is_null() && unsafe { CancelMibChangeNotify2(handle) } != 0 {
                // Windows may still call back after a failed cancellation.
                std::mem::forget(self.wake.clone());
            }
        }
    }
}
