# Rust 迁移实施记录

更新：2026-11-22。状态：五个二进制均已落地并通过编译 / 单测 / 本机真实内核联调；数据库集成与外网探活仍受本机环境限制，详见第 7 节。

本文件记录**实际实现**，与 `docs/rust-migration-low-spec.md` 的初版方案并列阅读。方案文档中未实现的部分以本文为准。

## 1. 交付物

| 产物 | 路径 | 说明 |
| --- | --- | --- |
| Rust crate | `backend-rust/` | 单 crate、5 个 bin、共享 lib |
| API | `backend-rust/src/bin/api.rs` | 替代 PHP/webman 的 HTTP 接口（仅 `/api/*`；页面与静态资源由独立 Web 镜像提供） |
| node-source | `backend-rust/src/bin/node-source.rs` | 替代 Go 采集服务 |
| node-liveness | `backend-rust/src/bin/node-liveness.rs` | 替代 Go 测活服务 |
| node-exit | `backend-rust/src/bin/node-exit.rs` | 替代 Go 出口探测服务 |
| node-attributes | `backend-rust/src/bin/node-attributes.rs` | 替代 Go IP 属性服务 |
| Rust 镜像 | `Dockerfile.rust` | 多阶段构建，运行时只含 5 个 Rust bin + 按需 Node 转换器，不含前端 |
| 独立 Web 镜像 | `deploy/web/Dockerfile` | 独立构建 `frontend/`，nginx 提供页面并把 `/api` 反代到 `node-explorer:3001` |
| Rust compose | `compose.rust.yaml`、`compose.2c2g.yaml` | 与旧 `compose.yaml` 并存，可按服务灰度；含 `node-explorer-web` 服务 |
| 原 compose / Dockerfile | `compose.yaml`、`Dockerfile` | 保留用于回滚，不修改 |

模块划分：

```
src/
  api/          路由、鉴权、会话、限流、结果分页、开放接口签名
  attributes/   到期查询、供应商投票、合并、落库、worker
  collector/    IPPure HMAC 客户端与归一化
  config/       .env 加载、仓库根向上发现
  domain/       Proxy 解码、脱敏、分享链接、摘要
  exitprobe/    出口探测调度、Mihomo 批处理、落库
  ingestion/    转换器桥、公开代理源、订阅源、Qilan、落库
  ipcheck/      6 个 IP 供应商解析、投票、缓存、配额节流
  kernel/       Xray/Mihomo 批配置生成、进程生命周期、探针客户端
  liveness/     3:1 调度、批处理、二分降级、落库
  store/        PgPool、facts/payload 查询、服务心跳、nonce、健康检查
```

## 2. 内核批处理（P1）

已从"每节点一个进程"改为"一个内核装载一批节点"：

- Xray：每节点一个 `http` inbound（`127.0.0.1:port`，Basic Auth `probe/<随机 token>`）+ 一个独立 outbound + `routing.rules` 按 `inboundTag` 精确绑定；批前执行 `xray -test`，配置被拒时按批二分。
- Mihomo：每节点一个 `mixed` listener，`proxy: node-N` 绑定到同名 proxy；`rules: ["MATCH,DIRECT"]`；批前不重复校验（启动失败归类为 Spawn，和 Go 一致）。
- 固定环境：`GOMAXPROCS=1`、`GOMEMLIMIT`（默认 `96MiB`）、`GOGC=50`。
- 端口池按批预留并回绕，避免与系统端口冲突。

本机真实二进制验证：

```
xray 26.11.9  : xray run -test -config ... -> Configuration OK
mihomo 1.19.27: mihomo -t -f ...        -> test is successful
```

真实请求路径验证（`tests/kernel_batch.rs`，需要 `XRAY_BIN` / `MIHOMO_BIN`）：

```
probe client -> batch listener -> 本地 HTTP 代理节点 -> 本地目标服务
Xray   : 204 No Content  ✅
Mihomo : 204 No Content  ✅
```

这同时验证了配置生成、进程启动、就绪探测、`inboundTag -> outbound` 路由、逐批代理 URL、HTTP 客户端链路。

### 2.1 已修复的真实内核兼容问题

| 问题 | 现象 | 修复 |
| --- | --- | --- |
| Xray 26 禁止无 TLS 的 Trojan | `trojan without TLS is prohibited unless private IP` | Trojan/AnyTLS 在 `stream_settings` 中隐式启用 TLS |
| Xray 26.10+ 移除 `allowInsecure` | 含 `skip-cert-verify` 的节点配置被拒 | 删除该字段；这类节点改走 Mihomo |
| Xray 选项白名单过宽 | h2/xhttp/reality 非 vless-ws、plugin、未知选项被误送 Xray | `xray_supported` 改为与 Go `liveness.XrayOutbound` 一致的保守白名单，不能确认的节点统一走 Mihomo |
| Windows 下 converter 启动守卫失效 | `import.meta.url === new URL(argv[1], 'file:')` 在反斜杠路径下永假，Node 静默 exit 0 | `services/node-source-converter/converter.mjs` 改用 `fileURLToPath(import.meta.url) === resolve(process.argv[1])` |
| Rust spawn converter 找不到 node | `env_clear` 后 Windows PATH 只剩 System32 | Windows 继承当前 PATH，Linux 保持最小 PATH |
| 脚本路径 `\\?\E:\...` 被 Node 拒绝 | converter 打不开脚本 | 用 `std::path::absolute` 替代 `canonicalize` |

## 3. API（P2）

已实现：

- `/api/health`、`/api/auth/session|login|logout`、`/api/services`、`/api/settings/qilan`、`/api/results`、`/api/nodes/link`、`/api/open/v1/countries|nodes`、`/api/download(s)`。
- HMAC 会话 Cookie（8 小时、重启失效）、每 IP 15 分钟 10 次登录限流、`x-node-explorer` 头校验。
- 开放接口 HMAC-SHA256 验签：时间窗 ±300s、nonce 表 601s、query canonical 化、GET-only、`REPLAY_DETECTED` / `AUTH_UNAVAILABLE`。
- 结果查询：facts 快照缓存（`RESULTS_CACHE_MS`，默认 5s）+ 当页 payload 单查；筛选、natural sort、NULLS LAST、分面、summary、国家/协议等语义与 PHP 对齐。
- 静态托管已移出：页面、`/assets` 与深链接刷新由 `deploy/web` 的 nginx 提供；API 对非 `/api` 路径返回 `text/plain` 的 `404 page not found`，`/api/*` 未命中统一 `{"error":"接口不存在。"}`（含方法不匹配，PHP catch-all 语义）。契约样本见 `docs/contract-samples.md`。
- JSON 请求体：`application/json` 与 `application/x-www-form-urlencoded` 都解析。

本机 HTTP 冒烟（无 PostgreSQL，使用真实 `api.exe`）：

| 请求 | 结果 |
| --- | --- |
| `GET /api/health` | `200 {"status":"ok"}` |
| `GET /api/auth/session`（未登录） | `200 {"authenticated":false,"configured":true}` |
| `POST /api/auth/login`（JSON 正确密码） | `200 {"authenticated":true}` + `Set-Cookie` |
| `GET /api/auth/session`（带 Cookie） | `200 {"authenticated":true,"configured":true}` |
| `GET /api/results`（未登录） | `401 {"code":"UNAUTHENTICATED","error":"请先登录。"}` |
| `GET /api/results`（已登录，PG 不可用） | `503 {"code":"READ_FAILED",...}` |
| `GET /api/open/v1/countries`（无签名） | `401 {"code":"INVALID_SIGNATURE",...}` |
| `POST /api/results` | `404 {"error":"接口不存在。"}`（修复后） |
| `GET /api/download` | `404 {"error":"订阅下载暂不可用。"}` |

冒烟中发现并修复：登录接口原先只解析表单，WebUI 的 JSON 登录会 401。现在 JSON 与表单均可。

## 4. 四个服务（P3）

| 服务 | 已平移语义 | 健康检查 |
| --- | --- | --- |
| node-source | 订阅/公开源/Qilan 采集、converter 桥、严格指纹、幂等落库、公开代理刷新 | `node-source -health` 查 `source-ingest` 心跳 |
| node-liveness | 3:1 可用/不可用交错、Xray 优先/Mihomo 兜底、双目标+直连对照、指数退避、incarnation/digest 校验、单实例 advisory lock、批二分 | 查 `node-liveness` |
| node-exit | Mihomo 批处理、出口 IP 校验、`verified` 语义、失败按 `EXIT_RETRY_SECONDS` 重排 | 查 `exit-provision` |
| node-attributes | 到期筛选、IPPure + 多供应商投票、classification/attributes 合并、属性落库、供应商持久化冷却 | 查 `exit-attributes` |

四个服务在 PostgreSQL 不可达时均快速失败（exit 1）并输出 `ERROR ... pg connect`，不会挂死；`-health` 同样返回 exit 1。

## 5. 性能与低配目标

已落地的降耗点：

1. 内核批处理：常驻内核数从"每节点一个"降到"每批一个"。这是内存大头。
2. `mimalloc` 全局分配器：短生命周期 JSON/探针对象多，RSS 更平。
3. release profile：`lto = "fat"`、`codegen-units = 1`、`panic = "abort"`、`strip = true`、`opt-level = "s"`。
4. API：facts 5s 快照 + 当页 payload，避免每个请求重复拉全量 payload；不再有 PHP 4 worker × 128MB 上限。
5. 连接池：单进程固定上限（API 默认 8），不再出现 PHP 多 worker 叠加 32+ 连接。
6. 转换器：仍是唯一非 Rust 运行时，但只在采集时瞬时启动，`--max-old-space-size=192`；不常驻。

预期（待 Linux 实测替换）：控制面 80–140MB，批内核 200–350MB，合计 350–550MB（不含 PG），2C2G 可跑，1C1G 在 PG 外置时可跑。

本机实测（Windows，release，空闲 / 登录后）：`api.exe` 工作集 **10–13MB / 20 线程**；release 单文件 2.3–3.7MB。Linux 静态链接的 RSS 通常在同一量级，最终以部署机 `docker stats` 为准。

### 5.1 数据库写入瘦身（2026-11-22）

见 [数据库写入审计](database-write-audit.md)。已落地：

- liveness attempt payload 从完整探针结果裁剪为 `status/reason/failureStreak/errorStreak` 四个调度字段；
- exit attempt 不再写完整 payload，列改为可空，兼容旧 Go 写入；
- 停止写入并移出 `node_explorer_source_links`、`node_explorer_source_rejections`、`node_explorer_source_identity_aliases` 三张无读取方的表；
- `rawLink` 回填增加 WHERE 守卫，已有链接时不再重写整行 node JSON；
- `available` 只在状态翻转时写，避免每次探活重写 registry 行；
- 重复 digest 只更新需要翻转的 occurrence 行，不再重写该来源全部历史成员；
- 历史数据清理脚本：`deploy/sql/024-trim-write-only-data.sql`（不可逆，执行前备份）。

预计一次 2.4 万节点采集批次减少 **17–68MB** heap/WAL（rawLink 守卫占大头）；探针每轮减少约 **10–25MB** payload/heap/WAL（attempt payload 裁剪 + available 守卫）。

### 5.2 2C2G 容量治理（2026-11-22）

见 [2C2G 容量方向](capacity-direction-2c2g.md) 的实施记录。已落地 P0–P4：

- 参数默认值与 compose 内存上限按 2C2G 收敛；
- liveness/exit/Node 转换通过 `node-explorer-heavy-task` advisory lock 串行占用高内存时段；liveness 按批持锁；
- 内置 PostgreSQL 编排 `compose.2c2g.yaml` + `deploy/postgres/2c2g.conf`；
- 采集保留 `SOURCE_BATCH_RETENTION=2`，提交后异步清理旧 `source_batches`/`source_occurrences`；
- 转换器按 5,000 节点分块，Node heap 128MB，支持 items/YAML/URI/base64 输入；
- `service_status` 增加耗时、峰值 RSS、内核启动/失败、PG 等待，并展示在服务监控页。

本机验证：`cargo test --lib` 52 passed / 0 failed / 4 ignored；ignored Node 集成测试 4 passed；release 构建通过。真实 PG 集成、024 历史清理、PG 调优和 2–3 万节点压测仍需部署机执行。

## 6. 部署

```bash
# 构建 Rust 镜像
docker build -f Dockerfile.rust -t ghcr.io/cytusc/node_list:rust-latest .

# 按服务灰度：先只切 node-explorer，其余仍用旧 compose
docker compose -f compose.rust.yaml up -d node-explorer

# 全量（2C2G 单机，内置 PostgreSQL）
docker compose -f compose.2c2g.yaml up -d

# 全量（外部 PostgreSQL）
docker compose -f compose.rust.yaml up -d
```

`compose.rust.yaml` 保留原服务名、端口、数据卷、healthcheck 语义；新增 `LIVENESS_BATCH_SIZE`、`EXIT_BATCH_SIZE`、`KERNEL_MEMLIMIT` 等低配参数。`compose.2c2g.yaml` 额外内置 PostgreSQL 并挂载 `deploy/postgres/2c2g.conf`，适合 2C2G 单机。旧 `compose.yaml` 未改动，回滚直接 `docker compose -f compose.yaml up -d`。

注意：

- `node-source` 的 `SUBS_CHECK_HOST_DIR` 只读挂载保持不变。
- API 不再接受 `PUBLIC_DIR`，镜像内也没有前端产物；页面由独立 `node-list-web` 容器提供同源入口并反代 `/api`（见 `docs/frontend-rust-refactor.md`）。
- 运行时容器只读，唯一可写目录是 `/tmp`（tmpfs）；内核临时配置写 `/tmp`，退出即清理。

## 7. 验证状态与未覆盖项

已通过：

- `cargo check --bins`：5 个 bin 全部通过。
- `cargo test --lib`：52 passed / 0 failed / 4 ignored。
- `cargo test --lib -- --ignored`：4 个 Node 转换器测试通过（含分块与 base64）。
- `cargo test --test kernel_batch -- --ignored`：Xray、Mihomo 各 1 条真实链路通过。
- API HTTP 冒烟（见第 3 节）。
- 四个服务 `-health` 与 PG 不可达快速失败。

未覆盖（受本机环境限制）：

- **没有可用 PostgreSQL**（本机无 docker/psql，5432 不通）：所有 due/save SQL 只做了语法设计与单测，未在真实库执行。
- **没有真实外网代理节点**：只验证了"内核 + 本地代理节点 + 本地目标"的完整转发链，未测真实节点成功率。
- **未做 24k 节点压测**：资源数字仍是估算。
- **未跑 Linux musl 构建**：`Dockerfile.rust` 已写好，但本机无 docker，需在部署机首次构建验证。
- `node-source` 的 converter 只跑了空批与 VLESS URI 两个测试，未跑完整语料对拍。
- `ipcheck` 的多供应商持久化冷却只在 attributes 的 ippure/geolocation 路径落库；ipinfo/ipapi/ipregistry/abuseipdb 仍是进程内节流（与原 Go 的 `BeforeProvider/AfterProvider` 全覆盖相比是已知差异，重启会丢冷却）。

## 8. 与初版方案的差异

| 方案 | 实际 |
| --- | --- |
| P4 把 Sub-Store 转换器 Rust 化 | **保留 Node 转换器**。没有语料门禁通过前不重写，避免指纹漂移导致重复节点；它是唯一非 Rust 运行时，且仅瞬时运行 |
| P2 全量 SQL 下推 | 采用 **5s facts 快照 + 当页 payload**。facets/summary 按契约描述"全量可用集合"，若直接下推过滤会改变语义；在 24k 规模下快照内存约十几 MB，仍远低于 PHP 单 worker 上限。真正的全量下推（持久化排序键 + GROUP BY + percentile_cont）留作后续优化 |
| 结果缓存被列为"不做" | 方案文档的原意是禁止"快照回退/长期缓存改变实时性"；实现的 5s 缓存只合并短窗口内的并发请求，不改变数据新鲜度语义 |
| `mimalloc` | 已引入并作为全局分配器 |
| Node 转换器随 P4 移除 | 未移除（见上） |

## 9. 下一步（部署机执行）

1. `docker build -f Dockerfile.rust`，确认 musl 下 `ring`/`mimalloc` 编译通过。
2. 在部署机跑 `docker compose -f compose.rust.yaml up -d`，用真实 PG 验证 due/save SQL 与五个服务心跳。
3. 灰度 `node-explorer` 一个实例，做 `/api/results` 与旧 PHP 的逐字段 diff。
4. 用一批真实节点跑 `node-liveness`，对比成功率与判定码；再放大 `LIVENESS_BATCH_SIZE` 测内存曲线。
5. 全量切换后保留旧镜像与 `compose.yaml` 至少一个发布周期。
