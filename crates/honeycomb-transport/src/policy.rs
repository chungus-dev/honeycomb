use std::io;
use std::net::SocketAddr;

use honeycomb_core::{HostChannel, Protocol, Route};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::UdpSocket;
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::time::timeout;

use super::{
    NetworkLimits,
    bootstrap::Layout,
    budget::Budget,
    connect, datagram,
    egress::Egress,
    host::{self, Bridge, HostEndpoint},
    network::Network,
    wire::{self, DENIED, FAILED, HANDSHAKE, OPEN},
};

pub struct Policy {
    layout: Layout,
    destinations: Destinations,
    network: Network,
}

enum Destinations {
    Remote(Vec<(Route, Egress)>),
    Host(Vec<HostChannel>),
}

enum Channel {
    Stream(SocketAddr, Egress, Option<String>),
    Udp(SocketAddr, UdpSocket),
    Host(Bridge),
}

pub struct Slot {
    channel: Channel,
    network: Network,
}

impl Slot {
    /// Serve one channel. Its peer cannot choose the network destination.
    ///
    /// # Errors
    /// Fails on protocol, quota, timeout, network or pipe errors.
    pub async fn serve(self, mut pipe: NamedPipeServer) -> io::Result<()> {
        let Slot { channel, network } = self;
        let (target, path, authority) = match channel {
            Channel::Udp(target, socket) => {
                return datagram::relay(pipe, socket, Some((target, &network))).await;
            }
            Channel::Host(bridge) => return bridge.serve(pipe, &network).await,
            Channel::Stream(target, path, authority) => (target, path, authority),
        };
        let mut request = vec![0; connect::MAX];
        loop {
            let n = wire::receive(&mut pipe, &mut request).await?;
            network.budget.charge(n, true)?;
            let valid = match &authority {
                None if n == 0 => true,
                None => return Err(io::ErrorKind::InvalidData.into()),
                Some(name) => connect::allowed(&request[..n], name),
            };
            if !valid {
                timeout(wire::STALL, pipe.write_u8(DENIED)).await??;
                continue;
            }
            let Some(stream) = open(&network, path, target).await? else {
                timeout(wire::STALL, pipe.write_u8(FAILED)).await??;
                continue;
            };
            stream.set_nodelay(true)?;
            timeout(wire::STALL, pipe.write_u8(OPEN)).await??;
            wire::tunnel(&mut pipe, BufReader::new(stream), Some(&network), false).await?;
        }
    }
}

async fn open(
    network: &Network,
    path: Egress,
    target: SocketAddr,
) -> io::Result<Option<tokio::net::TcpStream>> {
    if !network.online() {
        return Ok(None);
    }
    let Some(socket) = network.socket(path.tcp(target.ip()))? else {
        return Ok(None);
    };
    let connect = timeout(HANDSHAKE, socket.connect(target));
    let Some(Ok(Ok(stream))) = network.while_online(connect).await else {
        return Ok(None);
    };
    Ok(network.socket(path.verify(target.ip()))?.map(|()| stream))
}

impl Policy {
    /// # Errors
    /// Requires valid limits and reachable, distinct routes.
    pub fn with_limits(routes: &[Route], limits: NetworkLimits) -> io::Result<Self> {
        Self::prepare(routes, limits, false)
    }

    /// Pace one HTTPS worker without weakening the rate limits of other sessions.
    ///
    /// # Errors
    /// Requires one valid CONNECT slot and a reachable route.
    pub fn download(route: &Route, limits: NetworkLimits) -> io::Result<Self> {
        if route.slots != 1 || !matches!(route.protocol, Protocol::Connect(_)) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Self::prepare(std::slice::from_ref(route), limits, true)
    }

    fn prepare(routes: &[Route], limits: NetworkLimits, pace: bool) -> io::Result<Self> {
        limits.validate()?;
        Ok(Self {
            layout: Layout::routes(routes)?,
            network: Network::with_budget(Budget::new(limits, pace)),
            destinations: Destinations::Remote(
                routes
                    .iter()
                    .map(|r| Ok((r.clone(), Egress::resolve(r.target.ip(), r.scope)?)))
                    .collect::<io::Result<_>>()?,
            ),
        })
    }

    /// # Errors
    /// Rejects invalid limits or channel counts.
    pub fn host(channels: &[HostChannel], limits: NetworkLimits) -> io::Result<Self> {
        limits.validate()?;
        Ok(Self {
            layout: Layout::host(channels)?,
            destinations: Destinations::Host(channels.to_vec()),
            network: Network::with_budget(Budget::new(limits, false)),
        })
    }

    /// # Errors
    /// Fails if a destination changes interface, source address or gateway.
    pub fn check_routes(&self) -> io::Result<()> {
        self.route_checks().collect()
    }

    /// Pause forwarding until all original routes are available again.
    ///
    /// # Errors
    /// Fails if a route check reports an error other than lost connectivity.
    pub fn refresh_routes(&self) -> io::Result<()> {
        self.network.refresh(self.route_checks())
    }

    fn route_checks(&self) -> impl Iterator<Item = io::Result<()>> {
        let paths: &[_] = match &self.destinations {
            Destinations::Host(_) => &[],
            Destinations::Remote(paths) => paths,
        };
        paths
            .iter()
            .map(|(route, path)| path.verify(route.target.ip()))
    }

    #[must_use]
    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// True while the broker permits forwarding. This is not a reachability probe.
    #[must_use]
    pub fn connectivity(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        matches!(self.destinations, Destinations::Remote(_)).then(|| self.network.subscribe())
    }

    /// Prepare all UDP sockets before allowing the client to run.
    ///
    /// # Errors
    /// Fails on routing, bind or connect errors.
    pub async fn channels(&self) -> io::Result<(Vec<Slot>, Vec<HostEndpoint>)> {
        self.check_routes()?;
        let mut slots = Vec::new();
        let mut endpoints = Vec::new();
        let mut push = |channel| {
            slots.push(Slot {
                channel,
                network: self.network.clone(),
            });
        };
        match &self.destinations {
            Destinations::Host(hosts) => {
                for &kind in hosts {
                    let (endpoint, bridge) = host::pair(kind);
                    endpoints.push(endpoint);
                    push(Channel::Host(bridge));
                }
            }
            Destinations::Remote(paths) => {
                for (route, path) in paths {
                    let target = route.target;
                    for _ in 0..route.slots {
                        push(match &route.protocol {
                            Protocol::Tcp => Channel::Stream(target, *path, None),
                            Protocol::Connect(name) => {
                                Channel::Stream(target, *path, Some(name.clone()))
                            }
                            Protocol::Udp => Channel::Udp(target, path.udp(target).await?),
                        });
                    }
                }
            }
        }
        Ok((slots, endpoints))
    }
}
