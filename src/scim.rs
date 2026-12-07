//! Thin SCIM 2.0 client for SkillGarden's tenant-scoped endpoints.
//!
//! SkillGarden is the SCIM *server*; this service is the client. Groups map to
//! organizations on that side, users map to identities.

use anyhow::{anyhow, Context, Result};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

pub struct Scim {
    http: Client,
    base: String,
    token: String,
}

impl Scim {
    pub fn new(sg_base_url: &str, tenant_slug: &str, token: &str) -> Result<Self> {
        let http = Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()?;
        Ok(Self {
            http,
            base: format!("{sg_base_url}/scim/v2/{tenant_slug}"),
            token: token.to_string(),
        })
    }

    async fn get(&self, path: &str, query: &[(&str, String)]) -> Result<(StatusCode, Value)> {
        let resp = self
            .http
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .query(query)
            .send()
            .await
            .with_context(|| format!("SCIM GET {path}"))?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        Ok((status, body))
    }

    async fn send(&self, method: reqwest::Method, path: &str, body: &Value) -> Result<(StatusCode, Value)> {
        let resp = self
            .http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .header("Content-Type", "application/scim+json")
            .json(body)
            .send()
            .await
            .with_context(|| format!("SCIM {path}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let body: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
        Ok((status, body))
    }



    /// Full SCIM resource carrying this `externalId`, if any.
    pub async fn find_user(&self, external_id: &str) -> Result<Option<Value>> {
        let (status, body) = self
            .get(
                "/Users",
                &[("filter", format!("externalId eq \"{external_id}\""))],
            )
            .await?;
        if !status.is_success() {
            return Err(anyhow!("SCIM user lookup failed: {status} {body}"));
        }
        Ok(body
            .get("Resources")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .cloned())
    }

    pub async fn create_user(&self, body: &Value) -> Result<String> {
        let (status, resp) = self.send(reqwest::Method::POST, "/Users", body).await?;
        if status.is_success() {
            return resp
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| anyhow!("SCIM create user returned no id: {resp}"));
        }
        Err(anyhow!("SCIM create user failed: {status} {resp}"))
    }

    pub async fn patch_user(&self, id: &str, operations: Value) -> Result<()> {
        let body = json!({
            "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
            "Operations": operations,
        });
        let (status, resp) = self
            .send(reqwest::Method::PATCH, &format!("/Users/{id}"), &body)
            .await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(anyhow!("SCIM patch user {id} failed: {status} {resp}"))
        }
    }

    /// Full SCIM group resource carrying this `externalId`, if any.
    pub async fn find_group(&self, external_id: &str) -> Result<Option<Value>> {
        let (status, body) = self
            .get(
                "/Groups",
                &[("filter", format!("externalId eq \"{external_id}\""))],
            )
            .await?;
        if !status.is_success() {
            return Err(anyhow!("SCIM group lookup failed: {status} {body}"));
        }
        Ok(body
            .get("Resources")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .cloned())
    }

    /// Extracts the `id` field from a SCIM resource.
    pub fn id_of(resource: &Value) -> Option<String> {
        resource
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
    }

    pub async fn create_group(&self, body: &Value) -> Result<String> {
        let (status, resp) = self.send(reqwest::Method::POST, "/Groups", body).await?;
        if status.is_success() {
            return resp
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| anyhow!("SCIM create group returned no id: {resp}"));
        }
        Err(anyhow!("SCIM create group failed: {status} {resp}"))
    }

    /// Full replace: used to reconcile membership in one call.
    pub async fn replace_group(&self, id: &str, body: &Value) -> Result<()> {
        let (status, resp) = self
            .send(reqwest::Method::PUT, &format!("/Groups/{id}"), body)
            .await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(anyhow!("SCIM replace group {id} failed: {status} {resp}"))
        }
    }
}
