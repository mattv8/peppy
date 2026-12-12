use peppy_mcp::{config::WorkerConfig, http::WorkerHttp, registry::StateLock};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter("peppy_mcp=info")
        .init();
    let config = WorkerConfig::from_env()?;
    let bind_addr = config.bind_addr;
    // Keep ownership through shutdown, including control-token bootstrap.
    let _state_lock = StateLock::acquire(&config.state_dir)?;
    let (worker, startup) = WorkerHttp::starting(config)?;
    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    let mut startup_task = tokio::spawn(startup.complete());
    let mut startup_joined = false;
    let mut startup_error = None;
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let mut stop_tx = Some(stop_tx);
    let server =
        axum::serve(listener, worker.clone().router()).with_graceful_shutdown(async move {
            let _ = stop_rx.await;
        });
    let mut server = Box::pin(async move { server.await });
    let serve_result = loop {
        tokio::select! {
            result = &mut server => break result,
            _ = tokio::signal::ctrl_c(), if stop_tx.is_some() => {
                if let Some(stop) = stop_tx.take() { let _ = stop.send(()); }
            }
            result = &mut startup_task, if !startup_joined => {
                startup_joined = true;
                if let Err(error) = result {
                    startup_error = Some(error);
                    if let Some(stop) = stop_tx.take() { let _ = stop.send(()); }
                }
            }
        }
    };
    worker.shutdown().await;
    if !startup_joined && let Err(error) = startup_task.await {
        startup_error = Some(error);
    }
    if let Some(error) = startup_error {
        return Err(error.into());
    }
    serve_result?;
    Ok(())
}
