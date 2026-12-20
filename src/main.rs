use std::sync::Arc;

use anyhow::Context;
use clap::Parser;
use tokio::net::TcpListener;
use tracing::info;

use purrblish::{
    run_accept_loop,
    settings::{AppState, HostSettings, LogFormat},
};

fn main() -> anyhow::Result<()> {
    let settings = HostSettings::parse();
    let mut rt = tokio::runtime::Builder::new_multi_thread();
    if let Some(threads) = settings.threads {
        rt.worker_threads(threads);
    }

    rt.enable_all().build()?.block_on(run(settings))
}

async fn run(settings: HostSettings) -> anyhow::Result<()> {
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(settings.log_level)
        .with_target(false);
    match settings.log_format {
        LogFormat::Text => subscriber.with_ansi(false).init(),
        LogFormat::TextColor => subscriber.with_ansi(true).init(),
        LogFormat::Json => subscriber.json().with_span_list(false).init(),
    }

    let root_dir = tokio::fs::canonicalize(&settings.root_dir)
        .await
        .context("could not resolve root_dir")?;

    let listener = TcpListener::bind(settings.listen_addr).await?;
    info!("listening on {}...", settings.listen_addr);

    let state = Arc::new(AppState::from_cli(settings, root_dir));
    run_accept_loop(listener, state).await;
    Ok(())
}
