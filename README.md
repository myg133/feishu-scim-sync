# 飞书 → SkillGarden 通讯录同步

单向同步服务：把飞书（Lark）的组织架构同步进 SkillGarden 的 SCIM 2.0 端点。

```
飞书通讯录 ──(本服务，主动拉取)──▶ SkillGarden SCIM
```

## 为什么是单向

SkillGarden 是 SCIM **服务端**（被写方），本服务是 SCIM **客户端**。数据方向永远是
「飞书 → SkillGarden」：本服务拉飞书，再写进 SkillGarden。SkillGarden 不会反向推数据回来。

## 为什么不需要界面

它是个常驻同步任务，没有交互：

| 界面通常负责 | 这里的替代 |
|---|---|
| 配参数 | 环境变量 + k8s Secret |
| 看同步结果 | 结构化日志（每轮 created/updated/unchanged/failed） |
| 手动跑一次 | `RUN_ONCE=true` 起一个 Job，或重启 Pod |

## 快速开始

```bash
export FEISHU_APP_ID=cli_xxx
export FEISHU_APP_SECRET=xxx
export SG_BASE_URL=https://skill-garden.example.com
export SG_TENANT_SLUG=anchnet
export SG_SCIM_TOKEN=scim_xxx

# 先干跑：只打印将要做什么，不写任何数据
DRY_RUN=true RUN_ONCE=true RUST_LOG=info ./feishu-scim-sync

# 确认无误后正式跑一次
RUN_ONCE=true ./feishu-scim-sync

# 常驻（每 15 分钟一轮）
./feishu-scim-sync
```

## 配置

| 变量 | 必填 | 默认 | 说明 |
|---|---|---|---|
| `FEISHU_APP_ID` | ✅ | - | 自建应用 App ID |
| `FEISHU_APP_SECRET` | ✅ | - | 自建应用 App Secret |
| `SG_BASE_URL` | ✅ | - | SkillGarden 地址，如 `https://skill-garden.example.com` |
| `SG_TENANT_SLUG` | ✅ | - | 目标租户 slug，如 `anchnet` |
| `SG_SCIM_TOKEN` | ✅ | - | 租户详情页生成的 SCIM token（`scim_...`） |
| `SYNC_INTERVAL_MINUTES` | | `15` | 同步周期（分钟），最小 1 |
| `SYNC_DEPARTMENTS` | | `true` | 是否把部门同步为 SCIM Group |
| `DRY_RUN` | | `false` | 只打印，不写入 |
| `RUN_ONCE` | | `false` | 跑一轮就退出 |
| `HEALTH_PORT` | | `8080` | `/healthz` 监听端口 |
| `FEISHU_USER_ID_TYPE` | | `open_id` | 一般不用改 |

## 数据映射

### 用户

| SCIM 字段 | 飞书字段 | 备注 |
|---|---|---|
| `externalId` | `open_id` | **幂等键**，改邮箱/改名都不会丢关联 |
| `userName` | `email` → `employee_no` → `open_id` | 依次回退，避免空值被拒 |
| `displayName` | `name` | |
| `emails[0].value` | `email` / `enterprise_email` | |
| `active` | 取反：`is_resigned` / `is_frozen` / `is_activated` | 离职、冻结 → `active=false` |

### 部门

| SCIM Group 字段 | 飞书字段 |
|---|---|
| `externalId` | `open_department_id` |
| `displayName` | 部门 `name` |
| `members[].value` | 该部门直属成员的 SCIM 用户 id |

> **注意语义**：SkillGarden 里 SCIM Group 落库为**组织（Organization）**。
> 开启 `SYNC_DEPARTMENTS` 后，每个飞书部门会在系统里出现为一个组织。
> 不需要这个行为就设 `SYNC_DEPARTMENTS=false`。

## 行为细节

- **无状态**：不落本地库。幂等靠 `externalId`，重启后下一轮自动收敛。
- **只写变更**：先读现有资源，字段没变就不写。
- **离职不删除**：飞书里消失或离职的人被置为 `active=false`，保留历史归属和审计。
- **失败隔离**：单个用户/部门失败只记日志，不中断整轮。
- **限流退避**：命中飞书 `99991400` 时指数退避重试（最多 5 次）。
- **单飞**：常驻模式下串行执行，不会两轮重叠。

## 飞书侧前置

1. 自建应用，拿到 `App ID` / `App Secret`
2. 开通**应用身份**权限（飞书实际返回的 scope 名，与用户身份那套不同）：

   | 权限码 | 用途 |
   |---|---|
   | `contact:contact:readonly_as_app` 或 `contact:contact.base:readonly` | 以应用身份读取通讯录 |
   | `contact:department.organize:readonly` | 读取部门组织架构 |
   | `contact:user.base:readonly` | 用户基本信息 |
   | `contact:user.email:readonly` | 用户邮箱 |

   缺权限时飞书会返回 `99991672` 并附上申请链接，直接点开即可。
3. **数据权限**里把通讯录授权范围放开到需要同步的部门（这一步不做会同步不到人）
4. 创建版本并审核通过

## 部署

见 `deploy/k8s.yaml`：单副本 Deployment + Secret，不需要 Ingress（只出不进）。

```bash
kubectl -n skill-garden create secret generic feishu-scim-sync \
  --from-literal=FEISHU_APP_ID=cli_xxx \
  --from-literal=FEISHU_APP_SECRET=xxx \
  --from-literal=SG_BASE_URL=https://skill-garden.example.com \
  --from-literal=SG_TENANT_SLUG=anchnet \
  --from-literal=SG_SCIM_TOKEN=scim_xxx

kubectl apply -f deploy/k8s.yaml
```

## 排障

| 现象 | 排查 |
|---|---|
| `tenant_access_token rejected` | App ID/Secret 错，或应用未发布 |
| `permission denied` / 拉到 0 人 | 应用权限或**通讯录数据范围**没配 |
| `SCIM create user failed: 400` | `userName` 为空或格式不被接受；看日志里的 open_id |
| `already exists` 类 409 | 正常情况下会被自动重试并转为更新 |
| 组织页出现大量同名组织 | 飞书存在同名部门；`externalId` 不同所以各自独立，必要时改造命名 |
