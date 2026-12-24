# 2C2G 全功能容量方向

日期：2026-11-22。约束来自本轮确认：

- 功能：**全部保留**；
- 定位：只服务自己或少数人的工具；
- 规模：**2–3 万节点**；
- 部署：**2C2G 单机 + 内置 PostgreSQL**；
- 全量测活：**2 小时内**；
- 采集转换与测活：**允许错峰**。

结论：继续在 Rust 代码、SQL 字段、日志上抠几十 MB，收益已经递减。决定这套配置能否稳定运行的，是**常驻内存预算、内核/转换器并发上限、PostgreSQL 同机调优、历史数据保留策略**。

## 1. 目标 SLO

| 项目 | 目标 |
| --- | --- |
| 全量测活一轮 | ≤ 2 小时 |
| 全量出口探测一轮 | ≤ 4 小时（只测可用节点） |
| 全量 IP 属性一轮 | ≤ 12 小时 |
| 采集刷新 | 2–4 小时，转换必须错峰 |
| API 列表 P95 | ≤ 150ms（本机 PG） |
| 进程峰值内存 | ≤ 1.8GB，留 200MB 给内核页缓存/突发 |
| 稳定性 | 连续 7 天无 OOM、无 PG 被杀 |

全功能保留的代价是**新鲜度**：节点可用性最多可能滞后约 2 小时。这是本方案唯一主动放弃的东西。

## 2. 内存预算（2C2G）

| 组件 | 预算 | 说明 |
| --- | --- | --- |
| OS / Docker / 文件缓存 | 250–350MB | 不可压缩 |
| PostgreSQL | 450–550MB | shared_buffers 256MB，work_mem 4MB |
| API | 40–97MB | facts 5s 合并缓存 + 当页 payload；原 96MB 上限冷查询 OOM，已上调到 256MB，实测 HWM 96MB |
| node-liveness | 100–160MB | Rust + 单批内核（GOMEMLIMIT 64–80MiB） |
| node-exit | 90–140MB | Rust + 单个 Mihomo 批 |
| node-attributes | 30–50MB | 纯 HTTP，无内核 |
| node-source 空闲 | 40–70MB | 不含转换器 |
| 转换器瞬时 | 150–300MB | Node heap 128MB + 输入/输出 |
| 预留 | 200MB+ | 防止 PG/内核突发被 OOM kill |

关键点：**同一时刻只允许一个高内存任务**（liveness 批、exit 批、Node 转换器三者之一），否则 2C2G 会在导入/测活重叠时 OOM。

## 3. 修改方向

### P0：容量参数与错峰（不改功能）

1. 测活参数按 2 小时目标起步：
   - `LIVENESS_BATCH_SIZE=300`（3 万节点约 100 批）
   - `LIVENESS_WORKERS=32`（这是**单批内并发探针数**，不是内核数；当前实现每批只启一个内核）
   - `LIVENESS_TIMEOUT_SECONDS=5`
   - `LIVENESS_INTERVAL_SECONDS=7200`
   - `KERNEL_MEMLIMIT=64MiB`
   - `KERNEL_START_TIMEOUT_SECS=10`
   最坏情况 3 万 × 5s / 32 ≈ 1.3 小时，再加批启动；必须用真实节点分布压测后微调。若大量超时导致超 2 小时，优先提高并发而不是加内核。
2. 出口探测降低频率、放大批：
   - `EXIT_BATCH_SIZE=200`
   - `EXIT_WORKERS=16`
   - `EXIT_TIMEOUT_SECONDS=15`
   - `EXIT_INTERVAL_SECONDS=14400`（4 小时）
   - 只对可用节点探测（现状），避免 3 万全量出口。
3. 属性探测：
   - `ATTRIBUTES_WORKERS=4`
   - `ATTRIBUTES_TIMEOUT_SECONDS=30`
   - `ATTRIBUTES_RETRY_SECONDS=21600`（6 小时）
4. 容器内存上限（compose `deploy.resources.limits.memory`）：
   - API 256MB
   - liveness 224MB
   - exit 160MB
   - attributes 96MB
   - source 448MB（含 Node 子进程）
   - PostgreSQL 640MB（容器内再按 shared_buffers 256MB 收敛）
   合计约 1.82GB；这些上限不是“总和可同时打满”的许可，只用于阻止单服务失控拖死整机。实测全栈约 0.5GB，2C2G 仍有充足余量。
5. 错峰策略：
   - Node 转换器运行期间，liveness/exit 不启动新批（用 PG advisory lock 或共享的 `node_explorer_service_status` 轻量租约）。
   - 如果实测峰值仍超过 1.8GB，降级为**全局单重任务**：liveness → exit → source 依次执行。
   - 采集刷新从 30 分钟改为 2–4 小时，避免频繁触发转换。

### P1：PostgreSQL 同机调优

内置 PG 是这套配置里最容易被忽视的瓶颈。建议起点：

```conf
shared_buffers = 256MB
effective_cache_size = 1GB
work_mem = 4MB
maintenance_work_mem = 64MB
max_connections = 40
wal_compression = on
checkpoint_timeout = 15min
random_page_cost = 1.1          # SSD
autovacuum_naptime = 30s
autovacuum_vacuum_scale_factor = 0.05
autovacuum_analyze_scale_factor = 0.02
```

连接预算：API 8 + source 4 + exit 2 + liveness 2（另有专用锁连接）+ attributes 4，合计 < 25，`max_connections=40` 足够，不需要 PgBouncer。

必须监控：

```sql
SELECT relname, n_live_tup, n_dead_tup, last_autovacuum
FROM pg_stat_user_tables
WHERE relname LIKE 'node_explorer_%'
ORDER BY n_dead_tup DESC;
```

`node_registry`、`liveness_attempts`、`source_occurrences` 是更新最频繁的表，autovacuum 必须跟得上，否则表和索引会持续膨胀。

### P2：采集历史保留策略

当前 `source_batches` / `source_occurrences` 保留每个历史批次。2–3 万节点、每 2 小时一次采集，几个月就会把内置 PG 的磁盘和 vacuum 压垮。

建议新增：

- `SOURCE_BATCH_RETENTION=2`（默认保留每个来源最近 2 个批次 + 当前批次）；
- 每次 complete 批次提交后，异步删除更老的 `source_occurrences` 和 `source_batches`；
- 旧 digest 再次出现时按新批次重新导入即可；`source_connections` 仍保留 fingerprint→identity，不会重复建节点；
- 这是**保留全部用户功能**的清理，只删除没有读取方的历史成员行。

### P3：转换器分块

当前转换器一次吃完整来源，输入上限 32MB，Node heap 192MB。2–3 万节点的来源在 2C2G 上峰值过高。

改为：

- 每 5,000 节点调用一次 `converter.mjs`，Rust 侧串行拼接结果；
- Node `--max-old-space-size` 从 192 降到 **128**；
- 转换期间不启动测活/出口新批；
- 保持固定 converter 版本与指纹算法不变，避免去重漂移。

### P4：可观测性

在现有 `node_explorer_service_status` 中补充：

- `cycleStartedAt` / `lastDurationSeconds`
- `peakRssMb`
- `kernelStarts` / `kernelFailures`
- `pgWaitMs`（连接池等待）

验收不看“感觉快了”，只看：

- 连续 7 天 `docker stats` 峰值 ≤ 1.8GB；
- 全量测活 `lastDurationSeconds` ≤ 7200；
- PG `n_dead_tup` 不持续增长；
- API P95 ≤ 150ms；
- 无 OOM / 无容器重启。

## 4. 实施记录（2026-11-22）

P0–P4 已按本方案落地，保留 `compose.yaml` 作为旧 PHP/Go 回滚入口。

### P0：参数、内存上限与错峰

- 代码默认值已改为：liveness `32 / 300 / 5s / 7200s`、exit `16 / 200 / 15s / 14400s`、attributes `4 / 30s / 21600s`、`KERNEL_MEMLIMIT=64MiB`、`KERNEL_START_TIMEOUT_SECS=10`。
- `compose.rust.yaml` 和 `compose.2c2g.yaml` 已给五个服务加 `mem_limit`：API 256MB、liveness 224MB、exit 160MB、attributes 96MB、source 448MB。
- 新增跨进程 PG advisory lock `node-explorer-heavy-task`：liveness 每个测活批、exit 每个出口批、source 每次 Node 转换都必须先拿到该锁；直接采用“全局单重任务”策略，比“先并行、超 1.8GB 再降级”更可预测。liveness 按批持锁，不按整轮持锁，避免转换器等待过久。
- 公共来源刷新默认从 30 分钟改为 2 小时；`subs-check` 文件变化仍会触发导入，但转换与测活不再重叠。
- 服务心跳从每秒/每 10 秒统一放慢到 15 秒；attributes 原先每秒写一次 `service_status`，约 8.6 万行更新/天，现在约 5.7 千行/天。

### P1：PostgreSQL 同机调优

- 新增 `deploy/postgres/2c2g.conf`：`shared_buffers=256MB`、`effective_cache_size=1GB`、`work_mem=4MB`、`max_connections=40`、`wal_compression=on`、`checkpoint_timeout=15min`、`random_page_cost=1.1`、autovacuum 加频，并关闭并行查询/JIT 峰值。
- 新增 `compose.2c2g.yaml`：内置 `postgres:16-alpine`、PG 640MB 上限、`pgdata` 卷、启动健康检查；五个 Rust 服务通过 `depends_on` 等 PG 就绪。该文件与 `compose.rust.yaml` 二选一。

### P2：采集历史保留

- `repo::save` 提交后异步触发 `prune`；每个来源保留最近 `SOURCE_BATCH_RETENTION=2` 个批次，并强制保留 `source_occurrences.current` 的 digest。
- 先删旧 `source_occurrences`，再删旧 `source_batches`；`source_connections` 的 fingerprint→identity 不删，旧 digest 再出现时仍按原 identity 导入。
- 清理使用独立连接和 `source-ingest-write` 事务锁，避免与下一次 save 交叉；失败只记日志，不影响已提交批次。

### P3：转换器分块

- `Converter::convert` 对 `items` 数组按 `SOURCE_CONVERT_CHUNK_SIZE=5000` 分块；YAML `proxies:` 在 Rust 侧结构化拆分；URI 行/单行 base64 解码后按行拆成 `items`；每块独立调用 `converter.mjs`，Rust 侧串行拼接并重写 `index`。
- Node heap 从写死的 192 改为 `SOURCE_NODE_HEAP_MB=128`；单块仍受 converter 的 20,000 items / 32MB 输入 / 64MB 输出限制。
- 仓库侧单批总上限从 20,000 提到 50,000，覆盖 2–3 万节点；`digest` 仍对原始完整 request 计算，指纹算法和 converter 版本不变。
- 新增单测覆盖 items 分块、YAML 拆分、chunk index 合并；Node 集成测试覆盖 items 分块和 base64 文本分块。

### P4：可观测性

- liveness payload 新增 `cycleStartedAt`、`lastDurationSeconds`、`peakRssMb`、`kernelStarts`、`kernelFailures`、`pgWaitMs`；exit payload 新增 cycle/耗时/峰值；source/attributes/API 心跳新增 `peakRssMb`，API 心跳另有 `pgWaitMs`。
- `lastDurationSeconds` 按“从第一轮有 due 到 due 清空”的整轮口径统计，不是单次 4,096 节点分页的耗时。
- `/api/services` 透出上述字段；服务监控页展示本轮耗时、峰值内存、内核启动/失败和 PG 等待。
- Linux 通过 `/proc/self/status` 的 `VmHWM` 读取进程峰值 RSS（不含内核子进程）；容器总峰值看 `docker stats`。Windows 开发机返回 0，不影响部署验收。

### 验证结果与真实部署记录

本地静态验证：

- `cargo check --bins` 通过；
- 最近一次可运行的库测试为 53 passed / 0 failed / 4 ignored；4 个 ignored 是 Node 转换器集成测试；
- `cargo build --release --bins` 通过；
- `compose.2c2g.yaml` 通过 PyYAML 结构解析。

说明：本机 Windows 的 Rust 默认 `x86_64-pc-windows-msvc` 缺少 `cl.exe`，因此最新改动没有在本地重跑 `cargo test`；最新源码均在 Debian 12 / Linux 容器内完成了 release 编译，并在真实 PostgreSQL 16 上完成运行验收。生产发布以 Linux 构建为准。

真实 staging 验收（2026-11-22）：

- 服务器：`89.106.76.82`，Debian 12，4 核 / 19GiB / 196GB，Docker 29.9.3，Compose v5.7.0。该机不是 2C2G 物理机，而是用 `compose.2c2g.yaml` 的容器内存上限做等价约束，同时保留比 2C2G 更多的 CPU 用于复现生产数据。
- 数据：生产 PostgreSQL 18.6 `pg_dump` 备份 28MB，恢复到隔离的 PostgreSQL 16；registry 40,846、source connections 39,870、source batches 1,515。
- `deploy/sql/024-trim-write-only-data.sql` 在隔离库执行成功，`service_migrations` 记录到 24。
- API：`/api/results?page=1&limit=50` 返回 200、约 110–113KB、`totalNodes` 约 2.8k–3.0k（随测活进度变化）；首个冷请求约 0.32–0.33s，20 次热请求 p50 约 68ms、p95 约 80ms；`/api/services` 返回 200、约 1.4KB、约 0.15–0.24s。P95 已达到 150ms 目标。
- PostgreSQL 参数实测生效：`shared_buffers=256MB`、`effective_cache_size=1GB`、`work_mem=4MB`、`maintenance_work_mem=64MB`、`max_connections=40`、`wal_compression=pglz`、`checkpoint_timeout=15min`、`random_page_cost=1.1`。
- 全量 liveness：04:47:19Z 启动、06:39:29Z 完成，40,846 个节点全部有 attempts，耗时 **6,730 秒（1 小时 52 分 10 秒）**；reachable 4,572、unreachable 36,174、config_error 100，available 5,654，峰值 RSS 87MiB。按同吞吐折算 30,000 节点约 82 分钟。
- 容器内存实测（全量测活期间）：liveness 约 93–120MiB / 224MiB，API 约 5–97MiB / 256MiB（原 96MiB 上限在冷查询时 OOM，已上调；实测 HWM 96MiB），PostgreSQL 约 228–328MiB / 640MiB，exit 约 16–22MiB / 160MiB，attributes 约 16–22MiB / 96MiB，source 空闲约 5–13MiB / 448MiB；全栈实际合计约 520–580MiB。
- source-ingest 分块实测：20,000 节点 YAML 在约 48 秒内 `complete / accepted=20,000 / rejected=0`，source 进程峰值 RSS 91MB，验证 `SOURCE_CONVERT_CHUNK_SIZE=5000` 与 50,000 总上限。

### 真实问题与修复

真实数据把只在生产分布下才出现的问题暴露出来，均已修复并进入最终镜像：

1. 生产旧版 `node_explorer_live_facts` 视图列集与新 schema 不一致，`CREATE OR REPLACE VIEW` 无法删列：改为先 `DROP VIEW ... CASCADE` 再重建。
2. API facts 查询对 `attributes->'classification'` 的 SQL NULL 按 `Value` 解码会 panic：改为 `coalesce(...,'null'::jsonb)`；`country`、`ip_status` 同样 coalesce 成非空字符串。
3. liveness 首版对每个 fallback target 各给 5 秒，单节点最坏会放大到 15 秒：改为整节点共享 5 秒 deadline。
4. 大量旧 `ss` 节点使用 `aes-256-cfb` 等非 AEAD 流加密，被误路由给 Xray，导致批配置失败和递归二分：改为路由 Mihomo，并新增单测。
5. liveness 心跳 payload 缺少 `running`/`error`，healthcheck 对 NULL 布尔 `row.get::<bool>` panic：补齐字段，并把 healthcheck 的 NULL 解码改为 `Option<bool>`，新鲜度窗口放宽到 90 秒。
6. source-ingest 的 legacy adoption 查询把 JSON 文本字符串绑定到 `jsonb` 参数，真实导入时整批 `accepted=0`：改为直接绑定 `serde_json::Value`。修复后 20 个 HTTP / 20 个 SOCKS5 测试节点均为 `complete / accepted=20`。
7. exit-attributes 启动时连续调用三次 `acquire(&pool)`，第二个连接必然抢不到同一个会话级 advisory lock，容器一直重启；改为只锁一次，另外两个长期连接走 `dedicated()`，不重复抢锁。修复后容器稳定 healthy。
8. exit-provision 只在轮次边界写心跳，200 节点/16 worker 的批次超过 90 秒后监控页显示 stale：改为 round 内每 30 秒 `touch` 心跳并保留 cycle 元数据，test11 验证持续 healthy。
9. API 冷查询在 96MB 上限下 cgroup OOM：容器上限改为 256MB；结果快照缓存由 1 秒调到 5 秒，最终热查询 P95 80ms。

尚未在生产执行：

- `024` 只在新库执行，生产库尚未执行；执行前必须重新备份并核对影响行数。
- 生产仍是旧 PHP `v1.5.120`，Rust 栈在隔离端口/隔离库验收；没有切换生产流量。

上线顺序：先只读检查 `024` 的影响行数，再在维护窗口执行；然后用 `compose.2c2g.yaml` 起全栈，跑 24 小时观察 `docker stats`、`lastDurationSeconds`、`pg_stat_user_tables.n_dead_tup` 和 API P95。

### 部署命令

```bash
# 构建 Rust 镜像（本机或部署机）
docker build -f Dockerfile.rust -t ghcr.io/cytusc/node_list:rust-latest .

# 2C2G 全内置 PG 编排
cp .env.example .env
# 填写 PGUSER/PGPASSWORD 等；PGHOST/PGPORT 由 compose.2c2g.yaml 固定为 postgres:5432
docker compose -f compose.2c2g.yaml up -d

# 外部 PG 的既有变体仍可用
docker compose -f compose.rust.yaml up -d
```

## 5. 明确不做的方向

- **不重写 Node 转换器**：分块 + 限堆足够，重写会引入指纹漂移风险。
- **不做全量 SQL 过滤下推**：3 万规模下 Rust 排序不是瓶颈，PG 内存和 vacuum 才是。
- **不再增加结果缓存**：5 秒请求合并缓存已够；更大缓存只会抢 PG 的页缓存和 Rust 的 RSS。
- **不删功能**：全功能保留已确认；只降低刷新频率和并发峰值。
- **不追求 30 分钟全量测活**：2C2G + 全功能 + 内置 PG 下，这会直接导致 OOM 或长期超时。

## 6. 实施顺序

1. 先按 P0 参数和内存上限部署，跑 24 小时监控，确认峰值。
2. 用真实 2–3 万节点跑一次全量测活，记录 `lastDurationSeconds`，再定 `LIVENESS_WORKERS` 最终值。
3. 接 P1 PG 调优，观察 autovacuum 和 API P95。
4. 上 P2 历史保留，观察磁盘增长。
5. 只有以上都稳定，才考虑 P3 分块和 P4 指标；否则优先降并发。

这套方向的核心不是“让代码更快”，而是**接受 2 小时新鲜度，换取全功能在 2C2G 上稳定运行**。
