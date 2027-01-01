//! A small TCP load balancer for multiple `rustlin-gateway` replicas.
//!
//! Each inbound HTTP/1.1 connection is forwarded to one healthy replica,
//! selected round-robin. The replica list is refreshed from Docker DNS, so
//! `docker compose up --scale rustlin-gateway=N` is picked up without a
//! restart. HTTP is proxied at the connection level; SSE streams therefore
//! pass through unchanged.

use std::env;
use std::error::Error;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::RwLock;
use tokio::time::timeout;
use tracing_subscriber::EnvFilter;

const DEFAULT_LISTEN: &str = "0.0.0.0:8787";
const DEFAULT_UPSTREAM: &str = "rustlin-gateway:8787";
const DNS_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

struct Upstreams {
    target: String,
    addresses: RwLock<Vec<SocketAddr>>,
    next: AtomicUsize,
}

async fn resolve(target: &str) -> Vec<SocketAddr> {
    match tokio::net::lookup_host(target).await {
        Ok(addresses) => {
            let mut addresses: Vec<SocketAddr> = addresses.collect();
            addresses.sort_unstable();
            addresses.dedup();
            addresses
        }
        Err(error) => {
            tracing::warn!(%target, %error, "cannot resolve gateway upstreams");
            Vec::new()
        }
    }
}

async fn refresh_upstreams(upstreams: Arc<Upstreams>) {
    let mut interval = tokio::time::interval(DNS_REFRESH_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    interval.tick().await;
    loop {
        interval.tick().await;
        let addresses = resolve(&upstreams.target).await;
        if addresses.is_empty() {
            // A transient DNS failure must not discard the last good pool.
            continue;
        }
        let changed = {
            let current = upstreams.addresses.read().await;
            *current != addresses
        };
        if changed {
            tracing::info!(?addresses, "gateway upstream pool changed");
            *upstreams.addresses.write().await = addresses;
        }
    }
}

async fn forward(mut inbound: TcpStream, upstreams: Arc<Upstreams>) {
    let addresses = upstreams.addresses.read().await.clone();
    let count = addresses.len();
    if count == 0 {
        tracing::warn!("no gateway upstream is currently available");
        return;
    }

    let start = upstreams.next.fetch_add(1, Ordering::Relaxed) % count;
    let mut outbound = None;
    for offset in 0..count {
        let Some(address) = addresses.get((start + offset) % count) else {
            continue;
        };
        match timeout(UPSTREAM_CONNECT_TIMEOUT, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => {
                outbound = Some(stream);
                break;
            }
            Ok(Err(error)) => {
                tracing::warn!(%address, %error, "gateway upstream refused a connection");
            }
            Err(_) => {
                tracing::warn!(%address, "timed out connecting to a gateway upstream");
            }
        }
    }

    let Some(mut upstream) = outbound else {
        tracing::error!("every gateway upstream failed to accept a connection");
        return;
    };
    let _ = inbound.set_nodelay(true);
    let _ = upstream.set_nodelay(true);
    if let Err(error) = copy_bidirectional(&mut inbound, &mut upstream).await {
        tracing::debug!(%error, "gateway proxy connection ended");
    }
}

async fn run() -> Result<(), Box<dyn Error>> {
    let listen = env::var("RUSTLIN_PROXY_LISTEN").unwrap_or_else(|_| DEFAULT_LISTEN.to_owned());
    let target = env::var("RUSTLIN_PROXY_UPSTREAM").unwrap_or_else(|_| DEFAULT_UPSTREAM.to_owned());
    let listener = TcpListener::bind(&listen).await?;
    let initial = resolve(&target).await;
    tracing::info!(
        %listen,
        %target,
        replicas = initial.len(),
        "rustlin gateway proxy listening"
    );
    let upstreams = Arc::new(Upstreams {
        target,
        addresses: RwLock::new(initial),
        next: AtomicUsize::new(0),
    });
    tokio::spawn(refresh_upstreams(Arc::clone(&upstreams)));

    loop {
        let (inbound, _peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                tracing::warn!(%error, "gateway proxy accept failed");
                continue;
            }
        };
        tokio::spawn(forward(inbound, Arc::clone(&upstreams)));
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
    run().await
}
