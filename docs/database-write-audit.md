# 数据库写入审计与瘦身

日期：2026-11-22。范围：Rust 后端全部写库路径（`backend-rust/src`）、主库 schema、采集 schema，以及 PHP/Go 旧实现的读取方。目标：删除**无人读取、可重建或只用于诊断**的持久化数据，保留调度、API 和回滚所需的全部状态。

## 1. 审计方法

1. 枚举所有 `INSERT` / `UPDATE` / `UPSERT` / `CREATE TABLE`。
2. 对每张表反向搜索读取方：Rust SQL、PHP `webman/app`、Go `backend/internal`、前端 API 字段。
3. 区分三类数据：
   - **状态**：调度、幂等、API 展示需要，必须保留；
   - **派生**：可由当前状态重建（探针目标、耗时、引擎），不重复存；
   - **审计/日志**：没有读取方，只增加写放大和 WAL，删除。
4. 删除时保留旧表/列一个发布周期可回滚，或让旧 Go 回滚时自行重建。

## 2. 结论总表

| 表 / 写入 | 写入频率 | 读取方 | 结论 |
| --- | --- | --- | --- |
| `node_explorer_liveness_attempts.payload` | 每个节点每次探活 | 仅下一次调度读 `status/reason/failureStreak/errorStreak` | **裁剪为 4 个字段**，去掉 targets/engine/latency/checkedAt/reachable |
| `node_explorer_exit_attempts.payload` | 每个可用节点每次出口探测 | **无** | **停止写入**；整列改为可空，兼容 Go 回滚 |
| `node_explorer_source_links` | 每批每个节点的原始/生成链接各一行 | **无** | **停止写入并移出 Rust schema** |
| `node_explorer_source_rejections` | 每批每个被拒节点一行 | **无** | **停止写入并移出 Rust schema** |
| `node_explorer_source_identity_aliases` | 采用 legacy identity 时一行 | **无**（且写入的是 id→自身） | **停止写入并移出 Rust schema** |
| `node_explorer_node_registry` 的 rawLink 回填 | 每批每个节点一次 UPDATE | 复制链接需要 rawLink | **加 WHERE 守卫**，已有 rawLink 或本次为空时不写 |
| `node_explorer_node_registry.available` | 每次有效探针 | API 可用状态、调度 | **加 `available<>$2` 守卫**，状态未翻转时不重写整行 |
| `node_explorer_source_occurrences.current`（重复 digest） | 同一批次再次抓取 | 当前来源计数 | **只更新需要翻转的行**，不再重写该来源全部历史行 |
| `node_explorer_connectivity.payload` | 有效探针结果变化时 | API 详情、事实视图 | 保留（用户可见的 targets/engine/latency/status） |
| `node_explorer_exits.payload` | 出口探测 | API 详情、事实视图 | 保留（IP/版本/失败 streak） |
| `node_explorer_ip_attributes.payload` | IP 属性变化时 | API 详情（证据、投票） | 保留（证据是功能，不是日志） |
| `node_explorer_liveness_attempts` 其余列 | 每次探活 | 调度 | 保留（identity/incarnation/digest/checked_at/next_at） |
| `node_explorer_exit_attempts` 其余列 | 每次出口探测 | 调度 | 保留 |
| `node_explorer_attribute_attempts` | 每个 IP 到期探测 | 调度 | 保留（本身已是最小列集） |
| `node_explorer_service_status` | 每轮/每 10s | 监控页、healthcheck | 保留（每服务仅一行） |
| `node_explorer_open_api_nonces` | 每个签名请求 | 防重放 | 保留，601s TTL + 60s 清理 |

## 3. 重点项分析

### 3.1 liveness attempt 存了完整探针结果

原 payload 为：

```json
{
  "checkedAt": "...",
  "status": "unreachable",
  "reason": "...",
  "reachable": false,
  "engine": "xray",
  "probeTarget": "https://...",
  "targets": ["https://...", "https://..."],
  "latencyMs": 123,
  "failureStreak": 3,
  "errorStreak": 0
}
```

下一次调度只读 `status`、`reason`、`failureStreak`、`errorStreak`：

- `status/reason` 决定 config_error 是否连续；
- 两个 streak 决定退避；
- 其它字段已经在 `node_explorer_connectivity` 中作为“当前判定”保存，attempt 里的副本没有任何读取方。

现在只写：

```json
{"status":"unreachable","reason":"...","failureStreak":3,"errorStreak":0}
```

代码：`src/liveness/store.rs::attempt_payload`，不再构造完整 `CheckResult`，同时删除了 `CheckResult.failure_streak/error_streak` 两个只在写 payload 时用到的内存字段。

估算：单行 payload 从约 150–300B 降到 50–80B。一次 2.4 万节点全量轮询少写约 **3–6MB**，另减少等量 WAL 与索引维护。

### 3.2 exit attempt 的 payload 完全没有读取方

出口探测的当前状态保存在 `node_explorer_exits.payload`（API 详情和视图使用）。`node_explorer_exit_attempts.payload` 只是把同一份结果再存一遍，调度只查 `next_at/incarnation/digest`。

处理：

- Rust 的 `INSERT` 不再包含 `payload`；
- 表定义改为 `payload jsonb` 可空，并在启动时执行 `ALTER COLUMN payload DROP NOT NULL`，让已经存在的旧表也能接受无 payload 写入；
- 保留列本身，旧 Go 回滚仍可按原 SQL 写入，不需要改表；
- 删除 `ProbeResult::payload()` 与相关 `serde_json` 导入。

估算：每次 2.4 万节点全量出口轮询少写约 **3–5MB**，旧数据可一次性置空。

### 3.3 采集侧三张只写不读的表

`node_explorer_source_links` 每批为每个接受节点写原始链接和生成链接各一行。它保存的是逐批历史，当前链接已经在 `node_explorer_node_registry` 的 `rawLink/generatedLink` 中；Rust/PHP/Go 运行时没有任何查询读这张表。原始链接属于敏感凭据，重复历史还会扩大泄露面。

`node_explorer_source_rejections` 为每个被拒节点写 position/code。批次表已经有 `rejected` 计数，运行时没有任何查询读取逐项原因。

`node_explorer_source_identity_aliases` 在采用 legacy identity 时写入 `(id, version, fingerprint, id)`，即把 id 映射到自身；仓库内没有读取方。

处理：删除三张表的写入和 Rust schema 定义；旧数据库中的表通过 `deploy/sql/024-trim-write-only-data.sql` 一次性删除。旧 Go 回滚启动时会用自己的 `ingestion.sql` 重建这三张表，因此回滚不受影响。

估算：一个 2.4 万节点、全部接受的新批次，仅 links 就约 **5–20MB**（取决于链接长度，且有 TOAST/索引开销）；rejections 视拒绝量另计。这是采集侧最大的一块无效写放大。

### 3.4 rawLink 回填每次都 UPDATE 整行

原 SQL：

```sql
UPDATE node_explorer_node_registry
SET node = CASE WHEN coalesce(node->>'rawLink','')='' AND $2<>''
                THEN node || jsonb_build_object('rawLink',$2::text)
                ELSE node END
WHERE identity=$1
```

即使 rawLink 已存在，`UPDATE` 仍会生成新元组、写 WAL、触发索引维护。2.4 万节点每批一次，是典型的“值没变但行被重写”。

改为：

```sql
UPDATE node_explorer_node_registry
SET node = node || jsonb_build_object('rawLink',$2::text)
WHERE identity=$1
  AND coalesce(node->>'rawLink','')=''
  AND $2<>''
```

估算：按节点 JSON 0.5–2KB 计算，一次全量批次少写 **12–48MB** 的 heap/WAL，具体取决于现有 rawLink 覆盖率（首次导入后大多数节点都会命中“不更新”）。

### 3.5 available 状态未翻转也重写 registry 行

原 SQL：

```sql
UPDATE node_explorer_node_registry SET available=$2 WHERE identity=$1
```

大多数节点每次探活都是 `true -> true`，但 PostgreSQL 仍会生成新元组、写 WAL。2.4 万节点每轮一次，是持续性的写放大。

改为：

```sql
UPDATE node_explorer_node_registry SET available=$2
WHERE identity=$1 AND available<>$2
```

只有可用性真正翻转（恢复或连续失败降级）时才写。估算每轮少写 **5–15MB** heap/WAL。

### 3.6 重复 digest 会重写该来源的全部历史 occurrence

原 SQL：

```sql
UPDATE node_explorer_source_occurrences SET current=(digest=$2) WHERE source=$1
```

同一来源再次抓到相同 digest 时，这条语句会扫描并更新该来源**所有历史批次**的 occurrence 行，只为了把布尔值设成原本的值。历史批次越多，写放大越大（24k 节点 × N 个历史批次）。

改为：

```sql
UPDATE node_explorer_source_occurrences SET current=(digest=$2)
WHERE source=$1 AND current<>(digest=$2)
```

只更新真正需要翻转的行：重复 digest 时通常接近 0 行；切换 digest 时只更新新旧两个批次的成员。该表的读取方只有 `source_identities` 的 `WHERE current` 计数，语义不变。

### 3.7 `last_available_at` 从未被写入或读取

`node_explorer_node_registry.last_available_at` 只出现在建表语句和 Go 测试的 `to_jsonb` 断言里；Rust 探活只更新 `available`，API 视图也不读它。Rust 的 schema 不再创建该列，已有数据库保留列以兼容 Go 回滚（不产生新写入）。

## 4. 明确保留的数据

以下数据看起来“像日志”，但有读取方或属于功能：

| 数据 | 原因 |
| --- | --- |
| `connectivity.targets/engine/probeTarget/latencyMs` | 节点详情展示与故障定位 |
| `exits.payload` | 出口 IP、版本、verified、失败 streak，API 详情使用 |
| `ip_attributes.payload` 的 `evidence/types` | IP 类型投票结果与详情证据，属于功能 |
| `source_batches` / `source_connections` | 幂等重放、partial/complete 语义、fingerprint→identity 去重；`source_occurrences` 已于 2026-12-25 运行态复核后移除（见第 7 节） |
| `service_status.payload` | 监控页展示 running/error/counts，每服务仅一行 |
| `open_api_nonces` | 防重放，TTL 短 |

## 5. 上线与清理

代码变更随新镜像生效，**新写入立即变瘦**。历史数据清理需手动执行：

```bash
psql "$DATABASE_URL" -f deploy/sql/024-trim-write-only-data.sql
```

脚本会：

- 将 exit attempt 的历史 payload 置空；
- 从 liveness attempt payload 去掉 6 个冗余键；
- 删除三张只写不读的采集表。

脚本不可逆，执行前备份。旧 Go 回滚会重建被删表；`exit_attempts.payload` 仍可写，只是 Rust 不再写。

部署机复核（迁移前后各跑一次，确认收益）：

```sql
-- 表体积与写入放大
SELECT relname, n_live_tup, n_tup_ins, n_tup_upd,
       pg_size_pretty(pg_total_relation_size(relid)) AS total
FROM pg_stat_user_tables
WHERE relname LIKE 'node_explorer_%'
ORDER BY pg_total_relation_size(relid) DESC;

-- attempt 单行 payload 字节数
SELECT 'liveness' AS table, count(*), round(avg(pg_column_size(payload))) AS avg_bytes
FROM node_explorer_liveness_attempts
UNION ALL
SELECT 'exit', count(*), round(avg(pg_column_size(payload)))
FROM node_explorer_exit_attempts;
```

迁移后 liveness 的 `avg_bytes` 应明显下降；exit 表 `payload` 应全部为 NULL。

## 6. 可继续观察但不建议现在做

- `source_occurrences` 历史批次行：原审计担心旧 digest 重放依赖它，但幂等实际只查 `source_batches`；运行态复核确认其无读取方，已在第 7 节移除。
- `source_batches.version`：列很小，保留兼容。
- `service_status` 心跳频率：每服务一行，不是瓶颈。
- `connectivity` 的 JSON 拆列：能减少解析，但会改变 API 原始 payload 与回滚兼容，收益远小于内核内存优化。

## 7. 2026-12-25 运行态复核与冗余清理

在部署机（2C2G，v1.5.122 空库首次启动并运行约 20 分钟）采集 `pg_stat_user_tables`、服务日志与容器资源后，确认三类冗余开销：

1. `node_explorer_source_occurrences` 已成为最大写入表：`n_tup_ins=12343`、`4.8MB`，但除了无人调用的 `repo::source_identities` 之外没有任何读取方；其 FK 还令 `node_explorer_source_batches` 产生 12k+ 次索引检查。
   - 删除表定义、`DROP TABLE IF EXISTS` 迁移、所有写入/翻转/裁剪语句和无调用方的 `source_identities`。
   - `source_batches` 仍用于 digest 幂等与 partial/complete 保护，`source_connections` 仍用于 fingerprint→identity 去重。
2. `repo::save` 在单个事务里逐节点执行 5 条 SQL（连接查询、registry/connection INSERT、rawLink UPDATE、occurrence INSERT）。来源首次导入 5k–6.8k 节点时，这放大了 DB 往返与 registry 索引扫描。
   - 改为每 500 节点一批的 `jsonb_to_recordset` 集合写入，保留 batch 内指纹去重、首个 rawLink 回填和 legacy identity 占用顺序。
3. `node-liveness` 每探活一个节点就 `BEGIN` + 3–5 条 SQL + `COMMIT`。一轮 2400 个候选会产生上万条语句与 2400 次提交。
   - 改为 `save_batch`：每个内核批次一个事务，按 identity 顺序锁 registry，集合 upsert attempts/connectivity，并只翻转 available 真正变化的行。
4. 五个服务启动时并发执行完整 `schema.sql`，空库首启时 4 个进程报 `schema: db error` / `base schema: db error` 后重启；另外 liveness/exit/attributes/source 各自复制了一份局部 DDL。
   - `store::ensure_schema` 改为事务内 `pg_advisory_xact_lock('node-explorer-schema')` + `node_explorer_service_migrations` 版本行，统一执行 `schema.sql` + `ingestion.sql`；局部 `SCHEMA_SQL` 与 source 的重复执行全部移除。

验证：`cargo test --locked --lib` 60 passed / 4 ignored，`cargo check --locked --bins` 通过；临时 PostgreSQL 18 容器验证空库 DDL 连续执行两次、生产 dump 存量升级（occurrence 表删除、registry/connection/batch/视图行数保留）、批量写入 SQL 抽样。主机 load 主要由同机 `ipguard-worker` 的 sing-box 进程贡献，node_list 各容器 CPU 均低于 1%，因此本轮不动内核并发参数。

## 8. 2026-12-25 二次清理：无用列、孤儿数据与表膨胀

运行态复核后删除两个无读取方的列，并清理孤儿 IP 属性与全文死元组：

- `node_explorer_exit_attempts.payload`：所有 2,923 行均为 NULL，Rust 不再读写；实际 DROP COLUMN，schema 升至 `2026122502`。
- `node_explorer_source_connections.first_seen_at`：Rust 查询和写入均不使用；实际 DROP COLUMN。
- `node_explorer_ip_attributes` / `node_explorer_attribute_attempts`：删除 32 条已无任何 `node_explorer_exits.ip` 引用的孤儿记录。
- 对全部 `node_explorer_*` 表执行 `VACUUM (FULL, ANALYZE)`，回收历史更新产生的死元组并释放 6 MB（49 MB → 43 MB）。
- 移除失效 GitHub 来源 `fmw86-socks5`、`fmw86-http` 与 `Barabama/FreeNodes`；生产 `.env` 的 `SOURCE_PROVIDERS` 改为 `subs-check,qilan,proxio-all,xyzs996-all`，source-ingest 告警来源由 4 个降至 1 个（剩余 qilan 会话失效）。
