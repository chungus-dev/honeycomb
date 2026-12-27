use std::io;
use std::net::{IpAddr, SocketAddr};
use std::os::windows::io::AsRawSocket;
use std::ptr::null;
use tokio::net::{TcpSocket, UdpSocket};
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_HOST_UNREACHABLE, ERROR_NETWORK_NOT_AVAILABLE,
    ERROR_NETWORK_UNREACHABLE, ERROR_NO_NETWORK, ERROR_NOT_FOUND,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetBestInterfaceEx, GetBestRoute2, GetIfEntry2, MIB_IF_ROW2, MIB_IPFORWARD_ROW2,
};
use windows_sys::Win32::NetworkManagement::Ndis::{
    IfOperStatusUp, MediaConnectStateDisconnected, NET_IF_ADMIN_STATUS_UP,
};
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, IN_ADDR, IN_ADDR_0, IN6_ADDR, IN6_ADDR_0, IP_UNICAST_IF, IPPROTO_IP,
    IPPROTO_IPV6, IPV6_UNICAST_IF, SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_INET, SOCKET_ERROR,
    WSAGetLastError, setsockopt,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Egress {
    index: u32,
    luid: u64,
    gateway: IpAddr,
    source: IpAddr,
}

fn address(addr: SOCKADDR_INET) -> io::Result<IpAddr> {
    // SAFETY: Both records come from GetBestRoute2. Read only the indicated family.
    unsafe {
        match addr.si_family {
            AF_INET => Ok(addr.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes().into()),
            AF_INET6 => Ok(addr.Ipv6.sin6_addr.u.Byte.into()),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

impl Egress {
    pub(super) fn resolve(ip: IpAddr) -> io::Result<Self> {
        let dest = match ip {
            IpAddr::V4(v) => SOCKADDR_INET {
                Ipv4: SOCKADDR_IN {
                    sin_family: AF_INET,
                    sin_addr: IN_ADDR {
                        S_un: IN_ADDR_0 {
                            S_addr: u32::from_ne_bytes(v.octets()),
                        },
                    },
                    ..Default::default()
                },
            },
            IpAddr::V6(v) => SOCKADDR_INET {
                Ipv6: SOCKADDR_IN6 {
                    sin6_family: AF_INET6,
                    sin6_addr: IN6_ADDR {
                        u: IN6_ADDR_0 { Byte: v.octets() },
                    },
                    ..Default::default()
                },
            },
        };
        let mut index = 0;
        let mut row = MIB_IPFORWARD_ROW2::default();
        let mut source = SOCKADDR_INET::default();
        // SAFETY: dest holds a complete sockaddr of the selected family. Both outputs
        // are owned here. Inspect the next hop only after verifying its family.
        unsafe {
            check_route(GetBestInterfaceEx((&raw const dest).cast(), &raw mut index))?;
            check_route(GetBestRoute2(
                null(),
                index,
                null(),
                &raw const dest,
                0,
                &raw mut row,
                &raw mut source,
            ))?;
        }
        let gateway = address(row.NextHop)?;
        let source = address(source)?;
        if index == 0
            || row.InterfaceIndex != index
            || row.Loopback
            || gateway.is_unspecified()
            || source.is_unspecified()
            || ip.is_ipv4() != source.is_ipv4()
            || ip.is_ipv4() != gateway.is_ipv4()
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // A disconnected adapter can retain an active default route.
        let mut interface = MIB_IF_ROW2 {
            InterfaceLuid: row.InterfaceLuid,
            ..Default::default()
        };
        // SAFETY: The route identifies the interface and the output is a full writable row.
        check_route(unsafe { GetIfEntry2(&raw mut interface) })?;
        check_interface(&interface)?;
        // SAFETY: Value is the 64-bit representation of the route's initialized NET_LUID.
        let luid = unsafe { row.InterfaceLuid.Value };
        Ok(Self {
            index,
            luid,
            gateway,
            source,
        })
    }

    pub(super) fn verify(self, target: IpAddr) -> io::Result<()> {
        self.require_same(Self::resolve(target)?)
    }

    fn require_same(self, current: Self) -> io::Result<()> {
        if self != current {
            return Err(io::Error::new(
                io::ErrorKind::NetworkDown,
                "Network route changed",
            ));
        }
        Ok(())
    }

    fn pin(self, socket: &impl AsRawSocket) -> io::Result<()> {
        let (level, option, value) = if self.source.is_ipv4() {
            (IPPROTO_IP, IP_UNICAST_IF, self.index.to_be())
        } else {
            (IPPROTO_IPV6, IPV6_UNICAST_IF, self.index)
        };
        // SAFETY: The live socket and the four-byte interface index outlive the call.
        if unsafe {
            setsockopt(
                usize::try_from(socket.as_raw_socket()).map_err(io::Error::other)?,
                level,
                option,
                (&raw const value).cast(),
                4,
            )
        } == SOCKET_ERROR
        {
            // SAFETY: This thread just received SOCKET_ERROR.
            return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
        }
        Ok(())
    }

    pub(super) fn tcp(self, target: IpAddr) -> io::Result<TcpSocket> {
        self.verify(target)?;
        let socket = if target.is_ipv4() {
            TcpSocket::new_v4()?
        } else {
            TcpSocket::new_v6()?
        };
        self.pin(&socket)?;
        socket.bind(SocketAddr::new(self.source, 0))?;
        Ok(socket)
    }

    pub(super) async fn udp(self, target: SocketAddr) -> io::Result<UdpSocket> {
        let socket = UdpSocket::bind(SocketAddr::new(self.source, 0)).await?;
        self.pin(&socket)?;
        socket.connect(target).await?;
        self.verify(target.ip())?;
        Ok(socket)
    }
}

fn check_route(code: u32) -> io::Result<()> {
    match code {
        0 => Ok(()),
        ERROR_FILE_NOT_FOUND
        | ERROR_NOT_FOUND
        | ERROR_HOST_UNREACHABLE
        | ERROR_NETWORK_UNREACHABLE
        | ERROR_NO_NETWORK
        | ERROR_NETWORK_NOT_AVAILABLE => Err(io::Error::new(
            io::ErrorKind::NetworkDown,
            io::Error::from_raw_os_error(code.cast_signed()),
        )),
        _ => Err(io::Error::from_raw_os_error(code.cast_signed())),
    }
}

fn check_interface(interface: &MIB_IF_ROW2) -> io::Result<()> {
    if interface.AdminStatus != NET_IF_ADMIN_STATUS_UP
        || interface.OperStatus != IfOperStatusUp
        || interface.MediaConnectState == MediaConnectStateDisconnected
    {
        return Err(io::Error::new(
            io::ErrorKind::NetworkDown,
            "Route interface is down",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/egress.rs"]
mod tests;
