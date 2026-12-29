use std::io;
use std::net::SocketAddr;

use honeycomb_core::{HostChannel, Protocol, Route};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::UdpSocket;
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::time::timeout;

use super::{
    ConnectProxy, ConnectProxyPolicy, NetworkLimits, ProxyControl, UdpControl,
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
    hosts: Vec<HostChannel>,
    peers: Vec<(Route, Egress)>,
    proxy: Option<(usize, ProxyControl)>,
    controller: Option<ConnectProxy>,
    udp: Option<UdpControl>,
    routes: Vec<(Route, Egress)>,
    network: Network,
}

enum Channel {
    Stream(SocketAddr, Egress, Option<String>),
    Proxy(ProxyControl),
    Udp(SocketAddr, UdpSocket),
    Host(Bridge, Option<UdpControl>),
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
            Channel::Proxy(control) => {
                return super::dynamic::serve(&mut pipe, &network, &control).await;
            }
            Channel::Udp(target, socket) => {
                return datagram::relay(pipe, socket, Some((target, &network))).await;
            }
            Channel::Host(bridge, peer) => {
                let local = bridge.serve(pipe, &network);
                let Some(peer) = peer else {
                    return local.await;
                };
                return tokio::select! {
                    biased;
                    error = peer.failed() => Err(error),
                    result = local => result,
                };
            }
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
        if routes.is_empty() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Self::combined(&[], routes, None, limits)
    }

    /// Pace one HTTPS worker without weakening the rate limits of other sessions.
    ///
    /// # Errors
    /// Requires one valid CONNECT slot and a reachable route.
    pub fn download(route: &Route, limits: NetworkLimits) -> io::Result<Self> {
        if route.slots != 1 || !matches!(route.protocol, Protocol::Connect(_)) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Self::prepare(&[], std::slice::from_ref(route), None, limits, true)
    }

    /// # Errors
    /// Rejects invalid limits or channel counts.
    pub fn host(channels: &[HostChannel], limits: NetworkLimits) -> io::Result<Self> {
        Self::combined(channels, &[], None, limits)
    }

    /// # Errors
    /// Rejects invalid limits, listener combinations or inaccessible routes.
    pub fn combined(
        channels: &[HostChannel],
        routes: &[Route],
        proxy: Option<ConnectProxyPolicy>,
        limits: NetworkLimits,
    ) -> io::Result<Self> {
        Self::prepare(channels, routes, proxy, limits, false)
    }

    fn prepare(
        channels: &[HostChannel],
        routes: &[Route],
        proxy: Option<ConnectProxyPolicy>,
        limits: NetworkLimits,
        paced: bool,
    ) -> io::Result<Self> {
        limits.validate()?;
        let layout = Layout::combined(channels, routes, proxy.map_or(0, |p| p.max_connections))?;
        let peers = super::rules::host_peers(channels)?;
        let (controller, proxy) = if let Some(policy) = proxy {
            let (controller, control) = super::proxy::pair(policy)?;
            (Some(controller), Some((policy.max_connections, control)))
        } else {
            (None, None)
        };
        Ok(Self {
            layout,
            hosts: channels.to_vec(),
            peers: resolve(&peers)?,
            udp: (!peers.is_empty()).then(|| UdpControl::new(peers.len())),
            routes: resolve(routes)?,
            network: Network::with_budget(Budget::new(limits, paced)),
            proxy,
            controller,
        })
    }

    pub fn take_proxy(&mut self) -> Option<ConnectProxy> {
        self.controller.take()
    }

    #[must_use]
    pub fn proxy_control(&self) -> Option<ProxyControl> {
        self.proxy.as_ref().map(|(_, control)| control.clone())
    }

    /// # Errors
    /// Fails if a destination changes interface, source address or gateway.
    pub fn check_routes(&self) -> io::Result<()> {
        self.check_peers()?;
        self.route_checks().collect()
    }

    /// Pause remote forwarding on connectivity loss. A protected host peer
    /// instead requires the original route throughout the session.
    ///
    /// # Errors
    /// Fails if a route check reports an error other than lost connectivity.
    pub fn refresh_routes(&self) -> io::Result<()> {
        self.check_peers()?;
        self.network.refresh(self.route_checks())
    }

    fn check_peers(&self) -> io::Result<()> {
        for (route, path) in &self.peers {
            path.verify(route.target.ip()).inspect_err(|error| {
                if let Some(control) = &self.udp {
                    control.fail_route(error);
                }
            })?;
        }
        Ok(())
    }

    fn route_checks(&self) -> impl Iterator<Item = io::Result<()>> {
        self.routes
            .iter()
            .map(|(route, path)| path.verify(route.target.ip()))
    }

    #[must_use]
    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    #[must_use]
    pub fn udp_control(&self) -> Option<UdpControl> {
        self.udp.clone()
    }

    /// True while the broker permits forwarding. This is not a reachability probe.
    #[must_use]
    pub fn connectivity(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        (!self.routes.is_empty() || !self.peers.is_empty() || self.proxy.is_some())
            .then(|| self.network.subscribe())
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
                // Local channels share the budget but must not pause with remote routes.
                network: if matches!(channel, Channel::Host(..)) && !self.routes.is_empty() {
                    Network::with_budget(self.network.budget.clone())
                } else {
                    self.network.clone()
                },
                channel,
            });
        };
        let mut peers = self.peers.iter().enumerate();
        for &kind in &self.hosts {
            let peer = if let HostChannel::DatagramWithPeer { target, .. } = kind {
                let (index, (_, path)) = peers
                    .next()
                    .filter(|(_, (route, _))| route.target == target)
                    .ok_or(io::ErrorKind::InvalidInput)?;
                let control = self.udp.as_ref().ok_or(io::ErrorKind::InvalidInput)?;
                Some(control.register(
                    index,
                    path.udp(target).await?,
                    target,
                    self.network.budget.clone(),
                )?)
            } else {
                None
            };
            let control = peer.as_ref().and_then(|_| self.udp_control());
            let (endpoint, bridge) = host::pair(kind, peer);
            endpoints.push(endpoint);
            push(Channel::Host(bridge, control));
        }
        for (route, path) in &self.routes {
            let target = route.target;
            for _ in 0..route.slots {
                push(match &route.protocol {
                    Protocol::Tcp => Channel::Stream(target, *path, None),
                    Protocol::Connect(name) => Channel::Stream(target, *path, Some(name.clone())),
                    Protocol::Udp => Channel::Udp(target, path.udp(target).await?),
                });
            }
        }
        if let Some((count, control)) = &self.proxy {
            for _ in 0..*count {
                push(Channel::Proxy(control.clone()));
            }
        }
        Ok((slots, endpoints))
    }
}

fn resolve(routes: &[Route]) -> io::Result<Vec<(Route, Egress)>> {
    routes
        .iter()
        .map(|r| Ok((r.clone(), Egress::resolve(r.target.ip(), r.scope)?)))
        .collect()
}

impl Drop for Policy {
    fn drop(&mut self) {
        if let Some((_, control)) = &self.proxy {
            control.close();
        }
        if let Some(control) = &self.udp {
            control.revoke();
        }
    }
}
