//! 只供 desk-smoke 创建的一次性测试身份使用。配置经 stdin 传递，绝不输出凭据。
use anyhow::{Result, bail, ensure};
use desk_auth::{DeviceKey, TicketVerifier, TrustedKey};
use desk_net::{Desktop, Device, Network, Offer, signal::Signal};
use desk_proto::v1::*;
use std::{collections::HashMap, env, io, sync::Arc, time::Duration};
use tokio::time::timeout;

#[path = "desktop/motion.rs"]
mod motion;

type Config = HashMap<String, String>;

fn key(hex: &str) -> Result<[u8; 32]> {
    hex::decode(hex)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("expected a 32-byte test key"))
}

fn read_config() -> Result<Config> {
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(serde_json::from_str(&line)?)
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

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let cfg = read_config()?;
    let signal = test_signal(&cfg)?;
    let local = DeviceKey::from_seed(key(&cfg["seed"])?);
    let bind = "127.0.0.1:0";
    let net = Network::bind(bind.parse()?)?;
    let limit = if cfg["mode"] == "offline-timeout" {
        210
    } else if cfg["mode"] == "motion" {
        90
    } else {
        39
    };
    let path = timeout(Duration::from_secs(limit), async {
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
use desk_codec::{Encoded, Pixels, Vp9Encoder};
use desk_proto::{prost::Message, v1::input_event::Event};
use desk_session::{Backend, Command, Controller, Update, run_device};
use std::{sync::Mutex, time::Instant};
use tokio::sync::mpsc;
#[derive(Default)]
struct State {
    ready: bool,
    started: bool,
    stopped: bool,
    paused: bool,
    locked_until: Option<Instant>,
    last_action: Option<Instant>,
    stopped_at: Option<Instant>,
    epoch: u32,
    inputs: Vec<InputEvent>,
    tx: Option<mpsc::Sender<(u32, Encoded)>>,
    encoder: Option<Vp9Encoder>,
    motion: Option<mpsc::Sender<Command>>,
    sent: Option<u8>,
}
struct Fake {
    select_desktop: bool,
    state: Arc<Mutex<State>>,
    mode: String,
    ack: mpsc::UnboundedSender<(SessionEvent, i32)>,
}
impl Backend for Fake {
    fn noted(&self, text: String) {
        if text.starts_with("video ") {
            eprintln!("{text}");
        }
    }

    fn signal(&self, status: Option<DeviceState>) {
        let mut s = self.state.lock().unwrap();
        if status == Some(DeviceState::Active) && !s.ready {
            s.ready = true;
            println!("READY");
        } else if self.mode.starts_with("offline-") {
            match status {
                None => println!("OFFLINE"),
                Some(DeviceState::Active) => println!("REAUTHENTICATED"),
                _ => {}
            }
        }
    }
    fn advertise(&self, _: &str) -> bool {
        self.mode != "relay"
    }
    fn acknowledged(&self, e: &SessionEvent, r: i32) {
        let _ = self.ack.send((e.clone(), r));
    }
    fn desktop(&self) -> Result<Desktop, Reason> {
        let s = self.state.lock().unwrap();
        if s.locked_until.is_some_and(|t| Instant::now() < t) {
            return Err(Reason::DesktopUnavailable);
        }
        let session = if self.mode == "switch" && !s.inputs.is_empty() {
            2
        } else {
            1
        };
        Ok(Desktop {
            session,
            worker: 1,
            codec: VideoCodec::Vp9,
            width: if self.mode == "motion" {
                motion::WIDTH
            } else {
                320
            },
            height: if self.mode == "motion" {
                motion::HEIGHT
            } else {
                180
            },
        })
    }
    async fn initial_desktop(&self, target: &str) -> Result<Desktop, Reason> {
        if self.select_desktop && target != "b".repeat(32)
            || !self.select_desktop && !target.is_empty()
        {
            return Err(Reason::LocalSessionChanged);
        }
        self.desktop()
    }
    fn status(&self) -> AgentStatus {
        let err = self.desktop().err();
        AgentStatus {
            windows_desktops: if self.select_desktop {
                vec![
                    WindowsDesktop {
                        id: "a".repeat(32),
                        session_number: 3,
                        transport: "console".into(),
                        locked: false,
                        can_request_sas: false,
                        logon_screen: false,
                    },
                    WindowsDesktop {
                        id: "b".repeat(32),
                        session_number: 1,
                        transport: "rdp".into(),
                        locked: false,
                        can_request_sas: false,
                        logon_screen: false,
                    },
                ]
            } else {
                vec![]
            },
            desktop_available: err.is_none(),
            unavailable_reason: err.unwrap_or_default() as i32,
            ..Default::default()
        }
    }
    fn instance(&self) -> Option<(u64, u64)> {
        Some((1, 1))
    }
    fn subscribe(&self) -> mpsc::Receiver<(u32, Encoded)> {
        let (tx, rx) = mpsc::channel(4);
        self.state.lock().unwrap().tx = Some(tx);
        rx
    }
    fn command(&self, cmd: Command) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if self.mode == "offline-timeout"
            && matches!(cmd, Command::Capture { .. } | Command::Input(_))
        {
            s.last_action = Some(Instant::now());
        }
        match cmd {
            Command::Start { epoch, desktop, .. } => {
                ensure!(desktop.session == 1 && desktop.worker == 1);
                s.epoch = epoch;
                s.started = true;
                s.stopped = false;
                if self.mode != "motion" {
                    s.encoder = Some(Vp9Encoder::new(320, 180)?);
                }
            }
            Command::Stop => {
                s.stopped = true;
                s.stopped_at = Some(Instant::now());
                s.motion = None;
                s.encoder = None;
            }
            Command::Pause => {
                s.paused = true;
                s.encoder = None;
            }
            Command::Input(e) => {
                ensure!(s.encoder.is_some() && e.desktop_epoch == s.epoch);
                s.inputs.push(e);
                if self.mode == "pause-revoke" {
                    s.locked_until = Some(Instant::now() + Duration::from_secs(60));
                }
                if self.mode == "pause" && s.epoch == 1 {
                    s.locked_until = Some(Instant::now() + Duration::from_millis(250));
                }
            }
            Command::Capture {
                force,
                bitrate,
                fps,
                epoch,
            } => {
                ensure!(s.epoch == epoch);
                if self.mode == "motion" {
                    if s.motion.is_none() {
                        s.motion = Some(motion::start(s.tx.as_ref().unwrap().clone())?);
                    }
                    return match s.motion.as_ref().unwrap().try_send(cmd) {
                        Ok(()) => Ok(()),
                        Err(mpsc::error::TrySendError::Full(_)) if !force => Ok(()),
                        Err(e) => Err(e.into()),
                    };
                }
                let value = if s.inputs.len() < 2 { 24u8 } else { 204 };
                if !force && s.sent == Some(value) {
                    return Ok(());
                }
                let raw = Pixels {
                    width: 320,
                    height: 180,
                    bgra: [value, value, value, 255].repeat(320 * 180),
                };
                let encoded = s
                    .encoder
                    .as_mut()
                    .unwrap()
                    .encode(&raw, force, bitrate, fps)?;
                s.tx.as_ref().unwrap().try_send((epoch, encoded))?;
                s.sent = Some(value);
            }
        }
        Ok(())
    }
}
async fn agent(
    net: Network,
    local: DeviceKey,
    cfg: &Config,
    signal: &Signal,
) -> Result<ConnectionPath> {
    let id = cfg["device_id"].clone();
    let trusted = TrustedKey::from_bytes(&cfg["key_id"], &key(&cfg["ticket_public_key"])?)?;
    let device = Device::new(net, local, TicketVerifier::new(&id, vec![trusted]));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let state = Arc::new(Mutex::new(State::default()));
    let fake = Fake {
        select_desktop: cfg.contains_key("select_desktop"),
        state: state.clone(),
        ack: tx,
        mode: cfg["mode"].clone(),
    };
    let collect = async {
        let mut path = ConnectionPath::Unspecified;
        let rounds = if cfg["mode"] == "reconnect" { 2 } else { 1 };
        for round in 0..rounds {
            let mut reserved = 0;
            for ty in [
                SessionEventType::Reserved,
                SessionEventType::Established,
                SessionEventType::Ended,
            ] {
                let (event, reason) = rx.recv().await.unwrap();
                ensure!(
                    reason == 0 && event.r#type() == ty,
                    "event rejected or mismatched"
                );
                if ty == SessionEventType::Reserved {
                    reserved = event.at_ms;
                }
                if ty == SessionEventType::Established {
                    path = event.path();
                    if cfg["mode"].starts_with("offline-") {
                        println!("ESTABLISHED");
                    }
                }
                if ty == SessionEventType::Ended && cfg["mode"] == "offline-timeout" {
                    ensure!(event.reason() == Reason::AuthConfirmTimeout);
                    // 首次 30 秒报告前已断线，预留即最后确认。分别检查媒体操作和退出通知的时间。
                    let s = state.lock().unwrap();
                    let idle = s.stopped_at.unwrap().duration_since(s.last_action.unwrap());
                    let last_ms = event.at_ms - reserved - idle.as_millis() as i64;
                    eprintln!(
                        "offline-timeout: last capture/input at {last_ms} ms after reservation"
                    );
                    ensure!(
                        last_ms < 120_000,
                        "desktop action after authorization expired"
                    );
                }
            }
            if round == 0 && rounds == 2 {
                ensure!(state.lock().unwrap().stopped);
                println!("ENDED");
            }
        }
        let s = state.lock().unwrap();
        ensure!(s.started && s.stopped);
        match cfg["mode"].as_str() {
            "view" | "revoke" | "disable" | "delete-policy" | "remove-member" => {
                ensure!(s.inputs.is_empty())
            }
            "pause-revoke" => ensure!(s.paused && s.epoch == 1 && s.inputs.len() == 1),
            "pause" => ensure!(s.paused && s.epoch == 2 && s.inputs.len() == 1),
            "switch" => ensure!(s.inputs.len() == 1),
            "motion" => ensure!(s.inputs.is_empty()),
            _ => {
                ensure!(s.inputs.len() == 2);
                ensure!(
                    s.inputs[0].event == Some(test_key(true))
                        && s.inputs[1].event == Some(test_key(false))
                );
            }
        }
        Ok(path)
    };
    tokio::select! {
        res=run_device(device,signal.clone(),id,fake)=>{res?;bail!("device exited")},
        res=collect=>res,
    }
}
fn test_key(down: bool) -> Event {
    Event::Key(KeyEvent {
        down,
        usb_hid_usage: 4,
    })
}
async fn next_frame(c: &mut Controller, value: u8, epoch: u32) -> Result<()> {
    let Update::Frame(h, p) = c.next().await? else {
        bail!("expected a video frame")
    };
    ensure!(
        h.desktop_epoch == epoch
            && p.width == 320
            && p.height == 180
            && p.bgra[0].abs_diff(value) < 10,
        "wrong test pattern"
    );
    Ok(())
}
fn offer_from(cfg: &Config) -> Result<Offer> {
    Ok(Offer {
        session_id: cfg["session_id"].clone(),
        device_key: key(&cfg["device_public_key"])?,
        ticket: SignedTicket {
            ticket: hex::decode(&cfg["ticket"])?,
            signature: hex::decode(&cfg["signature"])?,
        },
        relay_addr: cfg["relay_addr"].clone(),
    })
}
async fn controller(
    net: Network,
    local: DeviceKey,
    cfg: &Config,
    signal: &Signal,
) -> Result<ConnectionPath> {
    let offer = offer_from(cfg)?;
    let link = net
        .connect(signal, cfg["access_token"].clone(), &local, offer, &|_| {})
        .await?;
    let path = link.path;
    let conn = link.channel.connection.clone();
    let mut controller = Controller::new(link)?;
    next_frame(&mut controller, 24, 1).await?;
    let mode = cfg["mode"].as_str();
    if mode == "reconnect" {
        conn.close(0u32.into(), b"test interruption");
        ensure!(matches!(
            controller.next().await?,
            Update::End(Reason::ChannelLost)
        ));
        controller = controller
            .reconnect(signal, |original, public| async move {
                println!("RECONNECT {original} {}", hex::encode(public));
                let cfg2 = tokio::task::spawn_blocking(read_config).await??;
                let offer = offer_from(&cfg2)?;
                let net = Network::bind("127.0.0.1:0".parse()?)?;
                Ok((net, cfg["access_token"].clone(), offer))
            })
            .await?;
        next_frame(&mut controller, 24, 1).await?;
    }
    let mut untrusted = None;
    let expected = match mode {
        "offline-recover" | "offline-timeout" => {
            println!("FIRST_FRAME");
            // Go 侧已切断设备 WSS 并禁用账号。用输入导致的帧变化证实直连仍可用。
            let resume = tokio::task::spawn_blocking(read_config).await??;
            ensure!(resume["status"] == "disabled");
            controller.input(test_key(true)).await?;
            controller.focus_lost().await?;
            next_frame(&mut controller, 204, 1).await?;
            println!("DIRECT_ACTIVE");
            if mode == "offline-timeout" {
                Reason::AuthConfirmTimeout
            } else {
                Reason::Revoked
            }
        }
        "revoke" | "disable" | "delete-policy" | "remove-member" => {
            println!("FIRST_FRAME");
            Reason::Revoked
        }
        "view" => {
            ensure!(controller.input(test_key(true)).await.is_err());
            // 只对合成桌面发送原始事件，验证被控端独立检查票据。
            let mut stream = conn.open_uni().await?;
            stream
                .write_all(
                    &StreamHeader {
                        service: Service::Input as i32,
                    }
                    .encode_length_delimited_to_vec(),
                )
                .await?;
            stream
                .write_all(
                    &InputEvent {
                        desktop_epoch: 1,
                        event: Some(test_key(true)),
                    }
                    .encode_length_delimited_to_vec(),
                )
                .await?;
            untrusted = Some(stream);
            controller.keyframe().await?;
            next_frame(&mut controller, 24, 1).await?;
            controller.bye().await?;
            Reason::Bye
        }
        "switch" => {
            controller.input(test_key(true)).await?;
            Reason::LocalSessionChanged
        }
        "pause-revoke" => {
            controller.input(test_key(true)).await?;
            ensure!(matches!(controller.next().await?,Update::Desktop(s) if !s.available));
            ensure!(controller.input(test_key(true)).await.is_err());
            println!("PAUSED");
            Reason::Revoked
        }
        "pause" => {
            controller.input(test_key(true)).await?;
            ensure!(matches!(controller.next().await?,Update::Desktop(s) if !s.available));
            ensure!(controller.input(test_key(true)).await.is_err());
            ensure!(
                matches!(controller.next().await?,Update::Desktop(s) if s.available && s.desktop_epoch==2)
            );
            next_frame(&mut controller, 24, 2).await?;
            controller.bye().await?;
            Reason::Bye
        }
        _ => {
            controller.input(test_key(true)).await?;
            controller.focus_lost().await?;
            next_frame(&mut controller, 204, 1).await?;
            controller.keyframe().await?;
            next_frame(&mut controller, 204, 1).await?;
            controller.bye().await?;
            Reason::Bye
        }
    };
    let Update::End(reason) = controller.next().await? else {
        bail!("expected session end")
    };
    ensure!(
        reason == expected,
        "unexpected session end {reason:?}, expected {expected:?}"
    );
    if mode.starts_with("offline-") {
        println!("SESSION_ENDED");
    }
    drop(untrusted);
    let _ = timeout(Duration::from_secs(1), conn.closed()).await;
    Ok(path)
}
