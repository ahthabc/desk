//! 只供 desk-smoke 创建的一次性测试身份使用。配置经 stdin 传递，绝不输出凭据。
use anyhow::{Result, bail, ensure};
use desk_auth::{DeviceKey, TicketVerifier, TrustedKey};
use desk_net::{Desktop, Device, Link, Network, Offer, signal::Signal};
use desk_proto::v1::{signal_message::Body, *};
use std::{collections::HashMap, env, io, sync::Arc, time::Duration};
use tokio::time::timeout;

type Config = HashMap<String, String>;

fn key(hex: &str) -> Result<[u8; 32]> {
    hex::decode(hex)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("expected a 32-byte test key"))
}

fn test_signal(cfg: &Config) -> Result<Signal> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(hex::decode(&cfg["cert"])?.into())?;
    // 和 desk-net 使用同一个 rustls 后端。
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Signal::new(&cfg["origin"], Some(Arc::new(tls)))
}

async fn agent(
    net: Network,
    local: DeviceKey,
    cfg: &Config,
    signal: &Signal,
) -> Result<ConnectionPath> {
    let id = &cfg["device_id"];
    let signer = TrustedKey::from_bytes(&cfg["key_id"], &key(&cfg["ticket_public_key"])?)?;
    let mut device = Device::new(net, local, TicketVerifier::new(id, vec![signer]));
    let (mut wire, auth) = device
        .authenticate(signal, id, SessionReport::default())
        .await?;
    ensure!(auth.device_state() == DeviceState::Active);
    ensure!(matches!(wire.recv().await?,Body::SessionVerdict(v) if v.verdicts.is_empty()));
    println!("READY");
    let Body::ConnectRequest(req) = wire.recv().await? else {
        bail!("missing ConnectRequest")
    };
    let desktop = || {
        Ok(Desktop {
            session: 1,
            worker: 1,
            codec: VideoCodec::H264,
            width: 800,
            height: 600,
        })
    };
    let direct = env::var_os("DESK_SMOKE_NO_DIRECT").is_none();
    let link = device.accept(&mut wire, req, desktop, |_| direct).await?;
    exchange(link, false).await
}

async fn controller(
    net: Network,
    local: DeviceKey,
    cfg: &Config,
    signal: &Signal,
) -> Result<ConnectionPath> {
    let offer = Offer {
        session_id: cfg["session_id"].clone(),
        device_key: key(&cfg["device_public_key"])?,
        ticket: SignedTicket {
            ticket: hex::decode(&cfg["ticket"])?,
            signature: hex::decode(&cfg["signature"])?,
        },
        relay_addr: cfg["relay_addr"].clone(),
    };
    let link = net
        .connect(signal, cfg["access_token"].clone(), &local, offer, &|_| {})
        .await?;
    exchange(link, true).await
}

async fn exchange(link: Link, controller: bool) -> Result<ConnectionPath> {
    let channel = link.channel;
    ensure!(channel.ack.permission() == Permission::Control && channel.ack.desktop_epoch == 1);
    // 握手后的流与数据报双向验证。末尾等待可靠流完成，避免进程先退出。
    let conn = channel.connection;
    if controller {
        conn.send_datagram(bytes::Bytes::from_static(b"\x01ping"))?;
        ensure!(conn.read_datagram().await?.as_ref() == b"\x01pong");
        let mut tx = conn.open_uni().await?;
        tx.write_all(b"done").await?;
        tx.finish()?;
        ensure!(tx.stopped().await?.is_none());
        conn.close(0u32.into(), b"ok");
    } else {
        ensure!(conn.read_datagram().await?.as_ref() == b"\x01ping");
        conn.send_datagram(bytes::Bytes::from_static(b"\x01pong"))?;
        ensure!(conn.accept_uni().await?.read_to_end(8).await? == b"done");
        // 给可靠流留下发送最终 ACK 的机会。对端进程退出时最后的 CLOSE 可能丢失。
        let _ = timeout(Duration::from_millis(500), conn.closed()).await;
    }
    Ok(link.path)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let cfg: Config = serde_json::from_reader(io::stdin())?;
    let signal = test_signal(&cfg)?;
    let local = DeviceKey::from_seed(key(&cfg["seed"])?);
    let bind = if env::var_os("DESK_NAT").is_some() {
        "0.0.0.0:0"
    } else {
        "127.0.0.1:0"
    };
    let net = Network::bind(bind.parse()?)?;
    let path = timeout(Duration::from_secs(39), async {
        match env::args().nth(1).as_deref() {
            Some("agent") => agent(net, local, &cfg, &signal).await,
            Some("controller") => controller(net, local, &cfg, &signal).await,
            _ => bail!("expected peer role"),
        }
    })
    .await??;
    println!(
        "PATH {}",
        match path {
            ConnectionPath::Direct => "direct",
            ConnectionPath::Relay => "relay",
            _ => bail!("missing path"),
        }
    );
    Ok(())
}
