//! 同一 UDP 端口承载回显、探测、直连与中继。只有 Quinn 的驱动读取 socket。
use std::{
    future::Future,
    io::{self, IoSliceMut},
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, ready},
    time::Duration,
};

use anyhow::{Result, bail, ensure};
use desk_proto::v1::RelayInfo;
use quinn::{
    AsyncUdpSocket, Endpoint, EndpointConfig, TokioRuntime, UdpPoller,
    udp::{RecvMeta, Transmit},
};
use tokio::{net::UdpSocket, sync::broadcast, time::timeout};

type Route = Option<(SocketAddr, u64)>;
type Reply = (SocketAddr, Vec<u8>);

#[derive(Debug)]
struct Socket {
    udp: Arc<UdpSocket>,
    replies: broadcast::Sender<Reply>,
    route: Mutex<Route>,
}

pub struct Network {
    pub(crate) endpoint: Endpoint,
    socket: Arc<Socket>,
}

fn canonical(addr: SocketAddr) -> SocketAddr {
    SocketAddr::new(addr.ip().to_canonical(), addr.port())
}

fn valid(addr: SocketAddr) -> bool {
    let ip = addr.ip().to_canonical();
    addr.port() != 0
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !matches!(ip, IpAddr::V4(v) if v.is_broadcast())
        && !matches!(ip, IpAddr::V6(v) if v.is_unicast_link_local())
}

fn bind_packet(info: &RelayInfo) -> Result<Vec<u8>> {
    ensure!(
        info.side <= 1
            && info.bind_token.len() == 32
            && info.expires_at_ms > 0
            && info.channel_id != 0,
        "invalid relay binding"
    );
    let mut b = vec![3];
    b.extend(info.channel_id.to_be_bytes());
    b.push(info.side as u8);
    b.extend(info.expires_at_ms.to_be_bytes());
    b.extend(&info.bind_token);
    Ok(b)
}

fn payload(data: &[u8], from: SocketAddr, route: Route) -> Option<&[u8]> {
    let packet = match route {
        Some((addr, id)) if canonical(from) == addr => {
            if data.first() != Some(&5) || data.get(1..9)? != id.to_be_bytes() {
                return None;
            }
            &data[9..]
        }
        _ => data,
    };
    (packet.first()? & 0x40 != 0).then_some(packet)
}

impl Socket {
    fn dest(&self, addr: SocketAddr) -> SocketAddr {
        if self.udp.local_addr().is_ok_and(|a| a.is_ipv6()) {
            if let IpAddr::V4(v4) = addr.ip() {
                return SocketAddr::new(v4.to_ipv6_mapped().into(), addr.port());
            }
        }
        addr
    }
}

impl Network {
    pub fn bind(addr: SocketAddr) -> Result<Self> {
        let udp = socket2::Socket::new(
            socket2::Domain::for_address(addr),
            socket2::Type::DGRAM,
            None,
        )?;
        if addr.is_ipv6() && addr.ip().is_unspecified() {
            udp.set_only_v6(false)?;
        }
        udp.set_nonblocking(true)?;
        udp.bind(&addr.into())?;
        let socket = Arc::new(Socket {
            udp: Arc::new(UdpSocket::from_std(udp.into())?),
            replies: broadcast::channel(16).0,
            route: Mutex::new(None),
        });
        let mut config = EndpointConfig::default();
        config.grease_quic_bit(false);
        // 预留之前和会话结束之后没有可接受握手的服务配置。
        let endpoint = Endpoint::new_with_abstract_socket(
            config,
            None,
            socket.clone(),
            Arc::new(TokioRuntime),
        )?;
        Ok(Self { endpoint, socket })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    pub(crate) fn reset(&self) {
        self.endpoint.set_server_config(None);
        *self.socket.route.lock().unwrap() = None;
    }

    async fn exchange<T>(
        &self,
        addr: SocketAddr,
        request: &[u8],
        tries: u8,
        delay: Duration,
        decode: impl Fn(&[u8]) -> Option<T>,
    ) -> Option<T> {
        let mut replies = self.socket.replies.subscribe();
        for _ in 0..tries {
            self.socket
                .udp
                .send_to(request, self.socket.dest(addr))
                .await
                .ok()?;
            let receive = async {
                loop {
                    match replies.recv().await {
                        Ok((from, b)) if from == canonical(addr) => {
                            if let Some(value) = decode(&b) {
                                return value;
                            }
                        }
                        _ => continue,
                    }
                }
            };
            if let Ok(found) = timeout(delay, receive).await {
                return Some(found);
            }
        }
        None
    }

    pub async fn echo(&self, addr: SocketAddr) -> Option<SocketAddr> {
        let mut request = [1u8; 9];
        request[1..].copy_from_slice(&rand::random::<[u8; 8]>());
        self.exchange(addr, &request, 2, Duration::from_secs(1), |b| {
            if b.first() != Some(&2) || b.get(1..9)? != &request[1..] {
                return None;
            }
            let ip = match b.len() {
                15 => IpAddr::from(<[u8; 4]>::try_from(&b[9..13]).ok()?),
                27 => IpAddr::from(<[u8; 16]>::try_from(&b[9..25]).ok()?),
                _ => return None,
            };
            let result = SocketAddr::new(ip, u16::from_be_bytes(b[b.len() - 2..].try_into().ok()?));
            valid(result).then_some(result)
        })
        .await
    }

    pub(crate) async fn bind_relay(&self, addr: SocketAddr, info: &RelayInfo) -> Result<()> {
        let b = bind_packet(info)?;
        self.exchange(addr, &b, 10, Duration::from_millis(250), |reply| {
            (reply.len() == 9 && reply[0] == 4 && reply[1..] == b[1..9]).then_some(())
        })
        .await
        .ok_or_else(|| anyhow::anyhow!("relay binding timeout"))?;
        *self.socket.route.lock().unwrap() = Some((canonical(addr), info.channel_id));
        Ok(())
    }

    pub(crate) async fn candidates(&self, relay: Option<SocketAddr>) -> Result<Vec<String>> {
        let local = self.local_addr()?;
        let mut list = vec![];
        if let Some(addr) = relay {
            if let Some(observed) = self.echo(addr).await {
                list.push(observed.to_string())
            }
        }
        let ips = if local.ip().is_unspecified() {
            if_addrs::get_if_addrs()?
                .into_iter()
                .filter(|i| !i.is_loopback())
                .map(|i| i.ip())
                .collect()
        } else {
            vec![local.ip()]
        };
        for ip in ips {
            let addr = SocketAddr::new(ip, local.port());
            if valid(addr) && (local.is_ipv6() || ip.is_ipv4()) && !list.contains(&addr.to_string())
            {
                list.push(addr.to_string());
                if list.len() == 32 {
                    break;
                }
            }
        }
        Ok(list)
    }

    pub(crate) fn peers(&self, list: &[String]) -> Result<Vec<SocketAddr>> {
        ensure!(list.len() <= 32, "too many candidates");
        let local = self.local_addr()?;
        let mut out = Vec::new();
        for value in list {
            let addr = canonical(value.parse()?);
            if !valid(addr) {
                bail!("invalid candidate");
            }
            if (local.is_ipv6() || addr.is_ipv4()) && !out.contains(&addr) {
                out.push(addr);
            }
        }
        Ok(out)
    }

    pub(crate) async fn probe(&self, peers: &[SocketAddr]) {
        for _ in 0..25 {
            for &addr in peers {
                let _ = self.socket.udp.send_to(&[0], self.socket.dest(addr)).await;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

struct Writable {
    udp: Arc<UdpSocket>,
    wait: Option<Pin<Box<dyn Future<Output = io::Result<()>> + Send + Sync>>>,
}

impl std::fmt::Debug for Writable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UDP writable")
    }
}
impl UdpPoller for Writable {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let wait = this.wait.get_or_insert_with(|| {
            let udp = this.udp.clone();
            Box::pin(async move { udp.writable().await })
        });
        let result = ready!(wait.as_mut().poll(cx));
        this.wait = None;
        Poll::Ready(result)
    }
}

impl AsyncUdpSocket for Socket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Writable {
            udp: self.udp.clone(),
            wait: None,
        })
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.udp.local_addr()
    }
    fn try_send(&self, tx: &Transmit<'_>) -> io::Result<()> {
        let bytes = tx.contents;
        // 包括握手和短首部。不能把去掉固定位的 QUIC 包送到线路上。
        debug_assert!(bytes.first().is_some_and(|b| b & 0x40 != 0));
        let route = *self.route.lock().unwrap();
        if let Some((relay, id)) = route {
            if canonical(tx.destination) == relay {
                let mut packet = Vec::with_capacity(bytes.len() + 9);
                packet.push(5);
                packet.extend(id.to_be_bytes());
                packet.extend(bytes);
                return self.udp.try_send_to(&packet, tx.destination).map(|_| ());
            }
        }
        self.udp.try_send_to(bytes, tx.destination).map(|_| ())
    }
    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut data = [0; 2048];
        for _ in 0..32 {
            let mut buf = tokio::io::ReadBuf::new(&mut data);
            let from = match ready!(self.udp.poll_recv_from(cx, &mut buf)) {
                Ok(addr) => addr,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionRefused
                    ) =>
                {
                    continue;
                }
                Err(e) => return Poll::Ready(Err(e)),
            };
            let raw = buf.filled();
            if matches!(raw.first(), Some(2 | 4)) && raw.len() <= 27 {
                let _ = self.replies.send((canonical(from), raw.to_vec()));
                continue;
            }
            if let Some(b) = payload(raw, from, *self.route.lock().unwrap()) {
                if b.len() > bufs[0].len() {
                    continue;
                }
                bufs[0][..b.len()].copy_from_slice(b);
                meta[0] = RecvMeta {
                    addr: from,
                    len: b.len(),
                    stride: b.len(),
                    ecn: None,
                    dst_ip: None,
                };
                return Poll::Ready(Ok(1));
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn echo_ignores_wrong_source_transaction_and_length() {
        let n = Network::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let service = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = service.local_addr().unwrap();
        let spoof = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let answer = async {
            let mut packet = [0; 15];
            let (len, peer) = service.recv_from(&mut packet).await.unwrap();
            assert_eq!(len, 9);
            assert_eq!(packet[0], 1);
            packet[0] = 2;
            packet[9..].copy_from_slice(&[192, 0, 2, 12, 1, 2]);
            spoof.send_to(&packet, peer).await.unwrap();
            service.send_to(&packet[..14], peer).await.unwrap();
            packet[1] ^= 1;
            service.send_to(&packet, peer).await.unwrap();
            packet[1] ^= 1;
            packet[9..].copy_from_slice(&[192, 0, 2, 1, 1, 2]);
            service.send_to(&packet, peer).await.unwrap();
        };
        let (found, ()) = tokio::join!(n.echo(addr), answer);
        assert_eq!(found, Some("192.0.2.1:258".parse().unwrap()));
    }

    #[test]
    fn binding_and_relay_packets() {
        let info = RelayInfo {
            channel_id: 1,
            side: 1,
            expires_at_ms: 42,
            bind_token: vec![4; 32],
            ..Default::default()
        };
        let bytes = bind_packet(&info).unwrap();
        assert_eq!(bytes.len(), 50);
        assert_eq!(
            &bytes[..18],
            &[3, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 42]
        );
        let addr = "127.0.0.1:55".parse().unwrap();
        let route = Some((addr, 1));
        let data = [5, 0, 0, 0, 0, 0, 0, 0, 1, 0x40];
        assert_eq!(payload(&data, addr, route), Some(&data[9..]));
        assert_eq!(payload(&data, addr, Some((addr, 2))), None);
        assert_eq!(payload(&data, "127.0.0.1:77".parse().unwrap(), route), None);
        assert_eq!(payload(&data, addr, None), None);
        assert_eq!(payload(&[0x40], addr, route), None);
        assert_eq!(payload(&[0x40], addr, None), Some(&[0x40][..]));
    }
}
