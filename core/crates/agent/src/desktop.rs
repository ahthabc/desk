//! 登录用户的桌面伴侣。密钥只经父进程的管道传递，不读写系统服务的目录。
//! 信令始终独立运行，只有主动开启且设备已通过认证和审批才访问本地桌面。
use crate::{
    bridge::{Hub, Snapshot},
    enroll::{Identity, Reply},
    runtime, worker,
};
use anyhow::{Context, Result, bail, ensure};
use desk_auth::{DeviceKey, TicketVerifier};
use desk_net::{Device, Network};
use serde::Deserialize;
use std::{
    io::{self, BufRead, Read, Write},
    sync::mpsc::{SyncSender, sync_channel},
    thread,
    time::Duration,
};
use tokio::{
    sync::mpsc,
    time::{Instant, interval, sleep},
};
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Request {
    Init {
        seed: String,
    },
    Start {
        server: String,
        /// The PEM of the private CA the user chose for this server, if any.
        #[serde(default)]
        ca: Option<String>,
        #[serde(flatten)]
        reply: Reply,
    },
    Allow {
        value: bool,
        #[serde(default)]
        unattended: bool,
        #[serde(rename = "requestId")]
        request_id: Option<u64>,
    },
    Stop,
}

fn read(input: &mut impl BufRead) -> Result<Request> {
    let mut line = Zeroizing::new(Vec::new());
    if input.take(16 << 10).read_until(b'\n', &mut line)? == 0 {
        return Ok(Request::Stop);
    }
    ensure!(line.ends_with(b"\n"), "控制消息过长或未结束");
    // serde 的解码错误可能包含原始输入。
    serde_json::from_slice(&line).map_err(|_| anyhow::anyhow!("无效的桌面控制消息"))
}

fn start(input: &mut impl BufRead, mut output: impl Write) -> Result<Option<Identity>> {
    let seed = match read(input)? {
        Request::Init { seed } => Zeroizing::new(seed),
        Request::Stop => return Ok(None),
        _ => bail!("需要 init"),
    };
    let mut bytes = Zeroizing::new([0; 32]);
    hex::decode_to_slice(seed.as_bytes(), &mut *bytes).map_err(|_| anyhow::anyhow!("无效密钥"))?;
    let key = DeviceKey::from_seed(*bytes).public_key_bytes();
    writeln!(
        output,
        r#"{{"event":"key","publicKey":"{}"}}"#,
        hex::encode(key)
    )?;
    output.flush()?;
    match read(input)? {
        Request::Start { server, ca, reply } => Ok(Some(Identity::new(
            reply,
            server,
            ca.map_or_else(Vec::new, String::into_bytes),
            *bytes,
        )?)),
        Request::Stop => Ok(None),
        _ => bail!("需要 start"),
    }
}

pub fn run() -> Result<()> {
    #[cfg(unix)]
    ensure!(unsafe { libc::geteuid() } != 0, "需使用普通用户运行");
    #[cfg(windows)]
    ensure!(
        unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() } == 0,
        "需使用普通用户运行"
    );
    let Some(id) = start(&mut io::stdin().lock(), io::stdout().lock())? else {
        return Ok(());
    };

    // 独立的阻塞读线程使 stop 能在 stdin 仍然打开时退出。输出拥塞也不能
    // 阻止用户撤销许可。管道损坏或者队列已满时关闭整个会话。
    let (commands, rx) = mpsc::channel(8);
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let request = read(&mut input);
            let done = !matches!(request, Ok(Request::Allow { .. }));
            if commands.blocking_send(request).is_err() || done {
                return;
            }
        }
    });
    let (tx, events) = sync_channel::<String>(8);
    let writer = thread::spawn(move || -> io::Result<()> {
        let mut output = io::stdout().lock();
        for event in events {
            writeln!(output, "{event}")?;
            output.flush()?;
        }
        Ok(())
    });
    let result = runtime()?.block_on(connect(id, rx, tx));
    writer.join().ok().context("输出管道异常")??;
    result
}

type Commands = mpsc::Receiver<Result<Request>>;

fn report(tx: &SyncSender<String>, snapshot: &Snapshot<'_>) -> Result<()> {
    #[derive(serde::Serialize)]
    struct Status<'a> {
        event: &'static str,
        #[serde(flatten)]
        data: &'a Snapshot<'a>,
    }
    tx.try_send(serde_json::to_string(&Status {
        event: "status",
        data: snapshot,
    })?)?;
    Ok(())
}

async fn connect(id: Identity, commands: Commands, tx: SyncSender<String>) -> Result<()> {
    let hub = Hub::companion();
    let name = &id.reply.device_id;
    let verifier = TicketVerifier::new(name, vec![id.signer()?]);
    let net = Network::bind("[::]:0".parse()?).or_else(|_| Network::bind("0.0.0.0:0".parse()?))?;
    let device = Device::new(net, id.key(), verifier);
    let signal = id.signal()?;
    let initial = &id.reply.state;
    tokio::select! {
        result = desk_session::run_device(device, signal, name.clone(), hub.clone()) => {
            result?;
            report(&tx, &hub.snapshot(initial))
        }
        result = supervise(&hub, initial, commands, &tx, || local_worker(&hub)) => result,
    }
}

async fn local_worker(hub: &Hub) {
    loop {
        let (server, client) = tokio::io::duplex(64 << 10);
        tokio::select! {
            _ = hub.bridge(server, desk_capture::session_id) => {}
            _ = worker::run_with_policy(client, Some(hub)) => hub.detach(),
        }
        sleep(Duration::from_secs(2)).await;
    }
}

async fn supervise<F: Future<Output = ()>>(
    hub: &Hub,
    initial: &str,
    mut commands: Commands,
    tx: &SyncSender<String>,
    launch: impl Fn() -> F,
) -> Result<()> {
    let mut task = None;
    let mut tick = interval(Duration::from_millis(250));
    let mut previous = None;
    let mut next = Instant::now();
    loop {
        if hub.enabled() {
            task.get_or_insert_with(|| Box::pin(launch()));
        } else {
            // 直接在主线程销毁 worker、同意对话框和 Input/Capture，先于关闭回执。
            task = None;
        }
        let snapshot = hub.snapshot(initial);
        if previous.as_ref() != Some(&snapshot) || Instant::now() >= next {
            report(tx, &snapshot)?;
            previous = Some(snapshot);
            next = Instant::now() + Duration::from_secs(1);
        }
        tokio::select! {
            biased;
            request = commands.recv() => match request.transpose()? {
                Some(Request::Allow { value, unattended, request_id }) => {
                    if hub.configure(value, unattended, request_id) {
                        task = None;
                    }
                    previous = None;
                }
                Some(Request::Stop) | None => return Ok(()),
                _ => bail!("需要 allow 或 stop"),
            },
            _ = hub.signal_changed() => (),
            _ = tick.tick() => (),
            _ = async { task.as_mut().unwrap().await }, if task.is_some() => bail!("桌面任务退出"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use desk_proto::v1::{AuthRejectReason, DeviceState};
    use desk_session::Backend;
    use serde_json::{Value, json};
    use std::{
        cell::Cell,
        task::{Context, Poll, Waker},
    };

    #[test]
    fn pipe_handshake_binds_seed_and_validates_the_receipt() -> Result<()> {
        let key = DeviceKey::from_seed([7; 32]).public_key_bytes();
        let init = json!({"op":"init", "seed":hex::encode([7; 32])});
        let handshake = |server: &str, state: &str| -> Result<Identity> {
            let receipt = json!({
                "op":"start", "server": server, "state":state, "deviceId":"d",
                "keyId":"s", "ticketPublicKey":hex::encode(key),
            });
            let input = format!("{init}\n{receipt}\n");
            let mut output = vec![];
            let id = start(&mut input.as_bytes(), &mut output)?.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&output)?,
                json!({"event":"key", "publicKey":hex::encode(key)})
            );
            Ok(id)
        };
        for state in ["pending", "active"] {
            let id = handshake("https://desk.example.org", state)?;
            assert_eq!(id.key().public_key_bytes(), key);
            assert_eq!(id.reply.state, state);
        }
        assert!(handshake("http://desk.example.org", "active").is_err());
        assert!(handshake("https://desk.example.org", "disabled").is_err());
        assert!(read(&mut b"{\"op\":\"allow\",\"value\":true}".as_slice()).is_err());
        assert!(read(&mut vec![b'x'; 1 << 16].as_slice()).is_err());
        assert!(matches!(read(&mut b"".as_slice())?, Request::Stop));
        Ok(())
    }

    #[test]
    fn the_start_message_carries_the_private_ca_of_its_server() -> Result<()> {
        let pem = String::from_utf8(crate::enroll::test_support::server().ca)?;
        let start = |ca: Option<&str>| -> Result<Identity> {
            let mut receipt = json!({
                "op":"start", "server":"https://desk.example.org", "state":"active",
                "deviceId":"d", "keyId":"s",
                "ticketPublicKey":hex::encode(DeviceKey::from_seed([7; 32]).public_key_bytes()),
            });
            if let Some(ca) = ca {
                receipt["ca"] = json!(ca);
            }
            let input = format!(
                "{}\n{receipt}\n",
                json!({"op":"init", "seed":hex::encode([7; 32])})
            );
            start(&mut input.as_bytes(), &mut Vec::new())?
                .ok_or_else(|| anyhow::anyhow!("no identity"))
        };
        // Without a CA nothing changes for the parent's older versions.
        assert!(start(None)?.ca().is_empty());
        assert_eq!(start(Some(pem.as_str()))?.ca(), pem.as_bytes());
        // A file that holds no certificate never becomes the helper's trust.
        assert!(start(Some("not a certificate")).is_err());
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn local_worker_lifetime_follows_live_approval_toggle_and_parent() -> Result<()> {
        struct Running<'a>(&'a Cell<bool>);
        impl Drop for Running<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let running = Cell::new(false);
        let hub = Hub::companion();
        let (send, commands) = mpsc::channel(8);
        let (tx, events) = sync_channel(16);
        let mut task = std::pin::pin!(supervise(&hub, "active", commands, &tx, || async {
            assert!(!running.replace(true));
            let _worker = Running(&running);
            std::future::pending().await
        }));
        let mut poll = || task.as_mut().poll(&mut Context::from_waker(Waker::noop()));
        let next = || serde_json::from_str::<Value>(&events.try_recv().unwrap()).unwrap();
        assert!(poll().is_pending());
        let initial = next();
        assert_eq!(
            initial,
            json!({"event":"status", "state":"active", "online":false,
            "allowed":false, "worker":"offline", "unattended":false, "connectedUsername":null,
            "macosScreenRecording":null, "macosAccessibility":null})
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(poll().is_pending());
        assert_eq!(next(), initial);

        send.try_send(read(&mut b"{\"op\":\"allow\",\"value\":true}\n".as_slice()))?;
        assert!(poll().is_pending() && !running.get());
        assert_eq!(next()["allowed"], true);
        hub.signal(Some(DeviceState::Pending));
        assert!(poll().is_pending() && !running.get());
        assert_eq!(next()["state"], "pending");
        hub.signal(Some(DeviceState::Active));
        assert!(poll().is_pending() && running.get());
        assert_eq!(next()["online"], true);

        // 开关值不变，切换模式也必须销毁旧 worker 并回报请求编号。
        let line = json!({"op":"allow","value":true,"unattended":true,"requestId":9});
        send.try_send(read(&mut format!("{line}\n").as_bytes()))?;
        assert!(poll().is_pending() && running.get());
        let ack = next();
        assert_eq!(ack["unattended"], true);
        assert_eq!(ack["requestId"], 9);
        send.try_send(read(
            &mut b"{\"op\":\"allow\",\"value\":false}\n".as_slice(),
        ))?;
        assert!(poll().is_pending() && !running.get());
        let off = next();
        assert_eq!(off["allowed"], false);
        assert_eq!(off["unattended"], false);
        assert!(off.get("requestId").is_none());
        send.try_send(Ok(Request::Allow {
            value: true,
            unattended: false,
            request_id: None,
        }))?;
        assert!(poll().is_pending() && running.get());
        hub.signal(None);
        assert!(poll().is_pending() && !running.get());
        hub.signal(Some(DeviceState::Active));
        assert!(poll().is_pending() && running.get());
        drop(send);
        assert!(matches!(poll(), Poll::Ready(Ok(()))));
        assert!(!running.get());
        Ok(())
    }

    #[test]
    fn rejection_and_deletion_report_offline() -> Result<()> {
        let hub = Hub::companion();
        let (tx, events) = sync_channel(2);
        hub.signal(Some(DeviceState::Active));
        hub.configure(true, false, None);
        hub.rejected(AuthRejectReason::Disabled);
        hub.configure(true, false, None); // 认证被拒时，即使此前的命令延迟到达，也不能再次开启。
        report(&tx, &hub.snapshot("pending"))?;
        hub.deleted();
        report(&tx, &hub.snapshot("pending"))?;
        for state in ["disabled", "deleted"] {
            let msg: Value = serde_json::from_str(&events.try_recv()?)?;
            assert_eq!(msg["state"], state);
            assert_eq!(msg["online"], false);
            assert_eq!(msg["allowed"], false);
            assert_eq!(msg["worker"], "offline");
        }
        Ok(())
    }
}
