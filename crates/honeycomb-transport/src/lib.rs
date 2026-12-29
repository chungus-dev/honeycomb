#![cfg(any(windows, test))]

pub mod bootstrap;

mod budget;
mod connect;
mod datagram;
mod host;
mod listener;
mod network;
mod protected_udp;
mod rules;
mod wire;

#[cfg(windows)]
mod egress;
#[cfg(windows)]
mod policy;

pub use budget::{NetworkLimits, RateLimitExceeded};
#[cfg(windows)]
pub use datagram::udp;
pub use host::{HostDatagram, HostEndpoint};
#[cfg(windows)]
pub use listener::tcp;
#[cfg(windows)]
pub use policy::{Policy, Slot};
pub use protected_udp::{ProtectedUdp, UdpControl};
pub use rules::MAX_SLOTS;

/// Reject a helper with an incompatible bootstrap format before resuming the client.
pub const TRANSPORT_VERSION: &str = "Honeycomb/1";
