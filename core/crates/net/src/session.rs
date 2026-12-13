//! 一次组网的两个角色。上层负责登录、签票和会话期间的授权、审计。
use anyhow::{Context, Result, bail, ensure};
use desk_auth::{DeviceKey, TicketVerifier};
use desk_proto::{
    prost::Message,
    v1::{signal_message::Body, *},
};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::time::{Instant, timeout, timeout_at};

use crate::{
    Desktop, Network,
    quic::{self, Rejected},
    reservation::Reservations,
    signal::{Signal, Wire},
};

pub struct Offer {
    pub session_id: String,
    pub device_key: [u8; 32],
    pub ticket: SignedTicket,
    pub relay_addr: String,
}

pub struct Link {
    pub channel: quic::Channel,
    pub path: ConnectionPath,
    pub session_id: String,
}

impl Network {
    async fn resolve(&self, relay: &str) -> Option<SocketAddr> {
        if relay.is_empty() {
            return None;
        }
        let local = self.local_addr().ok()?;
        let mut addrs = timeout(Duration::from_secs(1), tokio::net::lookup_host(relay))
            .await
            .ok()?
            .ok()?;
        addrs.find(|a| a.is_ipv4() || local.is_ipv6())
    }

    /// 每次主控连接消耗一个新端口。调用者传入申请票据时生成的临时密钥。
    pub async fn connect(
        self,
        signal: &Signal,
        token: String,
        key: &DeviceKey,
        offer: Offer,
    ) -> Result<Link> {
        let relay = self.resolve(&offer.relay_addr).await;
        let candidates = self.candidates(relay).await?;
        timeout(Duration::from_secs(30), async {
            let config = quic::client_config(key, offer.device_key)?;
            let mut wire = signal.controller(token).await?;
            wire.send(Body::ConnectRequest(ConnectRequest {
                ticket: Some(offer.ticket),
                candidates,
                relay_addr: String::new(),
            }))
            .await?;
            let Body::ConnectResponse(response) = wire.recv().await? else {
                bail!("missing ConnectResponse")
            };
            ensure!(response.session_id == offer.session_id, "wrong session");
            if !response.accepted {
                return Err(Rejected(response.reason()).into());
            }
            let targets = self.peers(&response.candidates)?;
            let (channel, path) =
                match quic::dial_direct(&self.endpoint, config.clone(), &targets).await {
                    Ok(channel) => (channel, ConnectionPath::Direct),
                    Err(e) if e.is::<quic::DirectUnavailable>() => {
                        let addr = relay.context("no relay available")?;
                        wire.send(Body::RelayRequest(RelayRequest {
                            session_id: offer.session_id.clone(),
                        }))
                        .await?;
                        let info = match wire.recv().await? {
                            Body::RelayInfo(info)
                                if info.session_id == offer.session_id && info.side == 0 =>
                            {
                                info
                            }
                            Body::ConnectResponse(r)
                                if r.session_id == offer.session_id && !r.accepted =>
                            {
                                return Err(Rejected(r.reason()).into());
                            }
                            _ => bail!("invalid relay response"),
                        };
                        self.bind_relay(addr, &info).await?;
                        (
                            quic::dial(&self.endpoint, config, &[addr]).await?,
                            ConnectionPath::Relay,
                        )
                    }
                    Err(e) => return Err(e),
                };
            Ok(Link {
                channel,
                path,
                session_id: offer.session_id,
            })
        })
        .await?
    }
}

pub struct Device {
    network: Network,
    key: DeviceKey,
    slots: Reservations,
    clock: Option<(i64, Instant)>,
    active: Option<quinn::Connection>,
}

fn id(req: &ConnectRequest) -> Result<String> {
    // 仅用于将拒绝通知路由回对应请求。预留从原始字节独立验签。
    Ok(SessionTicket::decode(
        req.ticket
            .as_ref()
            .context("missing ticket")?
            .ticket
            .as_slice(),
    )?
    .session_id)
}

async fn reject(wire: &mut Wire, session_id: String, reason: Reason) -> Result<()> {
    wire.send(Body::ConnectResponse(ConnectResponse {
        session_id,
        reason: reason as i32,
        ..Default::default()
    }))
    .await
}

/// 取消握手 future 也会撤下服务配置并释放未建立的名额。
struct Pending<'a> {
    device: &'a mut Device,
    committed: bool,
}
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.device.network.endpoint.set_server_config(None);
        if !self.committed {
            self.device.end(Reason::ConnectFailed);
        }
    }
}

impl Device {
    pub fn new(network: Network, key: DeviceKey, verifier: TicketVerifier) -> Self {
        Self {
            network,
            key,
            slots: Reservations::new(verifier),
            clock: None,
            active: None,
        }
    }

    pub async fn authenticate(
        &mut self,
        signal: &Signal,
        id: &str,
        report: SessionReport,
    ) -> Result<(Wire, AuthOk)> {
        let (wire, auth, received) = signal.device(id, &self.key, report).await?;
        self.slots
            .verifier
            .set_boot_baseline_once(auth.server_time_ms);
        self.clock = Some((auth.server_time_ms, received));
        Ok((wire, auth))
    }

    pub fn end(&mut self, reason: Reason) {
        if let Some(connection) = self.active.take() {
            connection.close(0u32.into(), b"end");
        }
        self.network.reset();
        self.slots.end(reason);
    }

    /// desktop 在预留时、选中 Hello 时各读取一次。advertise 可按本机策略筛选对外公布的地址。
    pub async fn accept(
        &mut self,
        wire: &mut Wire,
        req: ConnectRequest,
        desktop: impl Fn() -> Result<Desktop, Reason>,
        advertise: impl Fn(&str) -> bool,
    ) -> Result<Link> {
        let (base, at) = self.clock.context("device has not authenticated")?;
        let now = base.saturating_add(at.elapsed().as_millis() as i64);
        // 上层尚未取走断线通知时，新请求也不能卡在旧名额上。
        if let Some(closed) = self
            .active
            .as_ref()
            .and_then(quinn::Connection::close_reason)
        {
            self.end(match closed {
                quinn::ConnectionError::TimedOut => Reason::ChannelLost,
                _ => Reason::ReconnectRefused,
            });
        }
        let signed = req.ticket.as_ref().context("missing ticket")?;
        let (ticket, deadline) = match self.slots.reserve(signed, now, desktop()) {
            Ok(reserved) => reserved,
            Err(reason) => {
                reject(wire, id(&req)?, reason).await?;
                return Err(Rejected(reason).into());
            }
        };
        let mut pending = Pending {
            device: self,
            committed: false,
        };
        let link = match timeout_at(
            deadline,
            pending.establish(wire, req, ticket, desktop, advertise),
        )
        .await
        {
            Ok(Ok(link)) => link,
            Ok(Err(error)) => {
                if let Some(Rejected(reason)) = error.downcast_ref() {
                    pending.device.slots.end(*reason);
                }
                return Err(error);
            }
            Err(_) => return Err(Rejected(Reason::ConnectFailed).into()),
        };
        pending.device.active = Some(link.channel.connection.clone());
        pending.committed = true;
        Ok(link)
    }
}

impl Pending<'_> {
    async fn establish(
        &mut self,
        wire: &mut Wire,
        req: ConnectRequest,
        ticket: SessionTicket,
        desktop: impl Fn() -> Result<Desktop, Reason>,
        advertise: impl Fn(&str) -> bool,
    ) -> Result<Link> {
        let net = &self.device.network;
        let slots = &mut self.device.slots;
        let session_id = ticket.session_id;
        let targets = net.peers(&req.candidates)?;
        let relay = net.resolve(&req.relay_addr).await;
        let mut candidates = net.candidates(relay).await?;
        candidates.retain(|s| advertise(s));
        let peer = ticket
            .controller_pubkey
            .try_into()
            .map_err(|_| anyhow::anyhow!("bad controller key"))?;
        let config = quic::server_config(&self.device.key, peer)?;
        net.endpoint.set_server_config(Some(config.clone()));
        wire.send(Body::ConnectResponse(ConnectResponse {
            session_id: session_id.clone(),
            accepted: true,
            candidates,
            ..Default::default()
        }))
        .await?;
        let accept = quic::accept(&net.endpoint, Arc::new(config), || slots.hello(desktop()));
        let probe = net.probe(&targets);
        tokio::pin!(accept, probe);
        let mut probing = true;
        let mut bound = false;
        loop {
            tokio::select! {
                biased;
                msg = wire.read() => match msg? {
                    Body::Revoke(r) if r.session_id == session_id => {
                        return Err(Rejected(Reason::Revoked).into());
                    }
                    Body::ConnectRequest(other) => reject(wire, id(&other)?, Reason::DeviceBusy).await?,
                    Body::RelayInfo(info) if info.session_id == session_id && info.side == 1 && !bound => {
                        net.bind_relay(relay.context("no relay address")?, &info).await?;
                        bound = true;
                    }
                    msg => wire.defer(msg)?,
                },
                channel = &mut accept => {
                    let channel = channel?;
                    let peer = channel.connection.remote_address();
                    let relayed = bound && relay.is_some_and(|a| {
                        a.port() == peer.port() && a.ip().to_canonical() == peer.ip().to_canonical()
                    });
                    let path = if relayed { ConnectionPath::Relay } else { ConnectionPath::Direct };
                    return Ok(Link { channel, path, session_id });
                }
                () = &mut probe, if probing => probing = false,
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use desk_proto::v1::VideoCodec;
    #[tokio::test]
    async fn no_reservation_no_handshake_then_stream_and_datagram() -> Result<()> {
        let a = DeviceKey::generate();
        let b = DeviceKey::generate();
        let addr = "127.0.0.1:0".parse()?;
        let server = Network::bind(addr)?;
        let client = Network::bind(addr)?;
        let dest = server.local_addr()?;
        let cc = quic::client_config(&b, a.public_key_bytes())?;
        let premature = client.endpoint.connect_with(cc.clone(), dest, "desk")?;
        assert!(!matches!(
            timeout(Duration::from_millis(200), premature).await,
            Ok(Ok(_))
        ));
        let sc = quic::server_config(&a, b.public_key_bytes())?;
        server.endpoint.set_server_config(Some(sc.clone()));
        let ack = desk_proto::v1::HelloAck {
            ok: true,
            permission: 1,
            codec: VideoCodec::H264 as i32,
            width: 2,
            height: 2,
            desktop_epoch: 1,
            ..Default::default()
        };
        let targets = [dest];
        let (agent, controller) = timeout(Duration::from_secs(3), async {
            tokio::try_join!(
                quic::accept(&server.endpoint, Arc::new(sc), || Ok(ack)),
                quic::dial_direct(&client.endpoint, cc, &targets)
            )
        })
        .await??;
        controller
            .connection
            .send_datagram(bytes::Bytes::from_static(b"\x01test"))?;
        assert_eq!(
            timeout(Duration::from_secs(1), agent.connection.read_datagram())
                .await??
                .as_ref(),
            b"\x01test"
        );
        Ok(())
    }

    // 在真实 UDP 线路中间转发并检查，覆盖两端的握手包和大量短首部数据包。
    #[tokio::test]
    async fn both_directions_keep_the_quic_fixed_bit() -> Result<()> {
        use tokio::net::UdpSocket;
        let agent = Network::bind("[::1]:0".parse()?)?;
        let controller = Network::bind("[::]:0".parse()?)?;
        let proxy = UdpSocket::bind("[::1]:0").await?;
        let target = [proxy.local_addr()?];
        let device = DeviceKey::generate();
        let ephemeral = DeviceKey::generate();
        let sc = quic::server_config(&device, ephemeral.public_key_bytes())?;
        agent.endpoint.set_server_config(Some(sc.clone()));
        let cc = quic::client_config(&ephemeral, device.public_key_bytes())?;
        let ack = HelloAck {
            ok: true,
            permission: 1,
            codec: VideoCodec::H264 as i32,
            width: 800,
            height: 600,
            desktop_epoch: 1,
            ..Default::default()
        };
        let exchange = async {
            let (a, b) = tokio::try_join!(
                quic::accept(&agent.endpoint, Arc::new(sc), || Ok(ack)),
                quic::dial_direct(&controller.endpoint, cc, &target)
            )?;
            for seq in 0..40u8 {
                a.connection.send_datagram(vec![seq].into())?;
                let data = b.connection.read_datagram().await?;
                b.connection.send_datagram(data)?;
                assert_eq!(&a.connection.read_datagram().await?[..], &[seq]);
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::pin!(exchange);
        let mut packet = [0; 2048];
        let mut counts = [[0; 2]; 2];
        let mut app = None;
        timeout(Duration::from_secs(5),async {
            loop {
                tokio::select! {
                    result=&mut exchange=>break result,
                    read=proxy.recv_from(&mut packet)=>{
                        let (n,source)=read?;
                        assert!(n>0 && packet[0]&0x40!=0);
                        let from_agent=source==agent.local_addr()?;
                        counts[from_agent as usize][(packet[0]>>7) as usize]+=1;
                        let dest=if from_agent {app.unwrap()}else{app=Some(source);agent.local_addr()?};
                        proxy.send_to(&packet[..n],dest).await?;
                    }
                }
            }
        }).await??;
        for [short, long] in counts {
            assert!(short >= 40 && long > 0, "short={short} long={long}");
        }
        Ok(())
    }
}
