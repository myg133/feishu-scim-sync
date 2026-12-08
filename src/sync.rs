//! One-way reconciliation: Feishu contacts -> SkillGarden SCIM.
//!
//! Idempotency comes from `externalId`: Feishu `open_id` for users and
//! `open_department_id` for departments. No local state is kept, so restarting
//! mid-pass simply re-converges on the next run.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use crate::config::Config;
use crate::feishu::{Feishu, FeishuDept, FeishuUser};
use crate::scim::Scim;

#[derive(Debug, Default)]
pub struct Stats {
    pub departments: usize,
    pub users_seen: usize,
    pub users_created: usize,
    pub users_updated: usize,
    pub users_unchanged: usize,
    pub users_failed: usize,
    pub groups_created: usize,
    pub groups_updated: usize,
    pub groups_unchanged: usize,
    pub groups_failed: usize,
}

impl Stats {
    pub fn summary(&self) -> String {
        format!(
            "departments={} users(seen={} created={} updated={} unchanged={} failed={}) groups(created={} updated={} unchanged={} failed={})",
            self.departments,
            self.users_seen,
            self.users_created,
            self.users_updated,
            self.users_unchanged,
            self.users_failed,
            self.groups_created,
            self.groups_updated,
            self.groups_unchanged,
            self.groups_failed
        )
    }
}

pub async fn run_once(cfg: &Config, feishu: &Feishu, scim: &Scim) -> Result<Stats> {
    let mut stats = Stats::default();

    // 1. Walk the department tree breadth-first from the tenant root ("0").
    let mut departments: Vec<FeishuDept> = Vec::new();
    let mut queue: VecDeque<String> = VecDeque::from(["0".to_string()]);
    let mut visited: HashSet<String> = HashSet::new();

    while let Some(parent) = queue.pop_front() {
        let children = feishu.list_child_departments(&parent).await?;
        for dept in children {
            if visited.insert(dept.open_department_id.clone()) {
                queue.push_back(dept.open_department_id.clone());
                departments.push(dept);
            }
        }
    }
    stats.departments = departments.len();

    // 2. Collect direct members per department (also dedupes users globally).
    let mut users: BTreeMap<String, FeishuUser> = BTreeMap::new();
    let mut dept_members: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for dept in &departments {
        match feishu.list_department_users(&dept.open_department_id).await {
            Ok(list) => {
                let mut member_set = BTreeSet::new();
                for user in list {
                    member_set.insert(user.open_id.clone());
                    users.entry(user.open_id.clone()).or_insert(user);
                }
                dept_members.insert(dept.open_department_id.clone(), member_set);
            }
            Err(e) => {
                tracing::warn!("department {} users fetch failed: {e}", dept.name);
            }
        }
    }
    stats.users_seen = users.len();

    // 3. Reconcile users; keep open_id -> SCIM id for group membership.
    let mut open_to_scim: HashMap<String, String> = HashMap::new();
    // 本轮解析失败的 open_id：这些人在某个部门里时，该部门的成员关系不做增删，
    // 否则一次网络抖动就会把真人踢出组织。
    let mut unresolved: BTreeSet<String> = BTreeSet::new();
    for user in users.values() {
        match sync_user(cfg, scim, user, &mut stats).await {
            Ok(Some(id)) => {
                open_to_scim.insert(user.open_id.clone(), id);
            }
            Ok(None) => {}
            Err(e) => {
                stats.users_failed += 1;
                unresolved.insert(user.open_id.clone());
                tracing::warn!("user {} ({}) sync failed: {e}", user.name, user.open_id);
            }
        }
    }

    // 4. Mirror departments as SCIM groups (= organizations on the server).
    if cfg.sync_departments {
        for dept in &departments {
            if dept.name.trim().is_empty() {
                continue;
            }
            if dept_members
                .get(&dept.open_department_id)
                .map(|set| set.iter().any(|id| unresolved.contains(id)))
                .unwrap_or(false)
            {
                stats.groups_unchanged += 1;
                tracing::warn!(
                    "department {} skipped: contains users unresolved this pass",
                    dept.name
                );
                continue;
            }

            let member_ids: Vec<String> = dept_members
                .get(&dept.open_department_id)
                .map(|set| {
                    set.iter()
                        .filter_map(|open_id| open_to_scim.get(open_id).cloned())
                        .collect()
                })
                .unwrap_or_default();

            if let Err(e) = sync_department(cfg, scim, dept, member_ids, &mut stats).await {
                stats.groups_failed += 1;
                tracing::warn!("department {} sync failed: {e}", dept.name);
            }
        }
    }

    Ok(stats)
}

fn desired_user_body(user: &FeishuUser) -> Value {
    let mut body = json!({
        "schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"],
        "externalId": user.open_id,
        "userName": user.scim_user_name(),
        "displayName": user.name,
        "active": user.is_active(),
    });
    if let Some(email) = user.primary_email() {
        body["emails"] = json!([{ "value": email, "primary": true, "type": "work" }]);
    }
    body
}

/// Only emit operations for fields that actually differ, so a quiet pass writes
/// nothing.
fn diff_user(existing: &Value, desired: &Value) -> Vec<Value> {
    let mut ops = Vec::new();

    let current_active = existing.get("active").and_then(Value::as_bool);
    let want_active = desired.get("active").and_then(Value::as_bool);
    if current_active != want_active {
        ops.push(json!({"op": "replace", "path": "active", "value": want_active}));
    }

    for field in ["displayName", "userName"] {
        let current = existing.get(field).and_then(Value::as_str);
        let want = desired.get(field).and_then(Value::as_str);
        if want.is_some() && current != want {
            ops.push(json!({"op": "replace", "path": field, "value": want}));
        }
    }

    let current_email = existing
        .get("emails")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|e| e.get("value"))
        .and_then(Value::as_str);
    let want_email = desired
        .get("emails")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|e| e.get("value"))
        .and_then(Value::as_str);
    if want_email.is_some() && current_email != want_email {
        ops.push(json!({
            "op": "replace",
            "path": "emails",
            "value": [{ "value": want_email, "primary": true, "type": "work" }]
        }));
    }

    ops
}

async fn sync_user(
    cfg: &Config,
    scim: &Scim,
    user: &FeishuUser,
    stats: &mut Stats,
) -> Result<Option<String>> {
    let desired = desired_user_body(user);

    // 瞬时网络抖动重试一次，避免把「查不到」误判成「不存在」
    let existing = match scim.find_user(&user.open_id).await {
        Ok(v) => v,
        Err(first) => {
            tracing::debug!("user {} lookup retried after: {first}", user.name);
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            scim.find_user(&user.open_id).await?
        }
    };

    match existing {
        None => {
            if cfg.dry_run {
                tracing::info!(
                    "[dry-run] would create user {} ({}) active={}",
                    user.name,
                    user.scim_user_name(),
                    user.is_active()
                );
                stats.users_created += 1;
                return Ok(None);
            }
            match scim.create_user(&desired).await {
                Ok(id) => {
                    stats.users_created += 1;
                    tracing::info!("created user {} ({})", user.name, user.scim_user_name());
                    Ok(Some(id))
                }
                // A concurrent pass or a duplicate may race us; re-read once.
                Err(e) => match scim.find_user(&user.open_id).await? {
                    Some(res) => {
                        tracing::debug!("user {} already existed after conflict", user.name);
                        stats.users_unchanged += 1;
                        Scim::id_of(&res)
                            .map(Some)
                            .ok_or_else(|| anyhow!("existing user without id"))
                    }
                    None => Err(e),
                },
            }
        }
        Some(existing) => {
            let id = Scim::id_of(&existing).ok_or_else(|| anyhow!("existing user without id"))?;
            let ops = diff_user(&existing, &desired);
            if ops.is_empty() {
                stats.users_unchanged += 1;
                return Ok(Some(id));
            }
            if cfg.dry_run {
                tracing::info!(
                    "[dry-run] would update user {} with {} change(s)",
                    user.name,
                    ops.len()
                );
                stats.users_updated += 1;
                return Ok(Some(id));
            }
            scim.patch_user(&id, json!(ops)).await?;
            stats.users_updated += 1;
            tracing::info!("updated user {} ({} change(s))", user.name, ops.len());
            Ok(Some(id))
        }
    }
}

fn desired_group_body(dept: &FeishuDept, member_ids: &[String]) -> Value {
    json!({
        "schemas": ["urn:ietf:params:scim:schemas:core:2.0:Group"],
        "externalId": dept.open_department_id,
        "displayName": dept.name,
        "members": member_ids
            .iter()
            .map(|id| json!({ "value": id }))
            .collect::<Vec<_>>(),
    })
}

fn member_set_of(resource: &Value) -> BTreeSet<String> {
    resource
        .get("members")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("value").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

async fn sync_department(
    cfg: &Config,
    scim: &Scim,
    dept: &FeishuDept,
    member_ids: Vec<String>,
    stats: &mut Stats,
) -> Result<()> {
    let desired = desired_group_body(dept, &member_ids);

    match scim.find_group(&dept.open_department_id).await? {
        None => {
            if cfg.dry_run {
                tracing::info!(
                    "[dry-run] would create group {} with {} member(s)",
                    dept.name,
                    member_ids.len()
                );
                stats.groups_created += 1;
                return Ok(());
            }
            scim.create_group(&desired).await?;
            stats.groups_created += 1;
            tracing::info!("created group {} ({} members)", dept.name, member_ids.len());
            Ok(())
        }
        Some(existing) => {
            let id = Scim::id_of(&existing).ok_or_else(|| anyhow!("existing group without id"))?;
            let name_changed = existing.get("displayName").and_then(Value::as_str)
                != Some(dept.name.as_str());
            let want_members: BTreeSet<String> = member_ids.iter().cloned().collect();
            let members_changed = member_set_of(&existing) != want_members;

            if !name_changed && !members_changed {
                stats.groups_unchanged += 1;
                return Ok(());
            }
            if cfg.dry_run {
                tracing::info!(
                    "[dry-run] would update group {} (name_changed={} members_changed={})",
                    dept.name,
                    name_changed,
                    members_changed
                );
                stats.groups_updated += 1;
                return Ok(());
            }
            scim.replace_group(&id, &desired).await?;
            stats.groups_updated += 1;
            tracing::info!("updated group {} ({} members)", dept.name, member_ids.len());
            Ok(())
        }
    }
}
