# 接口契约样本（脱敏）

更新：2026-12-24。状态：M0 契约基线，样本来自对当前实现的逐项核对，尚未在本地重新抓取 HTTP 响应（本机无 PostgreSQL），也未与旧 PHP 接口逐字段实测对拍。

依据来源：

- `backend-rust/src/api/mod.rs`（路由、状态码、错误文案、Cookie、兜底）
- `backend-rust/src/api/results.rs`、`presenter.rs`、`session.rs`、`openapi.rs`
- `backend-rust/src/store/mod.rs`（`/api/services`、`/api/settings/qilan`、开放接口数据）
- `docs/open-api.md`（对外接口签名与字段契约）
- 前端调用约定：`frontend/src/lib/api.ts`、`frontend/src/hooks/use-results.ts`、`frontend/src/lib/results-query.ts`

样本约定：

- 所有 IP 使用 RFC 5737 文档地址（`203.0.113.0/24`、`198.51.100.0/24`），节点身份、Cookie、签名均为合成值。
- 所有 JSON 响应由 `serde_json` 紧凑序列化并在末尾追加一个 `\n`；下面单行示例与线上字节一致，长响应为便于阅读按缩进展示字段结构，实际仍是单行。
- 除特别注明外，JSON 响应头为 `Content-Type: application/json; charset=utf-8`；标注 `no-store` 的响应同时带 `Cache-Control: no-store`。
- 入口分层：浏览器只访问 Web 服务（`deploy/web`，容器端口 8080）。Web 把 `/api` 与 `/api/*` 原样反代到 `node-explorer:3001`（保留方法、原始查询串、Cookie、Authorization 与自定义头），其余路径由 nginx 提供静态文件；API 本身不再提供任何页面或静态资源。

## 0. 通用错误与兜底

| 场景 | 状态 | 响应体 | 响应头 |
| --- | --- | --- | --- |
| 未知 `/api/*` 路径，或已知路由的方法不匹配（如 `POST /api/results`） | 404 | `{"error":"接口不存在。"}` | JSON，无 `Cache-Control` |
| 未知 `/api/open/*` 路径或方法不匹配 | 404 | `{"error":"接口不存在。"}` | JSON + `no-store` |
| 直接访问 API 的非 `/api` 路径（如 `GET /`、`GET /login`） | 404 | `404 page not found\n` | `Content-Type: text/plain; charset=utf-8`、`X-Content-Type-Options: nosniff` |
| 需要登录的接口未带有效会话 | 401 | `{"code":"UNAUTHENTICATED","error":"请先登录。"}` | JSON + `no-store` |
| 登录态接口缺少或错误的 `X-Node-Explorer: 1` 请求头 | 403 | `{"error":"请求来源无效。"}` | JSON + `no-store` |
| 请求体超过 2 MiB 或读取失败 | 400 | `{"error":"请求体无效。"}` | JSON + `no-store` |

说明：

- 方法不匹配返回 404 而不是 405，沿用旧 PHP catch-all 语义（`method_not_allowed_fallback`）。
- 401 时前端 `api.ts` 派发未授权事件，`App.tsx` 跳转登录页；登录失败本身仍由登录页就地提示，不触发跳转。
- Web 层：`/`、`/login`、`/services`、`/settings`（含末尾 `/`）返回 `index.html` 且 `Cache-Control: no-cache`；`/assets/*` 长缓存且缺失返回 404；未知路径与不存在的静态后缀直接 404，不回退 HTML。

## 1. 健康检查

### GET `/api/health`

无需登录、无需自定义头。

```http
HTTP/1.1 200 OK
Content-Type: application/json; charset=utf-8

{"status":"ok"}
```

## 2. 服务状态

### GET `/api/services`

| 条件 | 状态 | 响应体 |
| --- | --- | --- |
| 未登录 | 401 | `{"code":"UNAUTHENTICATED","error":"请先登录。"}` |
| 正常 | 200 | 见下方样本（`no-store`） |
| 数据库读取失败 | 503 | `{"code":"MONITOR_UNAVAILABLE","error":"服务监控暂时无法读取，请稍后重试。"}` |

`200` 样本（五条服务固定顺序：`api`、`source-ingest`、`exit-provision`、`exit-attributes`、`node-liveness`；此处只展开第一条和最后一条，其余同构）：

```json
{
  "generatedAt": "2026-12-24T08:00:00+00:00",
  "services": [
    {
      "id": "api",
      "name": "节点 API",
      "description": "提供节点列表与监控接口",
      "status": "healthy",
      "updatedAt": "2026-12-24T08:00:00+00:00",
      "message": "心跳正常"
    },
    {
      "id": "node-liveness",
      "name": "节点测活",
      "description": "独立使用 Xray / Mihomo 更新节点可用状态",
      "status": "unknown",
      "updatedAt": null,
      "message": "尚未收到服务心跳"
    }
  ],
  "liveness": {
    "xrayQueued": null,
    "mihomoQueued": null,
    "inFlight": null,
    "lastDurationSeconds": null,
    "peakRssMb": null,
    "kernelStarts": null,
    "kernelFailures": null,
    "pgWaitMs": null,
    "lastCompletedAt": null,
    "cycleStartedAt": null,
    "results": {
      "reachable": 0,
      "unreachable": 0,
      "config_error": 0,
      "infrastructure": 0
    },
    "visibility": {
      "published": 0,
      "unavailable": 0,
      "expired": 0,
      "unverified": 0,
      "unverifiedExit": 0
    }
  }
}
```

约定：

- `status` 取值：`healthy`（90 秒内有心跳且 `running=true`、无 `error`/`sourceWarning`）、`degraded`（心跳新鲜但报告异常或准备中）、`stale`（超过 90 秒无心跳）、`unknown`（从未写入心跳）。
- 时间字段格式固定为 `%Y-%m-%dT%H:%M:%S+00:00`（UTC，无毫秒），`unknown` 时 `updatedAt` 为 `null`。
- `liveness` 只暴露以上白名单数值/时间字段；`results` 由 `node-liveness` 心跳载荷的 `counts` 聚合，`visibility` 来自实时视图统计。无心跳载荷时数值为 `0`、其余字段为 `null`。

## 3. 会话与鉴权

### GET `/api/auth/session`

| 条件 | 状态 | 响应体（`no-store`） |
| --- | --- | --- |
| 未带 Cookie 或 Cookie 无效 | 200 | `{"authenticated":false,"configured":true}` |
| 有效会话 Cookie | 200 | `{"authenticated":true,"configured":true}` |
| 服务端未配置账号 | 200 | `{"authenticated":false,"configured":false}` |

### POST `/api/auth/login`

请求头：`X-Node-Explorer: 1`；请求体支持 `application/json` 或 `application/x-www-form-urlencoded`（均为 `username`、`password` 两个字段）。

```http
POST /api/auth/login HTTP/1.1
X-Node-Explorer: 1
Content-Type: application/json

{"username":"admin","password":"<合成密码>"}
```

成功：

```http
HTTP/1.1 200 OK
Content-Type: application/json; charset=utf-8
Cache-Control: no-store
Set-Cookie: node_explorer_session=<signed-token>; Path=/; HttpOnly; SameSite=Strict; Secure

{"authenticated":true}
```

失败：

| 条件 | 状态 | 响应体（均 `no-store`） |
| --- | --- | --- |
| 缺少或错误的 `X-Node-Explorer: 1` | 403 | `{"error":"请求来源无效。"}` |
| 未配置账号或哈希不是合法 bcrypt | 503 | `{"error":"管理员尚未配置登录账号，请完成服务端登录配置。"}` |
| 同 IP 15 分钟内第 11 次尝试（成功也计数） | 429 | `{"error":"登录尝试过于频繁，请 15 分钟后再试。"}` |
| 账号或密码错误（含空密码、密码超过 1024 字节） | 401 | `{"error":"账号或密码错误。"}` |

### POST `/api/auth/logout`

请求头：`X-Node-Explorer: 1`；不要求已登录。

```http
HTTP/1.1 200 OK
Content-Type: application/json; charset=utf-8
Cache-Control: no-store
Set-Cookie: node_explorer_session=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0; Secure

{"authenticated":false}
```

缺少 `X-Node-Explorer: 1` 时 403 `{"error":"请求来源无效。"}`。

会话约定：

- Cookie 名 `node_explorer_session`；`AUTH_COOKIE_SECURE=true`（默认）时带 `Secure`，本地 HTTP 开发设为 `false` 时不带。
- 会话为无状态 HMAC 签名令牌：`base64url(payload).base64url(HMAC-SHA256)`，payload 为 `{"v":"<版本>","exp":<Unix 秒>}`；版本由 `AUTH_USERNAME` 与 `AUTH_PASSWORD_HASH` 计算，因此改账号/改哈希或重启 API 进程都会令旧 Cookie 立即失效（等效于旧实现的“重启即登出”）。
- 有效期 28800 秒（8 小时）。

## 4. 节点结果与复制链接

### GET `/api/results`

需要登录。查询参数（均可省略除非另注；同类多值用逗号分隔，空值忽略）：

| 参数 | 说明 |
| --- | --- |
| `page` / `limit` | 正整数；`limit` 默认 50（`API_DEFAULT_LIMIT`），最大 200（`API_MAX_LIMIT`）。**只要带了 `page` 或 `limit` 任一键即进入分页/筛选路径** |
| `q` | 关键词，转小写并去首尾空白 |
| `country` `type` `network` `source` `ipSource` `ipAttributes` `media` | 逗号分隔多选 |
| `features` | 逗号分隔，取值 `tls`、`reality`、`udp` |
| `minSpeed` | 非负有限数 |
| `sort` | `preferred`、`country`、`name`、`type`、`source`、`speed`、`asnOrganization`、`ipSource`、`ipAttributes`、`ippure`、`trafficRatio` |
| `direction` | 省略或 `desc` 为降序，`asc` 为升序 |

| 条件 | 状态 | 响应体 |
| --- | --- | --- |
| 未登录 | 401 | `{"code":"UNAUTHENTICATED","error":"请先登录。"}` |
| 分页/筛选/排序参数任一非法（含 `limit > API_MAX_LIMIT`、未知 `sort`/`features`、负数 `minSpeed`） | 400 | `{"error":"节点分页、筛选或排序参数无效。"}`（`no-store`） |
| 读取实时视图或当页 payload 失败 | 503 | `{"code":"READ_FAILED","error":"节点数据暂时无法读取，请稍后刷新重试。"}`（`no-store`） |
| 正常 | 200 | 见下方样本（`no-store`） |

请求：`GET /api/results?page=1&limit=50&country=HK&sort=speed&direction=desc`

`200` 样本（字段结构；`nodes` 只展开 1 条裁剪后的节点）：

```json
{
  "speedTest": true,
  "mediaCheck": true,
  "totalNodes": 2,
  "summary": {
    "countries": 1,
    "maxSpeed": 152.4,
    "median": 96.2
  },
  "facets": {
    "country": [{"value": "HK", "label": "中国香港特别行政区", "count": 2}],
    "type": [{"value": "VLESS", "label": "VLESS", "count": 2}],
    "network": [{"value": "WS", "label": "WS", "count": 2}],
    "source": [{"value": "demo-source", "label": "demo-source", "count": 2}],
    "ipSource": [{"value": "原生IP", "label": "原生IP", "count": 1}],
    "ipAttributes": [{"value": "住宅IP", "label": "住宅IP", "count": 1}],
    "features": [
      {"value": "tls", "label": "TLS", "count": 2},
      {"value": "reality", "label": "Reality", "count": 0},
      {"value": "udp", "label": "UDP", "count": 1}
    ],
    "media": [{"value": "NETFLIX", "label": "NETFLIX", "count": 1}]
  },
  "nodes": [
    {
      "identity": "demo-node-0001",
      "hasOriginalLink": true,
      "name": "香港 01 | 演示",
      "type": "vless",
      "server": "203.0.113.10",
      "port": "443",
      "sni": "example.invalid",
      "tls": true,
      "udp": true,
      "network": "ws",
      "speed": 152.4,
      "country": "HK",
      "ip": "203.0.113.10",
      "subTag": "demo",
      "details": [{"k": "协议", "v": "VLESS"}],
      "ippure": {
        "classification": {"version": 8, "ip": "203.0.113.10", "checkedAt": "2026-12-24T07:30:00+00:00", "state": "success"},
        "checkedAt": "2026-12-24T07:30:00+00:00",
        "attempts": 1,
        "status": "success",
        "ip": "203.0.113.10",
        "asn": "AS64500",
        "asnOrganization": "Example Network",
        "source": "原生IP",
        "attributes": ["住宅IP"],
        "humanPercent": 80,
        "botPercent": 20,
        "trafficRatioStatus": "success",
        "score": 5,
        "country": "HK",
        "addressFamily": 4
      },
      "connectivity": {"checkedAt": "2026-12-24T07:45:00+00:00", "reachable": true, "confirmedDead": false},
      "exit": {"ip": "203.0.113.10", "checkedAt": "2026-12-24T07:40:00+00:00", "version": 4, "verified": true},
      "lifecycle": {"status": "active"},
      "speedTest": true,
      "mediaCheck": true
    }
  ],
  "total": 1,
  "page": 1,
  "limit": 50
}
```

约定：

- `totalNodes`、`summary`、`facets` 始终基于全部可用节点；`total`、`nodes` 受筛选影响；`page`、`limit` 为生效值。筛选后 `total` 为 0 时返回 `nodes: []`、`page: 1`、`limit` 保持请求值。
- 请求页码超过末页时夹到最后一页（返回末页数据并回显夹取后的 `page`），不会返回空页。
- 排序并列时始终以 `identity` 字节序升序作为最终决胜键，保证分页稳定。
- 节点字段按存在性输出；`rawLink`、`generatedLink`、`rawConfig` 永不出现在响应中，链接获取走 `/api/nodes/link`。`hasOriginalLink` 表示是否存在非空原始链接，供“复制原始链接/生成链接”展示使用。
- **兼容性注意**：请求既不带 `page` 也不带 `limit` 时，`resolve_page` 返回全部可用节点、`total = totalNodes`、`page = 0`、`limit = 0`，并忽略其余筛选/排序参数。这是沿用旧实现的路径，当前前端每次都会同时发送 `page` 与 `limit`，新调用方不应依赖无分页分支。
- 默认 `RESULTS_CACHE_MS=5000`：facts 快照在 5 秒内复用，当页 payload 每次实时单查。相对旧 PHP 的可见差异是极端并发下数据最多滞后 5 秒，不改变“只返回当前可用节点”的语义。
- `facets` 各桶按 `count` 降序、`value` 自然序升序；`features` 固定输出 TLS、Reality、UDP 三项（无节点时 `count: 0`）。`country` 的 `label` 为地区中文名，`type`/`network` 的 `label` 为大写，其余 `label` 与 `value` 相同。

### POST `/api/nodes/link`

需要登录；请求头 `X-Node-Explorer: 1`；请求体 JSON 或表单字段 `identity`（1–512 字节）。

```http
POST /api/nodes/link HTTP/1.1
Cookie: node_explorer_session=<signed-token>
X-Node-Explorer: 1
Content-Type: application/json

{"identity":"demo-node-0001"}
```

| 条件 | 状态 | 响应体 |
| --- | --- | --- |
| 未登录 | 401 | `{"code":"UNAUTHENTICATED","error":"请先登录。"}` |
| 缺少 `X-Node-Explorer: 1` | 403 | `{"error":"请求来源无效。"}` |
| `identity` 为空或超过 512 字节 | 400 | `{"error":"节点标识无效。"}` |
| 节点已不在实时视图（消失/退役/不可用） | 404 | `{"error":"节点已失效，请刷新列表。"}` |
| 节点存在但原始与生成链接都为空 | 422 | `{"error":"此节点暂无可用的节点链接。"}` |
| 查询失败 | 503 | `{"code":"READ_FAILED","error":"节点数据暂时无法读取，请稍后刷新重试。"}` |
| 成功 | 200 | `{"format":"link","content":"<原始链接或生成链接>"}`（`no-store`） |

成功样本：

```json
{"format":"link","content":"vless://00000000-0000-0000-0000-000000000000@203.0.113.10:443?encryption=none&security=tls&sni=example.invalid&type=ws#demo"}
```

链接优先取非空 `rawLink`，否则 `generatedLink`，逐字返回不重写。前端复制成功提示沿用既有文案；404 时提示节点已失效并刷新列表。

## 5. Qilan 设置

所有方法都要求已登录；`POST` 与 `DELETE` 还要求 `X-Node-Explorer: 1`（缺失返回 403 `{"error":"请求来源无效。"}`）。响应均 `no-store`。

### GET `/api/settings/qilan`

未配置：

```json
{"configured":false,"updatedAt":null,"source":"server"}
```

已配置：

```json
{"configured":true,"updatedAt":"2026-12-24T07:10:00.123456789+00:00","source":"settings"}
```

读取失败：503 `{"code":"SETTINGS_UNAVAILABLE","error":"设置暂时无法读取，请稍后重试。"}`（保存失败文案为“设置保存失败，请稍后重试。”，清除失败为“设置清除失败，请稍后重试。”）。

### POST `/api/settings/qilan`

请求体字段 `session`（JSON 或表单）。接受裸值、`session=<value>`、完整 `Cookie: session=<value>; ...` 或带 `Cookie:` 前缀的粘贴文本；只保留 `session` 这一个 Cookie 的值。保存后的响应与“已配置”的 GET 相同。

成功请求：

```http
POST /api/settings/qilan HTTP/1.1
Cookie: node_explorer_session=<signed-token>
X-Node-Explorer: 1
Content-Type: application/json

{"session":"Cookie: session=<qilan-session-value>; Path=/"}
```

| 校验失败条件 | 状态 | 响应体 |
| --- | --- | --- |
| 去空白后为空 | 400 | `{"error":"请粘贴 Qilan 的 session Cookie。"}` |
| 含非 ASCII 字符、控制字符、空白或 `;`（清理后），或超过 4096 字节 | 400 | `{"error":"Cookie 包含无效字符。"}` / `{"error":"Cookie 内容过长。"}` |
| 形态像 Cookie 头但找不到非空 `session` 字段 | 400 | `{"error":"粘贴的 Cookie 中没有 session 字段。"}` |

### DELETE `/api/settings/qilan`

无请求体。成功：

```json
{"configured":false,"updatedAt":null,"source":"server"}
```

约定：

- 值写入 `node_explorer_settings` 的 `qilan.session` 键；任何接口响应都不回显该值，日志只记录状态与错误，不含 Cookie 明文。
- 保存或清空后由后续采集周期生效：`node-source` 每轮优先读取面板值（响应 `source: "settings"`），清除后回退到 `QILAN_SESSION` / `QILAN_SESSION_FILE`（响应 `source: "server"`）。

## 6. 开放接口（`/api/open/v1/*`）

鉴权与签名算法见 `docs/open-api.md`。请求头：`X-App-Id`、`X-Timestamp`、`X-Nonce`、`X-Signature`；仅接受无请求体的 `GET`。

校验向量（来自 `docs/open-api.md`，仅用于验证签名实现，时间戳已过期）：

```text
secret     = 0123456789abcdef0123456789abcdef
method     = GET
path       = /api/open/v1/nodes
query      = country=HK&mode=standard&page=1
body       = （空，SHA256 = e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855）
timestamp  = 1700000000
nonce      = 0123456789abcdef0123456789abcdef
signature  = 25e32218e7a5fc863eee92cbd06b91c3745503ed9d550ca15e01b7c9404b5d1c
```

公共错误：

| 状态 | `code` | `error` | `Cache-Control` |
| --- | --- | --- | --- |
| 401 | `INVALID_SIGNATURE` | `接口验签失败。` | `no-store` |
| 401 | `REQUEST_EXPIRED` | `请求时间戳已过期或超前。` | `no-store` |
| 400 | `INVALID_QUERY` | `查询参数格式无效，不允许重复键或数组。` | `no-store` |
| 400 | `INVALID_REQUEST` | `接口只接受无请求体的 GET 请求。` | `no-store` |
| 409 | `REPLAY_DETECTED` | `请求已使用，请生成新的 nonce 和签名。` | `no-store` |
| 503 | `OPEN_API_DISABLED` | `对外接口未配置。` | `no-store` |
| 503 | `AUTH_UNAVAILABLE` | `接口验签服务暂不可用。` | `no-store` |
| 503 | `READ_FAILED` | `节点数据暂时无法读取，请稍后刷新重试。` | `no-store` |
| 404 | （无 `code`） | `接口不存在。` | `no-store` |

### GET `/api/open/v1/countries`

不接受任何查询参数；带参数时 400 `INVALID_QUERY` `{"code":"INVALID_QUERY","error":"国家列表接口不接受查询参数。"}`。成功响应不带 `Cache-Control`。

```json
{"code":"OK","data":[{"code":"HK","name":"中国香港特别行政区","node_count":18}]}
```

无可用节点时 `data` 为 `[]`。按国家代码字节序升序。

### GET `/api/open/v1/nodes?country=HK&mode=standard&page=1`

`country` 必填（两位字母，接受小写，`ZZ` 拒绝）；`mode` 省略即 `standard`，其他值 400 `{"code":"INVALID_MODE","error":"仅支持 standard 模式。"}`；`page` 省略即 1，须为无前导零的正整数（≤ 2147483647）；其他参数名、缺 `country`、非法 `page` 一律 400 `{"code":"INVALID_QUERY","error":"请提供有效的 country 和正整数 page，每页固定 10 条。"}`。成功响应带 `no-store`。

| 条件 | 状态 | 响应体（`no-store`） |
| --- | --- | --- |
| 未配置 | 503 | `{"code":"OPEN_API_DISABLED","error":"对外接口未配置。"}` |
| 签名/时间戳/App ID 无效 | 401 | `{"code":"INVALID_SIGNATURE","error":"接口验签失败。"}` 或 `{"code":"REQUEST_EXPIRED","error":"请求时间戳已过期或超前。"}` |
| nonce 重复使用 | 409 | `{"code":"REPLAY_DETECTED","error":"请求已使用，请生成新的 nonce 和签名。"}` |
| 参数不合法 | 400 | 见上 |
| 数据库失败 | 503 | `{"code":"READ_FAILED","error":"节点数据暂时无法读取，请稍后刷新重试。"}` |
| 正常 | 200 | 与 `docs/open-api.md` 一致，见下方样本 |

```json
{
  "code": "OK",
  "data": {
    "country": "HK",
    "mode": "standard",
    "page": 1,
    "page_size": 10,
    "total": 1,
    "has_more": false,
    "nodes": [
      {
        "id": "demo-node-0001",
        "name": "香港节点",
        "type": "vless",
        "country": "HK",
        "exit_ip": "203.0.113.10",
        "link": "vless://00000000-0000-0000-0000-000000000000@203.0.113.10:443?encryption=none&security=tls&sni=example.invalid#demo",
        "network_type": "住宅IP",
        "residential": true,
        "risk_score": 5,
        "human_percent": 80,
        "bot_percent": 20,
        "human_preferred": true,
        "native": true
      }
    ]
  }
}
```

- `country` 回显大写代码；有效格式但无节点时 `total: 0`、`nodes: []`；超出范围页码返回 `nodes: []` 且保留请求的 `page`。
- 排序优先级（逐项比较）：已确认住宅 → 非住宅 → 未知；风险分升序（缺失排组末）；人类比例 > 机器比例 → 其余；原生 IP → 广播 IP → 未知；`id` 字节序升序。
- `residential`、`human_preferred`、`native` 为 `true` / `false` / `null`；`risk_score`、`human_percent`、`bot_percent` 为 0–100 数值或 `null`。
- 单次请求在同一个 `REPEATABLE READ READ ONLY` 事务中读取总数与当页数据。

## 7. 已移除的下载入口

### GET/POST/任意方法 `/api/download`、`/api/downloads`

保留不可用响应，避免被静态站点或 SPA 回退接管；无 `Cache-Control`。

```http
HTTP/1.1 404 Not Found
Content-Type: application/json; charset=utf-8

{"error":"订阅下载暂不可用。"}
```

## 8. 与旧实现的已知差异（需在真实 API 联调时复核）

| 项目 | 旧 PHP / 一体镜像 | 当前 Rust + 独立 Web | 调用方影响 |
| --- | --- | --- | --- |
| 页面与静态资源 | API 进程直接返回 `index.html` 与 `dist/` | 由 `deploy/web` 提供；API 对非 `/api` 路径返回纯文本 404 | 浏览器经 Web 入口访问，无影响；直连 API 的用户只拿到 JSON/文本 404 |
| 会话存储 | 服务端文件会话，重启丢失 | 无状态 HMAC Cookie，重启或修改账号/哈希即失效 | 语义一致（8 小时、重启登出） |
| 结果新鲜度 | 每请求实时读库 | facts 快照默认 5 秒窗口 + 当页 payload 实时查询 | 高并发下最多滞后 5 秒，可用 `RESULTS_CACHE_MS=0` 关闭 |
| 容器入口 | 一体镜像单个 API 端口 | `node-explorer` 只监听内网 3001；对外由 `node-explorer-web` 暴露 `${WEB_PORT:-3001}:8080` | 反向代理上游固定 `node-explorer:3001` |

除上表外，状态码、错误文案、字段命名按第 0–7 节视为契约基线；后续若修改实现，必须同步更新本文件并重新对拍。