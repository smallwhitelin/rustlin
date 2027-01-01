//! Starts the rustlin gateway.

use rustlin_gateway::{AppState, Config, DEFAULT_ADDR, router};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    if let Err(error) = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .try_init()
    {
        eprintln!("could not initialize logging: {error}");
    }

    let config = Config::from_env();
    let address =
        std::env::var("RUSTLIN_GATEWAY_ADDR").unwrap_or_else(|_| DEFAULT_ADDR.to_owned());
    let listener = tokio::net::TcpListener::bind(&address).await?;
    let local_address = listener.local_addr()?;
    let state = AppState::connect(config.clone()).await?;

    let cleanup_state = state.clone();
    let cleanup_interval =
        std::time::Duration::from_secs(config.refresh_cleanup_interval_seconds);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(cleanup_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            match cleanup_state.cleanup_expired_sessions().await {
                Ok(removed) if removed > 0 => {
                    tracing::info!(removed, "pruned expired refresh sessions");
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%error, "could not prune expired refresh sessions");
                }
            }
        }
    });

    tracing::info!(
        %local_address,
        model = %config.model,
        concurrency = config.max_concurrency,
        max_per_user = config.max_per_user,
        users_dir = %config.users_dir.display(),
        access_ttl_seconds = config.access_ttl_seconds,
        refresh_ttl_seconds = config.refresh_ttl_seconds,
        turn_timeout_seconds = config.turn_timeout_seconds,
        refresh_cleanup_interval_seconds = config.refresh_cleanup_interval_seconds,
        "rustlin gateway listening"
    );

    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        match tokio::signal::ctrl_c().await {
            Ok(()) => {}
            Err(error) => {
                tracing::warn!(%error, "could not listen for Ctrl-C");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => tracing::warn!(%error, "could not listen for SIGTERM"),
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}
