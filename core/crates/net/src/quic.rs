//! 双向认证的 QUIC 通道与候选路径选择。设计 4.6、4.10 和 6 节。

mod hello;
mod tls;

pub use tls::{client_config, server_config};

use std::{fmt, net::SocketAddr, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use desk_proto::v1::{HelloAck, Reason};
use futures_util::{StreamExt, stream::FuturesUnordered};
use quinn::{ClientConfig, Connecting, Connection, Endpoint, RecvStream, SendStream, ServerConfig};
use tokio::time::timeout;

#[derive(Debug)]
pub struct Channel {
    pub connection: Connection,
    pub send: SendStream,
    pub recv: RecvStream,
    pub ack: HelloAck,
}

#[derive(Debug)]
pub struct Rejected(pub Reason);

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.as_str_name())
    }
}

impl std::error::Error for Rejected {}

#[derive(Debug)]
pub struct DirectUnavailable;

impl fmt::Display for DirectUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("no direct QUIC handshake succeeded")
    }
}

impl std::error::Error for DirectUnavailable {}

/// 同时发起所有握手。Connecting 在创建时就开始驱动底层连接，保留到 HelloAck 后再丢弃。
fn candidates(
    endpoint: &Endpoint,
    config: ClientConfig,
    peers: &[SocketAddr],
) -> FuturesUnordered<Connecting> {
    peers
        .iter()
        .filter_map(|peer| endpoint.connect_with(config.clone(), *peer, "desk").ok())
        .collect()
}

async fn first_connected(pending: &mut FuturesUnordered<Connecting>) -> Option<Connection> {
    while let Some(result) = pending.next().await {
        if let Ok(connection) = result {
            return Some(connection);
        }
    }
    None
}

pub async fn dial(
    endpoint: &Endpoint,
    config: ClientConfig,
    peers: &[SocketAddr],
) -> Result<Channel> {
    let mut pending = candidates(endpoint, config, peers);
    let first = first_connected(&mut pending)
        .await
        .context("no QUIC handshake succeeded")?;
    choose(first, pending).await
}

/// 5 秒只限定直连握手。开始发送 Hello 后被控端可能已经建立会话，此时不能再回落中继。
pub async fn dial_direct(
    endpoint: &Endpoint,
    config: ClientConfig,
    peers: &[SocketAddr],
) -> Result<Channel> {
    let mut pending = candidates(endpoint, config, peers);
    let first = timeout(Duration::from_secs(5), first_connected(&mut pending))
        .await
        .ok()
        .flatten()
        .ok_or(DirectUnavailable)?;
    choose(first, pending).await
}

async fn choose(
    mut selected: Connection,
    mut pending: FuturesUnordered<Connecting>,
) -> Result<Channel> {
    loop {
        match hello::open(selected).await {
            Err(error)
                if error
                    .chain()
                    .any(|cause| cause.is::<quinn::ConnectionError>()) =>
            {
                // HelloAck 到达前断线，可在同一会话的另一条路径重试。
                selected = first_connected(&mut pending).await.ok_or(error)?;
            }
            result => return result,
        }
    }
}

/// 并行等待所有连接上的 Hello，只有胜出的连接可提交预留。
pub async fn accept(
    endpoint: &Endpoint,
    config: Arc<ServerConfig>,
    establish: impl FnOnce() -> Result<HelloAck, Reason>,
) -> Result<Channel> {
    let mut pending = FuturesUnordered::new();
    loop {
        tokio::select! {
            biased;
            Some(result) = pending.next(), if !pending.is_empty() => {
                if let Ok(hello) = result {
                    drop(pending);
                    return hello::reply(hello, establish).await;
                }
            }
            incoming = endpoint.accept() => {
                // Incoming 入队时的配置可能属于上次预留，始终强制使用当前公钥。
                if let Ok(connecting) = incoming.context("endpoint closed")?.accept_with(config.clone()) {
                    pending.push(hello::receive(connecting));
                }
            }
        }
    }
}
