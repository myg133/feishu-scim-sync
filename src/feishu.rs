//! Minimal Feishu (Lark) contact API client: tenant token, departments, users.

use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex;

const BASE: &str = "https://open.feishu.cn/open-apis";
/// Feishu returns this code when the tenant/interface rate limit is hit.
const CODE_RATE_LIMITED: i64 = 99991400;

pub struct Feishu {
    http: reqwest::Client,
    app_id: String,
    app_secret: String,
    user_id_type: String,
    token: Mutex<Option<(String, Instant)>>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct UserStatus {
    #[serde(default)]
    pub is_activated: Option<bool>,
    #[serde(default)]
    pub is_resigned: Option<bool>,
    #[serde(default)]
    pub is_frozen: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FeishuUser {
    pub open_id: String,
    #[serde(default)]
    #[allow(dead_code)] // 排障与后续映射保留
    pub user_id: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub enterprise_email: Option<String>,
    #[serde(default)]
    pub employee_no: Option<String>,
    #[serde(default)]
    pub status: Option<UserStatus>,
    #[serde(default)]
    #[allow(dead_code)] // 部门归属校验用
    pub department_ids: Vec<String>,
}

impl FeishuUser {
    /// Resigned, frozen or explicitly deactivated people are mirrored as
    /// `active = false` instead of being deleted.
    pub fn is_active(&self) -> bool {
        let status = self.status.clone().unwrap_or_default();
        if status.is_resigned.unwrap_or(false) || status.is_frozen.unwrap_or(false) {
            return false;
        }
        status.is_activated.unwrap_or(true)
    }

    pub fn primary_email(&self) -> Option<&str> {
        self.email
            .as_deref()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| self.enterprise_email.as_deref().filter(|v| !v.trim().is_empty()))
    }

    /// SCIM requires `userName`; fall back so a person without email still syncs.
    pub fn scim_user_name(&self) -> String {
        if let Some(email) = self.primary_email() {
            return email.to_string();
        }
        if let Some(no) = self.employee_no.as_deref().filter(|v| !v.trim().is_empty()) {
            return no.to_string();
        }
        self.open_id.clone()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct FeishuDept {
    pub open_department_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    #[allow(dead_code)] // 部门树排障用
    pub parent_department_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct Envelope<T> {
    code: i64,
    #[serde(default)]
    msg: String,
    data: Option<T>,
}

/// `auth/v3/tenant_access_token/internal` 的响应是**顶层字段**，
/// 不像 contact 接口那样包一层 data。
#[derive(Deserialize)]
struct TokenResponse {
    code: i64,
    #[serde(default)]
    msg: String,
    #[serde(default)]
    tenant_access_token: String,
    #[serde(default)]
    expire: i64,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct Page<T> {
    #[serde(default)]
    items: Vec<T>,
    #[serde(default)]
    has_more: bool,
    #[serde(default)]
    page_token: Option<String>,
}

impl Feishu {
    pub fn new(app_id: String, app_secret: String, user_id_type: String) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            http,
            app_id,
            app_secret,
            user_id_type,
            token: Mutex::new(None),
        })
    }

    async fn tenant_token(&self) -> Result<String> {
        {
            let guard = self.token.lock().await;
            if let Some((token, expires_at)) = guard.as_ref() {
                if Instant::now() < *expires_at {
                    return Ok(token.clone());
                }
            }
        }

        let resp = self
            .http
            .post(format!("{BASE}/auth/v3/tenant_access_token/internal"))
            .json(&json!({ "app_id": self.app_id, "app_secret": self.app_secret }))
            .send()
            .await
            .context("tenant_access_token request failed")?;

        let body: TokenResponse = resp
            .json()
            .await
            .with_context(|| "tenant token: response was not JSON")?;
        if body.code != 0 {
            return Err(anyhow!(
                "tenant_access_token rejected: {} {}",
                body.code,
                body.msg
            ));
        }
        if body.tenant_access_token.is_empty() {
            return Err(anyhow!(
                "tenant_access_token: empty token (check App ID/Secret and app release status)"
            ));
        }

        // Refresh a minute early so a long pass never uses an expired token.
        let ttl = (body.expire.max(60) - 60) as u64;
        let mut guard = self.token.lock().await;
        *guard = Some((
            body.tenant_access_token.clone(),
            Instant::now() + Duration::from_secs(ttl),
        ));
        Ok(body.tenant_access_token)
    }

    async fn get<T: for<'de> Deserialize<'de>>(&self, url: &str, query: &[(&str, String)]) -> Result<T> {
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            let token = self.tenant_token().await?;
            let resp = self
                .http
                .get(url)
                .bearer_auth(&token)
                .query(query)
                .send()
                .await
                .with_context(|| format!("GET {url} failed"))?;

            let status = resp.status();
            let body: Envelope<T> = match resp.json().await {
                Ok(v) => v,
                Err(e) => {
                    return Err(anyhow!("GET {url}: bad JSON (status {status}): {e}"));
                }
            };

            if body.code == CODE_RATE_LIMITED && attempt <= 5 {
                let backoff = Duration::from_secs(2u64.pow(attempt));
                tracing::warn!("feishu rate limited, retrying in {:?}", backoff);
                tokio::time::sleep(backoff).await;
                continue;
            }
            if body.code != 0 {
                return Err(anyhow!("GET {url} failed: {} {}", body.code, body.msg));
            }
            return body
                .data
                .ok_or_else(|| anyhow!("GET {url}: empty data payload"));
        }
    }

    /// Direct children of `parent_id` ("0" is the tenant root).
    pub async fn list_child_departments(&self, parent_id: &str) -> Result<Vec<FeishuDept>> {
        let url = format!("{BASE}/contact/v3/departments/{parent_id}/children");
        let mut out = Vec::new();
        let mut page_token: Option<String> = None;

        loop {
            let mut query = vec![
                ("page_size", "50".to_string()),
                ("department_id_type", "open_department_id".to_string()),
                ("user_id_type", self.user_id_type.clone()),
            ];
            if let Some(t) = &page_token {
                query.push(("page_token", t.clone()));
            }
            let page: Page<FeishuDept> = self.get(&url, &query).await?;
            out.extend(page.items);
            match (page.has_more, page.page_token) {
                (true, Some(t)) => page_token = Some(t),
                _ => break,
            }
        }
        Ok(out)
    }

    /// Direct members of a department.
    pub async fn list_department_users(&self, dept_id: &str) -> Result<Vec<FeishuUser>> {
        let url = format!("{BASE}/contact/v3/users");
        let mut out = Vec::new();
        let mut page_token: Option<String> = None;

        loop {
            let mut query = vec![
                ("department_id", dept_id.to_string()),
                ("page_size", "50".to_string()),
                ("department_id_type", "open_department_id".to_string()),
                ("user_id_type", self.user_id_type.clone()),
            ];
            if let Some(t) = &page_token {
                query.push(("page_token", t.clone()));
            }
            let page: Page<FeishuUser> = self.get(&url, &query).await?;
            out.extend(page.items);
            match (page.has_more, page.page_token) {
                (true, Some(t)) => page_token = Some(t),
                _ => break,
            }
        }
        Ok(out)
    }
}
