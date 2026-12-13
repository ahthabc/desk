use super::*;
use ironrdp_server::{
    BitmapUpdate, DisplayUpdate, KeyboardEvent, MouseEvent, RdpServer, RdpServerDisplay,
    RdpServerDisplayUpdates, RdpServerInputHandler,
};
use sha2::{Digest, Sha256};
use x509_cert::der::Decode;

#[derive(Clone, Default)]
struct Display(Arc<tokio::sync::Notify>);
#[async_trait::async_trait]
impl RdpServerDisplay for Display {
    async fn size(&mut self) -> DesktopSize {
        DesktopSize {
            width: 640,
            height: 480,
        }
    }
    async fn updates(&mut self) -> anyhow::Result<Box<dyn RdpServerDisplayUpdates>> {
        Ok(Box::new(self.clone()))
    }
}
#[async_trait::async_trait]
impl RdpServerDisplayUpdates for Display {
    async fn next_update(&mut self) -> anyhow::Result<Option<DisplayUpdate>> {
        tokio::select! {
            _=self.0.notified()=>return Ok(Some(DisplayUpdate::Resize(DesktopSize{width:800,height:600}))),
            _=tokio::time::sleep(Duration::from_millis(80))=>{}
        }
        Ok(Some(DisplayUpdate::Bitmap(BitmapUpdate {
            x: 0,
            y: 0,
            width: 64.try_into()?,
            height: 64.try_into()?,
            stride: 256.try_into()?,
            format: PixelFormat::BgrA32,
            data: [7, 20, 220, 255].repeat(64 * 64).into(),
        })))
    }
}
struct Handler(mpsc::UnboundedSender<u8>);
impl RdpServerInputHandler for Handler {
    fn keyboard(&mut self, event: KeyboardEvent) {
        let code = match event {
            KeyboardEvent::Pressed {
                code: 30,
                extended: false,
            } => 1,
            KeyboardEvent::Released {
                code: 30,
                extended: false,
            } => 2,
            _ => return,
        };
        self.0.send(code).unwrap();
    }
    fn mouse(&mut self, event: MouseEvent) {
        if matches!(event, MouseEvent::LeftPressed) {
            self.0.send(3).unwrap();
        }
    }
}
async fn exercise(nla: bool, wrong_pin: bool) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["localhost".into()])?;
    let pin = if wrong_pin {
        "0".repeat(64)
    } else {
        hex::encode(Sha256::digest(cert.der().as_ref()))
    };
    let key = x509_cert::Certificate::from_der(cert.der())?
        .tbs_certificate
        .subject_public_key_info
        .subject_public_key
        .as_bytes()
        .unwrap()
        .to_vec();
    #[allow(deprecated)]
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(
        vec![cert.der().clone()],
        rustls::pki_types::PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
    )?;
    let accept = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let builder = RdpServer::builder().with_addr(addr);
    let builder = if nla {
        builder.with_hybrid(accept, key)
    } else {
        builder.with_tls(accept)
    };
    let (send, mut recv) = mpsc::unbounded_channel();
    let display = Display::default();
    let mut server = builder
        .with_input_handler(Handler(send))
        .with_display_handler(display.clone())
        .build();
    let mut login = serde_json::json!({"host":addr.to_string(),"pin":pin,"graphical":!nla});
    if nla {
        server.set_credentials(Some(ironrdp_server::Credentials {
            username: "demo".into(),
            password: "example".into(),
            domain: None,
        }));
        login["username"] = "demo".into();
        login["password"] = "example".into();
    }
    let data = serde_json::to_vec(&login)?;
    let id = unsafe { desk_rdp_open(data.as_ptr(), data.len() as u32) };
    let s = lookup(id).unwrap();
    let check = async {
        let generation = loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let state = s.lock();
            if wrong_pin && state.info.phase == "ended" {
                assert_eq!(state.info.reason, "RDP_TLS");
                assert!(state.pixels.is_none());
                return;
            }
            assert_ne!(state.info.phase, "ended", "{}", state.info.reason);
            if let Some(p) = &state.pixels {
                assert!(!wrong_pin);
                // RemoteFX is lossy. Validate channel order with a small tolerance.
                for (channel, expected) in p.bgra[..3].iter().zip([7, 20, 220]) {
                    assert!(channel.abs_diff(expected) <= 4);
                }
                assert_eq!(p.bgra[3], 255);
                break state.info.generation;
            }
        };
        for (kind, code) in [(5, 4), (0, 0), (2, 1)] {
            assert_eq!(desk_input(id, generation, kind, code, 0., 0.), 1);
        }
        for n in 1..=3 {
            assert_eq!(recv.recv().await, Some(n));
        }
        // A login-screen transition can negotiate a fresh desktop.
        display.0.notify_one();
        let next = loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let state = s.lock();
            assert_ne!(state.info.phase, "ended", "{}", state.info.reason);
            if state.info.generation == generation {
                continue;
            }
            if state.info.phase == "waiting" {
                assert!(state.pixels.is_none());
                continue;
            }
            assert_eq!((state.info.width, state.info.height), (800, 600));
            break state.info.generation;
        };
        assert_eq!(desk_input(id, generation, 5, 4, 0., 0.), 0);
        assert_eq!(desk_input(id, next, 5, 4, 0., 0.), 1);
        assert_eq!(recv.recv().await, Some(1));
    };
    let serve = async {
        let (socket, _) = listener.accept().await.unwrap();
        let outcome = server.run_connection(socket).await;
        if !wrong_pin {
            panic!("server ended: {outcome:?}")
        }
        std::future::pending::<()>().await
    };
    let outcome = timeout(Duration::from_secs(8), async {
        tokio::select! {_=check=>(),_=serve=>()}
    })
    .await;
    desk_close(id);
    outcome?;
    Ok(())
}
#[tokio::test]
async fn graphical_login_frame_and_input() {
    exercise(false, false).await.unwrap();
}
#[tokio::test]
async fn nla_login_frame_and_input() {
    exercise(true, false).await.unwrap();
}
#[tokio::test]
async fn untrusted_leaf_is_rejected() {
    exercise(true, true).await.unwrap();
}
