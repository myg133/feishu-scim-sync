//! Runtime configuration, all from environment variables.

use anyhow::{Context, Result};

#[derive(Clone, Debug)]
pub struct Config {
    pub feishu_app_id: String,
    pub feishu_app_secret: String,
    pub sg_base_url: String,
    pub sg_tenant_slug: String,
    pub sg_scim_token: String,
    /// Sync period in minutes. Default 15.
    pub interval_minutes: u64,
    /// Mirror Feishu departments as SCIM groups (which materialise as
    /// organizations inside SkillGarden). Default true.
    pub sync_departments: bool,
    /// Log what would happen without writing anything.
    pub dry_run: bool,
    /// Run a single pass and exit (handy for a k8s Job or a first smoke test).
    pub once: bool,
    pub health_port: u16,
    /// `open_id` (default) or `user_id`.
    pub user_id_type: String,
}

fn env_required(key: &str) -> Result<String> {
    std::env::var(key)
        .with_context(|| format!("missing required env var {key}"))
        .map(|v| v.trim().to_string())
        .and_then(|v| {
            if v.is_empty() {
                anyhow::bail!("env var {key} is empty")
            } else {
                Ok(v)
            }
        })
}

fn env_bool(key: &str, default: bool) -> bool {
    match std::env::var(key) {
        Ok(v) => matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        Err(_) => default,
    }
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let interval_minutes = std::env::var("SYNC_INTERVAL_MINUTES")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(15)
            .max(1);

        let health_port = std::env::var("HEALTH_PORT")
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .unwrap_or(8080);

        Ok(Self {
            feishu_app_id: env_required("FEISHU_APP_ID")?,
            feishu_app_secret: env_required("FEISHU_APP_SECRET")?,
            sg_base_url: env_required("SG_BASE_URL")?.trim_end_matches('/').to_string(),
            sg_tenant_slug: env_required("SG_TENANT_SLUG")?,
            sg_scim_token: env_required("SG_SCIM_TOKEN")?,
            interval_minutes,
            sync_departments: env_bool("SYNC_DEPARTMENTS", true),
            dry_run: env_bool("DRY_RUN", false),
            once: env_bool("RUN_ONCE", false),
            health_port,
            user_id_type: std::env::var("FEISHU_USER_ID_TYPE")
                .unwrap_or_else(|_| "open_id".to_string()),
        })
    }
}
