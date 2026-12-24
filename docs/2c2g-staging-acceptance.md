# 2C2G 部署验收记录（staging）

日期：2026-11-22（UTC+8）

结论：Rust 2C2G 栈已在真实 40,846 节点数据上通过 staging 验收，全量测活 6,730 秒（<2 小时），五服务 healthy，API P95 80ms；生产 PHP v1.5.120 尚未切换。

服务器：`89.106.76.82`，Debian 12，4 核 / 19GiB / 196GB
镜像：`ghcr.io/cytusc/node_list:rust-2c2g-test11`（liveness 仍为 test8）
项目：`node-list-2c2g-test`，生产 PHP v1.5.120 **未切换**

## 1. 隔离方式

生产原有五个 PHP 服务、1Panel PostgreSQL 18.6 和端口 49327 均未改动。验收使用独立 compose 项目和独立数据库：

| 资源 | staging 值 |
| --- | --- |
| Compose 项目 | `node-list-2c2g-test` |
| PostgreSQL | `node-list-2c2g-test-postgres-1`，PG16，`127.0.0.1:55432` |
| API | `node-list-2c2g-test-node-explorer-1`，`127.0.0.1:3901` |
| liveness | `node-list-2c2g-test-node-liveness-1`，test8（执行层与最终镜像同源；最终 test11 只增加 API 缓存/exit 心跳修复） |
| exit-provision | `node-list-2c2g-test-exit-provision-1`，test11 |
| exit-attributes | `node-list-2c2g-test-exit-attributes-1`，test11 |
| 测试库 | `node_list_test`，用户 `node_list` |
| 测试账号 | `admin` / 测试密码（仅 staging） |

`compose.2c2g.yaml` 的内存上限：API 256m、liveness 224m、exit 160m、attributes 96m、source 448m、PG 640m。

## 2. 数据恢复与迁移

- 生产 PG18.6 `pg_dump`：`/root/node_explorer-prod-20261122.sql.gz`，28MB。
- 恢复到 PG16 时删除 PG18 专属 `SET transaction_timeout` 和 `\restrict/\unrestrict` 行，导入成功。
- 数据量：registry **40,846**、source connections **39,870**、source batches **1,515**。
- 执行 `deploy/sql/024-trim-write-only-data.sql` 成功：exit/liveness payload 瘦身，`service_migrations` 记录 24。
- 旧版 `node_explorer_live_facts` 视图列集不同，schema 改为先 `DROP VIEW ... CASCADE` 再重建，liveness 和 API 均正常启动。

## 3. 功能验收

### API

- `/api/results?page=1&limit=50`：200，约 110–113KB，`totalNodes` 约 2.8k–3.0k（随测活进度变化）。
- 首个冷请求约 0.32–0.33s；20 次热请求 **p50 68ms / p95 80ms**。
- `/api/services`：200，约 1.4KB，约 0.15–0.24s。
- 登录、Cookie、`x-node-explorer: 1` 头、鉴权均正常。

### 全量 liveness

- 从空 attempts 表开始，对 registry 40,846 个节点跑全量。
- 单节点总超时 5 秒（所有 fallback target 共享一个 deadline），32 并发，批 300。
- 运行中观测吞吐约 **7–9 节点/秒**；config 错误节点通过递归二分隔离，不拖垮整批。
- **最终：04:47:19Z 启动、06:39:29Z 完成，耗时 6,730 秒（1 小时 52 分 10 秒）**；40,846 个节点全部有 attempts，reachable 4,572、unreachable 36,174、config_error 100，`available` 5,654；峰值 RSS 87MiB。按同吞吐折算 30,000 节点约 82 分钟，40k 距 7200 秒上限还有约 470 秒余量。

### source-ingest

- 独立库 `node_list_source_test`、schema `source_test`，10 张表建成。
- 真实 YAML 导入：20 个 HTTP 节点 `complete / total=20 / accepted=20 / rejected=0`；20 个 SOCKS5 节点同样 `complete / accepted=20`。
- 修复了 legacy adoption 的 `jsonb` 参数绑定问题；修复前所有批次 `accepted=0`。
- 20,000 节点分块导入（`SOURCE_CONVERT_CHUNK_SIZE=5000`）在约 48 秒内完成：`complete / total=20,000 / accepted=20,000 / rejected=0`，registry 和 occurrences 均为 20,000；source 进程峰值 RSS 91MB / 448MB。
- staging 最终把 `SOURCE_PROVIDERS` 收敛为本地 `subs-check`，避免公网上游波动把服务健康状态标成 degraded；公网源已单独导入验收（单源 5,179 / 7,371 / 5,602 节点，峰值 RSS 168MB），生产默认仍是四个公网源。

### 其它常驻服务

- exit-provision：test11 启动并 healthy；与 liveness 通过 heavy lock 互斥，未出现双服务同时压内核。
- exit-attributes：发现启动时三次 `acquire(&pool)` 导致第二个连接必然抢锁失败、容器反复重启；改为一次锁 + 两个 `dedicated()` 连接后 stable healthy。
- source-ingest、exit-provision、exit-attributes、node-liveness、API 五个服务同时运行，`/api/services` 均返回 `healthy`。

## 4. 资源实测

| 组件 | 实测 RSS / 上限 |
| --- | --- |
| liveness | 约 80–133MiB / 224MiB |
| PostgreSQL | 约 228–328MiB / 640MiB |
| API | 空闲约 5–7MiB，冷查询峰值约 97MiB（原 96MiB 上限触发 OOM，已上调到 256MiB 上限；实测 HWM 96MiB） |
| source（空闲） | 约 5–13MiB / 448MiB；20k 分块导入峰值 91MiB，公网源导入峰值 168MiB |
| exit-provision | 约 15–22MiB / 160MiB |
| exit-attributes | 约 16–22MiB / 96MiB |
| 全栈合计（不含生产服务） | 约 520–580MiB |

PG 参数实测：`shared_buffers=256MB`、`effective_cache_size=1GB`、`work_mem=4MB`、`maintenance_work_mem=64MB`、`max_connections=40`、`wal_compression=pglz`、`checkpoint_timeout=15min`、`random_page_cost=1.1`。

## 5. 本轮真实修复

1. 旧 `live_facts` 视图列集不兼容：DROP + 重建。
2. API facts 的 classification/country/ip_status SQL NULL 解码 panic：coalesce。
3. liveness 每个 fallback target 各 5s 导致单节点超时放大：整节点共享 deadline。
4. 旧 SS 流加密误路由 Xray：按 cipher 路由 Mihomo，并加单测。
5. liveness heartbeat 缺 `running/error` 且 healthcheck 对 NULL bool panic：补齐字段 + `Option<bool>` + 90s 新鲜度。
6. source legacy adoption 把 JSON 字符串绑定 jsonb：直接绑定 `serde_json::Value`。
7. exit-attributes 三次抢同一会话级 advisory lock：一次锁 + dedicated 连接。
8. exit-provision 只在轮次边界写心跳，200 节点/16 worker 批次超过 90 秒后 UI 显示 stale：round 内每 30 秒 `touch`，保留 cycle 元数据；test11 验证为 healthy。
9. API 冷查询在 96MB 上限下 OOM：上限改为 256MB；结果快照缓存从 1 秒调到 5 秒，热查询 P95 降到 80ms。

## 6. 生产切换边界

- 生产 **仍是 PHP v1.5.120**；本记录只证明 staging 可运行，不代表已切流量。
- 生产库未执行 024；执行前需重新备份、核对影响行数并在维护窗口操作。
- `compose.2c2g.yaml` 的 PG 默认端口 `5432` 会与 1Panel PostgreSQL 冲突；生产若用内置 PG 必须改 `PG_HOST_PORT` 或停旧 PG。若复用 1Panel PG，应改用 `compose.rust.yaml` 的外部 PG 模式。
- 2 小时约束：40,846 个全量节点实测 **6,730 秒（1 小时 52 分 10 秒）**；30,000 节点按同吞吐约 82 分钟。**本轮 staging 是 4C/19GiB，仅用容器上限做等价约束，尚未在真实 2C2G 物理机复跑**；切换前仍应用相同镜像跑一次 30k 子集。

## 7. 复现命令

```bash
# 构建
cd /root/rust-2c2g-src
docker build -f Dockerfile.rust -t ghcr.io/cytusc/node_list:rust-2c2g-test11 .

# 启动 staging（PG 用独立端口避免撞生产）
RUST_IMAGE_TAG=rust-2c2g-test11 \
  docker compose -p node-list-2c2g-test \
  --env-file /root/rust-2c2g-test.env \
  -f compose.2c2g.yaml up -d

# 全量 liveness 指标
docker exec node-list-2c2g-test-postgres-1 \
  psql -U node_list -d node_list_test -c \
  "select service,payload->>'lastDurationSeconds',payload->>'kernelFailures',updated_at
     from node_explorer_service_status where service='node-liveness';"
```
