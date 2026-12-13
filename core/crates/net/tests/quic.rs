use std::{net::SocketAddr, sync::Arc, time::Duration};

use anyhow::Result;
use desk_auth::DeviceKey;
use desk_net::quic::{self, DirectUnavailable, Rejected};
use desk_proto::{
    prost::Message,
    v1::{
        ControlMessage, Hello, HelloAck, Permission, Reason, Service, StreamHeader, VideoCodec,
        control_message::Body,
    },
};
use quinn::{ClientConfig, Endpoint, crypto::rustls::HandshakeData};
use tokio::time::timeout;

fn endpoints(
    device_pin: [u8; 32],
    controller_pin: [u8; 32],
) -> Result<(Endpoint, Endpoint, ClientConfig, Arc<quinn::ServerConfig>)> {
    let addr: SocketAddr = "127.0.0.1:0".parse()?;
    let server = quic::server_config(&DeviceKey::from_seed([1; 32]), controller_pin)?;
    let client = quic::client_config(&DeviceKey::from_seed([2; 32]), device_pin)?;
    Ok((
        Endpoint::server(server.clone(), addr)?,
        Endpoint::client(addr)?,
        client,
        Arc::new(server),
    ))
}

fn pair() -> Result<(Endpoint, Endpoint, ClientConfig, Arc<quinn::ServerConfig>)> {
    endpoints(
        DeviceKey::from_seed([1; 32]).public_key_bytes(),
        DeviceKey::from_seed([2; 32]).public_key_bytes(),
    )
}

fn ack() -> HelloAck {
    HelloAck {
        ok: true,
        permission: Permission::View.into(),
        codec: VideoCodec::H264.into(),
        width: 1280,
        height: 720,
        desktop_epoch: 1,
        ..Default::default()
    }
}

#[tokio::test]
async fn authenticated_channel_carries_control_and_datagrams() -> Result<()> {
    let (server, client, config, tls) = pair()?;
    let peers = [server.local_addr()?];
    timeout(Duration::from_secs(3), async {
        let (mut app, mut agent) = tokio::try_join!(
            quic::dial(&client, config, &peers),
            quic::accept(&server, tls, || Ok(ack()))
        )?;
        let handshake = app
            .connection
            .handshake_data()
            .unwrap()
            .downcast::<HandshakeData>()
            .unwrap();
        assert_eq!(handshake.protocol.as_deref(), Some(b"desk/1".as_slice()));
        assert_eq!(app.ack, ack());
        assert_eq!(agent.ack, ack());
        app.send.write_all(b"control").await?;
        let mut buf = [0; 7];
        agent.recv.read_exact(&mut buf).await?;
        assert_eq!(&buf, b"control");
        agent.connection.send_datagram(b"data".as_slice().into())?;
        assert_eq!(app.connection.read_datagram().await?, b"data".as_slice());
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn either_wrong_pin_fails_the_tls_handshake() -> Result<()> {
    let device = DeviceKey::from_seed([1; 32]).public_key_bytes();
    let controller = DeviceKey::from_seed([2; 32]).public_key_bytes();
    for (dp, cp) in [(controller, controller), (device, device)] {
        let (server, client, config, _) = endpoints(dp, cp)?;
        let connecting = client.connect_with(config, server.local_addr()?, "desk")?;
        timeout(Duration::from_secs(3), async {
            let (app, agent) =
                tokio::join!(connecting, async { server.accept().await.unwrap().await });
            assert!(agent.is_err());
            if dp != device {
                assert!(app.is_err());
            }
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn only_failures_before_hello_allow_relay_fallback() -> Result<()> {
    let (server, client, config, tls) = pair()?;
    let error = quic::dial_direct(&client, config.clone(), &[])
        .await
        .unwrap_err();
    assert!(error.is::<DirectUnavailable>());
    let peers = [server.local_addr()?];
    let (app, agent) = timeout(Duration::from_secs(3), async {
        tokio::join!(
            quic::dial_direct(&client, config, &peers),
            quic::accept(&server, tls, || Err(Reason::LocalSessionChanged))
        )
    })
    .await?;
    for result in [app, agent] {
        assert_eq!(
            result.unwrap_err().downcast::<Rejected>()?.0,
            Reason::LocalSessionChanged
        );
    }
    Ok(())
}

async fn hello(connection: &quinn::Connection, version: u32) -> Result<HelloAck> {
    let (mut send, mut recv) = connection.open_bi().await?;
    let mut data = StreamHeader {
        service: Service::Control.into(),
    }
    .encode_length_delimited_to_vec();
    ControlMessage {
        body: Some(Body::Hello(Hello {
            protocol_version: version,
            client_version: "test".repeat(50),
        })),
    }
    .encode_length_delimited(&mut data)?;
    send.write_all(&data).await?;
    read_ack(&mut recv).await
}

async fn read_ack(recv: &mut quinn::RecvStream) -> Result<HelloAck> {
    let mut length = [0];
    recv.read_exact(&mut length).await?;
    let mut reply = vec![0; length[0] as usize];
    recv.read_exact(&mut reply).await?;
    let Some(Body::HelloAck(ack)) = ControlMessage::decode(reply.as_slice())?.body else {
        anyhow::bail!("missing HelloAck")
    };
    Ok(ack)
}

#[tokio::test]
async fn only_the_connection_with_hello_survives_two_successful_handshakes() -> Result<()> {
    let (server, client, config, tls) = pair()?;
    let other = Endpoint::client(SocketAddr::new(client.local_addr()?.ip(), 0))?;
    timeout(Duration::from_secs(3), async {
        let address = server.local_addr()?;
        let app = async {
            let first = client
                .connect_with(config.clone(), address, "desk")?
                .await?;
            let selected = other.connect_with(config, address, "desk")?.await?;
            assert_eq!(hello(&selected, 1).await?, ack());
            first.closed().await;
            let _input = selected.open_uni().await?;
            Ok::<_, anyhow::Error>(selected)
        };
        let (selected, agent) = tokio::try_join!(app, quic::accept(&server, tls, || Ok(ack())))?;
        assert_eq!(agent.connection.remote_address(), other.local_addr()?);
        assert!(selected.close_reason().is_none());
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn wrong_version_returns_reason_without_claiming_reservation() -> Result<()> {
    let (server, client, config, tls) = pair()?;
    timeout(Duration::from_secs(3), async {
        let app = async {
            let connection = client
                .connect_with(config, server.local_addr()?, "desk")?
                .await?;
            let reply = hello(&connection, 2).await?;
            assert!(!reply.ok);
            assert_eq!(reply.reason(), Reason::VersionMismatch);
            Ok::<_, anyhow::Error>(())
        };
        let (app, agent) =
            tokio::join!(app, quic::accept(&server, tls, || panic!("invalid Hello")));
        app?;
        assert_eq!(
            agent.unwrap_err().downcast::<Rejected>()?.0,
            Reason::VersionMismatch
        );
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn dial_races_all_paths_but_only_retries_hello_after_disconnect() -> Result<()> {
    for disconnect in [false, true] {
        let (one, client, config, tls) = pair()?;
        let two = Endpoint::server((*tls).clone(), "127.0.0.1:0".parse()?)?;
        let peers = [one.local_addr()?, two.local_addr()?];
        let agent = async {
            // 必须在发出任何 HelloAck 之前完成两条握手。
            let (a, b) = tokio::try_join!(async { one.accept().await.unwrap().await }, async {
                two.accept().await.unwrap().await
            })?;
            let (first, backup, mut stream) = tokio::select! {
                stream = a.accept_bi() => (&a, &b, stream?),
                stream = b.accept_bi() => (&b, &a, stream?),
            };
            let selected = if disconnect {
                first.close(0u8.into(), b"lost path");
                stream = backup.accept_bi().await?;
                backup
            } else {
                first
            };
            let frames = ControlMessage {
                body: Some(Body::HelloAck(ack())),
            }
            .encode_length_delimited_to_vec();
            stream.0.write_all(&frames).await?;
            if !disconnect {
                assert!(backup.accept_bi().await.is_err());
                assert_eq!(backup.stats().frame_rx.stream, 0);
            }
            Ok::<_, anyhow::Error>((selected.clone(), stream))
        };
        let (app, (agent, _)) = timeout(Duration::from_secs(3), async {
            tokio::try_join!(quic::dial_direct(&client, config, &peers), agent)
        })
        .await??;
        // 双端导出同一 TLS 会话的密钥材料，避免仅凭 IP 地址判断路径。
        let mut app_key = [0; 32];
        let mut agent_key = [0; 32];
        app.connection
            .export_keying_material(&mut app_key, b"test", b"")
            .unwrap();
        agent
            .export_keying_material(&mut agent_key, b"test", b"")
            .unwrap();
        assert_eq!(app_key, agent_key);
    }
    Ok(())
}

#[tokio::test]
async fn queued_handshakes_always_use_the_current_reservation_pin() -> Result<()> {
    let (server, client, config, _) = pair()?;
    let device = DeviceKey::from_seed([1; 32]);
    let current = DeviceKey::from_seed([3; 32]);
    let current_tls = Arc::new(quic::server_config(&device, current.public_key_bytes())?);
    let current_client = quic::client_config(&current, device.public_key_bytes())?;
    let peers = [server.local_addr()?];
    timeout(Duration::from_secs(3), async {
        let app = async {
            assert!(quic::dial(&client, config, &peers).await.is_err());
            quic::dial(&client, current_client, &peers).await
        };
        let (app, _) = tokio::try_join!(app, quic::accept(&server, current_tls, || Ok(ack())))?;
        assert_eq!(app.ack, ack());
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn oversized_frame_does_not_block_another_candidate() -> Result<()> {
    let (server, client, config, tls) = pair()?;
    let peers = [server.local_addr()?];
    timeout(Duration::from_secs(3), async {
        let app = async {
            let bad = client
                .connect_with(config.clone(), peers[0], "desk")?
                .await?;
            let (mut send, _recv) = bad.open_bi().await?;
            // 65537 的长度前缀。保持流打开，验证对端不会等待这段数据。
            send.write_all(&[0x81, 0x80, 0x04]).await?;
            bad.closed().await;
            quic::dial(&client, config, &peers).await
        };
        tokio::try_join!(app, quic::accept(&server, tls, || Ok(ack())))?;
        Ok(())
    })
    .await?
}

#[tokio::test(start_paused = true)]
async fn direct_timeout_ends_after_five_seconds_without_a_handshake() -> Result<()> {
    let (_, client, config, _) = pair()?;
    let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
    let start = tokio::time::Instant::now();
    let error = quic::dial_direct(&client, config, &[silent.local_addr()?])
        .await
        .unwrap_err();
    assert!(error.is::<DirectUnavailable>());
    assert_eq!(start.elapsed(), Duration::from_secs(5));
    Ok(())
}

#[tokio::test]
async fn malformed_ack_on_live_connection_is_terminal() -> Result<()> {
    let (server, client, config, _) = pair()?;
    let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
    let peers = [server.local_addr()?, silent.local_addr()?];
    let agent = async {
        let connection = server.accept().await.unwrap().await?;
        let (mut send, _recv) = connection.accept_bi().await?;
        // 一个空 ControlMessage。连接仍然存在，不应继续等待备用路径。
        send.write_all(&[0]).await?;
        connection.closed().await;
        Ok::<_, anyhow::Error>(())
    };
    let (result, agent) = timeout(Duration::from_secs(3), async {
        tokio::join!(quic::dial_direct(&client, config, &peers), agent)
    })
    .await?;
    agent?;
    assert!(!result.unwrap_err().is::<DirectUnavailable>());
    Ok(())
}
