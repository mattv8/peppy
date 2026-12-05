//! Entry point for the connector worker binary: config, state lock, bridge supervisor, vault
//! registry, and the internal HTTP API, with graceful shutdown on Ctrl-C or SIGTERM.

use std::sync::Arc;

use peppy_connector::{
    bridge::BridgeSupervisor,
    config::WorkerConfig,
    http::{load_control_token, router},
    registry::{ConnectorRegistry, StateLock},
    service::ConnectorWorker,
    socket::BridgeEndpoint,
};
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("peppy_connector=info")
        .init();
    let config = WorkerConfig::from_env()?;
    // Held through shutdown so a second worker cannot share the state directory.
    let _state_lock = StateLock::acquire(&config.state_dir)?;
    let token = load_control_token(&config.worker_token_file)?;
    let bridge = BridgeSupervisor::new(
        BridgeEndpoint {
            socket_dir: config.socket_dir.clone(),
            token_dir: config.token_dir.clone(),
            bridge_uid: config.bridge_uid,
        },
        config.state_dir.join("bridge-store.key"),
    );
    let registry = Arc::new(ConnectorRegistry::open(config.clone(), bridge.clone())?);
    let shutdown = CancellationToken::new();
    let bridge_task = tokio::spawn(bridge.clone().run(shutdown.clone()));
    registry.start(shutdown.clone()).await;
    let service = ConnectorWorker::new(config.clone(), bridge.clone(), registry.clone());
    let listener = tokio::net::TcpListener::bind(config.bind_addr).await?;
    let stop = shutdown.clone();
    axum::serve(listener, router(service, token))
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            stop.cancel();
        })
        .await?;
    shutdown.cancel();
    registry.shutdown().await;
    let _ = bridge_task.await;
    Ok(())
}

async fn shutdown_signal() {
    let interrupt = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = interrupt => {}
        _ = terminate => {}
    }
}
