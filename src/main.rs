//! feishu-scim-sync — one-way contact sync from Feishu (Lark) into SkillGarden.
//!
//! Design notes:
//! - SkillGarden exposes the SCIM *server*; this binary is the client, so the
//!   data direction is always Feishu -> SkillGarden.
//! - Stateless: idempotency is carried by `externalId`, so a restart just
//!   re-converges on the next pass.
//! - No webhook/ingress required: it pulls on an interval.

mod config;
mod feishu;
mod scim;
mod sync;

use std::time::Duration;

use anyhow::Result;
use tracing_subscriber::EnvFilter;

use crate::config::Config;
use crate::feishu::Feishu;
use crate::scim::Scim;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let cfg = Config::from_env()?;

    tracing::info!(
        "starting feishu-scim-sync: tenant={} target={} interval={}min departments={} dry_run={}",
        cfg.sg_tenant_slug,
        cfg.sg_base_url,
        cfg.interval_minutes,
        cfg.sync_departments,
        cfg.dry_run
    );

    if cfg.dry_run {
        tracing::warn!("DRY RUN: nothing will be written to SkillGarden");
    }

    let feishu = Feishu::new(
        cfg.feishu_app_id.clone(),
        cfg.feishu_app_secret.clone(),
        cfg.user_id_type.clone(),
    )?;
    let scim = Scim::new(&cfg.sg_base_url, &cfg.sg_tenant_slug, &cfg.sg_scim_token)?;

    spawn_health_server(cfg.health_port);

    if cfg.once {
        let stats = sync::run_once(&cfg, &feishu, &scim).await?;
        tracing::info!("single pass finished: {}", stats.summary());
        return Ok(());
    }

    let period = Duration::from_secs(cfg.interval_minutes * 60);
    loop {
        let started = std::time::Instant::now();
        match sync::run_once(&cfg, &feishu, &scim).await {
            Ok(stats) => tracing::info!(
                "pass finished in {:.1}s: {}",
                started.elapsed().as_secs_f64(),
                stats.summary()
            ),
            Err(e) => tracing::error!("pass failed (will retry next cycle): {e:#}"),
        }

        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("shutdown signal received");
                return Ok(());
            }
            _ = tokio::time::sleep(period) => {}
        }
    }
}

/// Minimal liveness endpoint so a k8s probe can verify the process is alive.
fn spawn_health_server(port: u16) {
    tokio::spawn(async move {
        let addr = format!("0.0.0.0:{port}");
        let listener = match tokio::net::TcpListener::bind(&addr).await {
            Ok(l) => l,
            Err(e) => {
                tracing::error!("health server bind {addr} failed: {e}");
                return;
            }
        };
        tracing::info!("health endpoint on http://{addr}/healthz");
        loop {
            if let Ok((mut socket, _)) = listener.accept().await {
                use tokio::io::AsyncWriteExt;
                let _ = socket
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok")
                    .await;
            }
        }
    });
}
