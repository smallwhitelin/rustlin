//! A small TCP load balancer for multiple `rustlin-gateway` replicas.
//!
//! Each inbound HTTP/1.1 connection is forwarded to one healthy replica,
//! selected round-robin. The upstream setting accepts one target or a
//! comma-separated list of targets (for example one proxy per gateway host).
//! Every target is refreshed from DNS, so both Docker Compose replica changes
//! and multiple addresses for a hostname are picked up without a restart.
//! HTTP is proxied at the connection level; SSE streams therefore pass
//! through unchanged.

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
    targets: Vec<String>,
    addresses: RwLock<Vec<SocketAddr>>,
    next: AtomicUsize,
}

fn parse_upstreams(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|target| !target.is_empty())
        .map(str::to_owned)
        .collect()
}

async fn resolve(targets: &[String]) -> Vec<SocketAddr> {
    let mut addresses = Vec::new();
    for target in targets {
        match tokio::net::lookup_host(target.as_str()).await {
            Ok(found) => addresses.extend(found),
            Err(error) => {
                tracing::warn!(%target, %error, "cannot resolve gateway upstream");
            }
        }
    }
    addresses.sort_unstable();
    addresses.dedup();
    addresses
}

async fn refresh_upstreams(upstreams: Arc<Upstreams>) {
    let mut interval = tokio::time::interval(DNS_REFRESH_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    interval.tick().await;
    loop {
        interval.tick().await;
        let addresses = resolve(&upstreams.targets).await;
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
    let raw_targets =
        env::var("RUSTLIN_PROXY_UPSTREAM").unwrap_or_else(|_| DEFAULT_UPSTREAM.to_owned());
    let targets = parse_upstreams(&raw_targets);
    if targets.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "RUSTLIN_PROXY_UPSTREAM must name at least one host:port",
        )
        .into());
    }
    let listener = TcpListener::bind(&listen).await?;
    let initial = resolve(&targets).await;
    tracing::info!(
        %listen,
        ?targets,
        replicas = initial.len(),
        "rustlin gateway proxy listening"
    );
    let upstreams = Arc::new(Upstreams {
        targets,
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

#[cfg(test)]
mod tests {
    use super::parse_upstreams;

    #[test]
    fn parses_comma_separated_upstreams() {
        assert_eq!(
            parse_upstreams("10.0.0.11:8788, 10.0.0.12:8788"),
            vec!["10.0.0.11:8788".to_owned(), "10.0.0.12:8788".to_owned()]
        );
    }

    #[test]
    fn ignores_blank_upstream_entries() {
        assert_eq!(
            parse_upstreams(" ,10.0.0.11:8788, ,"),
            vec!["10.0.0.11:8788".to_owned()]
        );
        assert!(parse_upstreams(" , ").is_empty());
    }
}
