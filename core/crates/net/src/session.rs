//! 一次组网的两个角色。上层负责登录、签票和会话期间的授权、审计。
use anyhow::{Context, Result, bail, ensure};
use desk_auth::{DeviceKey, TicketVerifier};
use desk_proto::{
    prost::Message,
    v1::{signal_message::Body, *},
};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::time::{Instant, Interval, timeout, timeout_at};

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
    /// `progress` is told each step that was reached, by a fixed label, so a
    /// failed attempt can say how far it got.
    pub async fn connect(
        self,
        signal: &Signal,
        token: String,
        key: &DeviceKey,
        offer: Offer,
        progress: &(dyn Fn(&'static str) + Sync),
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
            progress("requested");
            let Body::ConnectResponse(response) = wire.recv().await? else {
                bail!("missing ConnectResponse")
            };
            ensure!(response.session_id == offer.session_id, "wrong session");
            if !response.accepted {
                return Err(Rejected(response.reason()).into());
            }
            progress("accepted");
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
                        progress("relay_requested");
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
                        progress("relay_granted");
                        self.bind_relay(addr, &info).await?;
                        progress("relay_bound");
                        (
                            quic::dial(&self.endpoint, config, &[addr]).await?,
                            ConnectionPath::Relay,
                        )
                    }
                    Err(e) => return Err(e),
                };
            progress("channel");
            Ok(Link {
                channel,
                path,
                session_id: offer.session_id,
            })
        })
        .await?
    }
}

/// What a verified ticket names, before the reservation consumes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketTarget {
    pub user_id: String,
    pub session_id: String,
    pub issued_at_ms: i64,
    pub desktop_id: String,
    /// Signed permission to operate the console's secure desktops, design 5.2.
    /// Only a control ticket bound to a desktop can carry it.
    pub secure_desktop: bool,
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

/// 握手占用信令连接时，仍由上层维护唯一的审计队列和授权确认时间。
pub enum HandshakeNotice {
    Event(SessionEvent),
    Ack(SessionEventAck),
    Confirmed(Instant),
}

/// 取消握手 future 也会撤下服务配置并释放未建立的名额。
struct Pending<'a> {
    device: &'a mut Device,
    reports: Option<&'a mut Interval>,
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

    /// Verify before choosing a local worker. Reservation rechecks time and consumes the ticket.
    pub fn verified_target(&self, req: &ConnectRequest) -> Result<TicketTarget, Reason> {
        let (base, at) = self.clock.ok_or(Reason::TicketInvalid)?;
        let now = base.saturating_add(at.elapsed().as_millis() as i64);
        self.slots
            .verifier
            .check(req.ticket.as_ref().ok_or(Reason::TicketInvalid)?, now)
            .map(|ticket| TicketTarget {
                user_id: ticket.user_id,
                session_id: ticket.session_id,
                issued_at_ms: ticket.issued_at_ms,
                desktop_id: ticket.desktop_id,
                secure_desktop: ticket.secure_desktop,
            })
            .map_err(|_| Reason::TicketInvalid)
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
        self.accept_notified(wire, req, desktop, advertise, None, |_| None)
            .await
            .map(|(link, _)| link)
    }

    /// 与已建立会话共享报告时钟、审计 FIFO。回调返回下一个待发送的事件。
    /// 仅在握手成功后返回已验签票据上的主控账号，供被控端本地显示。
    pub async fn accept_notified(
        &mut self,
        wire: &mut Wire,
        req: ConnectRequest,
        desktop: impl Fn() -> Result<Desktop, Reason>,
        advertise: impl Fn(&str) -> bool,
        reports: Option<&mut Interval>,
        mut notify: impl FnMut(HandshakeNotice) -> Option<SessionEvent>,
    ) -> Result<(Link, String)> {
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
        let username =
            if ticket.username.trim().is_empty() || ticket.username.chars().any(char::is_control) {
                ticket.user_id.clone()
            } else {
                ticket.username.clone()
            };
        let mut pending = Pending {
            device: self,
            reports,
            committed: false,
        };
        if let Some(event) = notify(HandshakeNotice::Event(SessionEvent {
            session_id: ticket.session_id.clone(),
            r#type: SessionEventType::Reserved as i32,
            at_ms: now,
            ..Default::default()
        })) {
            wire.send(Body::SessionEvent(event)).await?;
        }
        let link = match timeout_at(
            deadline,
            pending.establish(wire, req, ticket, desktop, advertise, notify),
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
        Ok((link, username))
    }
}

/// 握手尚未选出通道时也要及时处理授权和审计，不能把拒绝延迟到媒体启动之后。
async fn reservation_signal(
    wire: &mut Wire,
    session_id: &str,
    msg: Body,
    (base, at): (i64, Instant),
    process_acks: bool,
    notify: &mut impl FnMut(HandshakeNotice) -> Option<SessionEvent>,
) -> Result<()> {
    let next = match msg {
        Body::Revoke(r) if r.session_id == session_id => {
            return Err(Rejected(Reason::Revoked).into());
        }
        Body::ConnectRequest(other) => {
            let other = id(&other)?;
            // 重复请求不可把预留中的原会话写成失败。先排队再写信令，写失败也可以补报。
            let event = if other != session_id {
                notify(HandshakeNotice::Event(SessionEvent {
                    session_id: other.clone(),
                    r#type: SessionEventType::Failed as _,
                    reason: Reason::DeviceBusy as _,
                    at_ms: base.saturating_add(at.elapsed().as_millis() as i64),
                    ..Default::default()
                }))
            } else {
                None
            };
            reject(wire, other, Reason::DeviceBusy).await?;
            event
        }
        Body::SessionEventAck(ack) if process_acks => notify(HandshakeNotice::Ack(ack)),
        Body::SessionVerdict(answer)
            if answer.verdicts.iter().any(|v| v.session_id == session_id) =>
        {
            for v in answer
                .verdicts
                .iter()
                .filter(|v| v.session_id == session_id)
            {
                if !v.proceed || v.reason != 0 {
                    let reason = match v.reason() {
                        Reason::Unspecified => Reason::NotAuthorized,
                        r => r,
                    };
                    return Err(Rejected(reason).into());
                }
            }
            notify(HandshakeNotice::Confirmed(Instant::now()))
        }
        msg => return wire.defer(msg),
    };
    if let Some(e) = next {
        wire.send(Body::SessionEvent(e)).await?;
    }
    Ok(())
}

impl Pending<'_> {
    async fn establish(
        &mut self,
        wire: &mut Wire,
        req: ConnectRequest,
        ticket: SessionTicket,
        desktop: impl Fn() -> Result<Desktop, Reason>,
        advertise: impl Fn(&str) -> bool,
        mut notify: impl FnMut(HandshakeNotice) -> Option<SessionEvent>,
    ) -> Result<Link> {
        let clock = self.device.clock.context("missing device clock")?;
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
        let mut online = true;
        loop {
            tokio::select! {
                biased;
                _ = async {self.reports.as_mut().unwrap().tick().await}, if online && self.reports.is_some() => {
                    let report = SessionReport {
                        sessions: vec![ReportedSession {
                            session_id: session_id.clone(),
                            state: ReportedState::Reserved as _,
                        }],
                    };
                    online = wire.send(Body::SessionReport(report)).await.is_ok();
                }
                msg = wire.read(), if online => match msg {
                    // 已经交换候选地址，信令丢失不应中止正在进行的直连。
                    Err(_) => {
                        online = false;
                    }
                    Ok(Body::RelayInfo(info))
                        if info.session_id == session_id && info.side == 1 && !bound =>
                    {
                        net.bind_relay(relay.context("no relay address")?, &info)
                            .await?;
                        bound = true;
                    }
                    Ok(msg) => {
                        reservation_signal(
                            wire,
                            &session_id,
                            msg,
                            clock,
                            self.reports.is_some(),
                            &mut notify,
                        )
                        .await?
                    }
                },
                channel = &mut accept => {
                    let channel = channel?;
                    let peer = channel.connection.remote_address();
                    let relayed = bound
                        && relay.is_some_and(|a| {
                            a.port() == peer.port()
                                && a.ip().to_canonical() == peer.ip().to_canonical()
                        });
                    let path = if relayed {
                        ConnectionPath::Relay
                    } else {
                        ConnectionPath::Direct
                    };
                    return Ok(Link {
                        channel,
                        path,
                        session_id,
                    });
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
        timeout(Duration::from_secs(5), async {
            loop {
                tokio::select! {
                    result = &mut exchange => break result,
                    read = proxy.recv_from(&mut packet) => {
                        let (n, source) = read?;
                        assert!(n > 0 && packet[0] & 0x40 != 0);
                        let from_agent = source == agent.local_addr()?;
                        counts[from_agent as usize][(packet[0] >> 7) as usize] += 1;
                        let dest = if from_agent {
                            app.unwrap()
                        } else {
                            app = Some(source);
                            agent.local_addr()?
                        };
                        proxy.send_to(&packet[..n], dest).await?;
                    }
                }
            }
        })
        .await??;
        for [short, long] in counts {
            assert!(short >= 40 && long > 0, "short={short} long={long}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn handshake_reports_reserved_audits_busy_and_stops_on_denial() -> Result<()> {
        use crate::reservation::tests::{desk, reservations, ticket};
        let (mut wire, mut server) = crate::signal::wire_pair().await?;
        let mut device = Device {
            network: Network::bind("127.0.0.1:0".parse()?)?,
            key: DeviceKey::generate(),
            slots: reservations(),
            clock: Some((1, Instant::now())),
            active: None,
        };
        let request = |n| ConnectRequest {
            ticket: Some(ticket(n, "u", "")),
            ..Default::default()
        };
        let mut events = vec![];
        let mut acks = vec![];
        let mut confirmations = vec![];
        let mut reports = tokio::time::interval(Duration::from_secs(30));
        let pending = device.accept_notified(
            &mut wire,
            request(1),
            || Ok(desk(1)),
            |_| true,
            Some(&mut reports),
            |notice| match notice {
                HandshakeNotice::Event(e) => {
                    events.push(e.clone());
                    Some(e)
                }
                HandshakeNotice::Ack(a) => {
                    acks.push(a);
                    None
                }
                HandshakeNotice::Confirmed(when) => {
                    confirmations.push(when);
                    None
                }
            },
        );
        let control = async {
            ensure!(
                matches!(server.recv().await?,Body::SessionEvent(e) if e.r#type()==SessionEventType::Reserved)
            );
            ensure!(matches!(server.recv().await?,Body::ConnectResponse(r) if r.accepted));
            ensure!(
                matches!(server.recv().await?,Body::SessionReport(r) if r.sessions.len()==1&&r.sessions[0].state()==ReportedState::Reserved&&r.sessions[0].session_id=="1")
            );
            server
                .send(Body::SessionEventAck(SessionEventAck {
                    session_id: "1".into(),
                    r#type: SessionEventType::Reserved as _,
                    ..Default::default()
                }))
                .await?;
            for session_id in ["other", "1"] {
                server
                    .send(Body::SessionVerdict(SessionVerdict {
                        verdicts: vec![Verdict {
                            session_id: session_id.into(),
                            proceed: true,
                            reason: 0,
                        }],
                    }))
                    .await?;
            }
            server.send(Body::ConnectRequest(request(2))).await?;
            ensure!(
                matches!(server.recv().await?,Body::ConnectResponse(r) if r.session_id=="2"&&r.reason()==Reason::DeviceBusy)
            );
            ensure!(
                matches!(server.recv().await?,Body::SessionEvent(e) if e.session_id=="2"&&e.reason()==Reason::DeviceBusy)
            );
            server
                .send(Body::SessionVerdict(SessionVerdict {
                    verdicts: vec![Verdict {
                        session_id: "1".into(),
                        reason: Reason::Revoked as _,
                        proceed: false,
                    }],
                }))
                .await?;
            Ok::<_, anyhow::Error>(())
        };
        let (result, c) = timeout(Duration::from_secs(2), async {
            tokio::join!(pending, control)
        })
        .await?;
        c?;
        assert!(matches!(
            result.err().unwrap().downcast_ref::<Rejected>(),
            Some(Rejected(Reason::Revoked))
        ));
        assert_eq!(events.len(), 2);
        assert_eq!(acks.len(), 1);
        assert_eq!(confirmations.len(), 1);
        Ok(())
    }
}
