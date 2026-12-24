# Rust 迁移与低配服务器资源方案

更新：2026-11-21。状态：方案初版；实际实现与验证见 `docs/rust-migration-implementation.md`（2026-11-22）；2C2G 全功能容量治理已按 `docs/capacity-direction-2c2g.md` 落地。本文不含代码。
目标：把 PHP 接口层与四个 Go 服务收敛到 Rust，保留现有全部功能，同时把整机资源需求压到低配服务器可运行的水平。

## 1. 结论

1. **必须换，但只换语言不够。** 控制面语言切换大约省 200–350MB；而整机内存的大头（70%–85%）是"每个节点一个 Xray/Mihomo 进程"，换语言一行都动不到它。
2. **真正的第一杠杆是内核批处理**：一个内核进程装载一批节点，而不是一个节点。内存从"每节点 25–100MB"降到"每节点约 10KB 量级"，24k 节点的常驻内核内存从 1.2–2.1GB 降到 200–300MB。
3. 三条主线按收益排序：**内核批处理 → PHP/Go/Node 收敛到 Rust → 接口查询下推 SQL**。
4. 目标态（24k 可用节点）：控制面 + 内核合计 **350–550MB**（不含 PostgreSQL），2C2G 服务器可跑，1C1G 在 PG 外置的前提下也能跑。

## 2. 现状资源画像

实测部分只有接口层（见 `docs/service-refactoring/12-realtime-query-cleanup.md`：10 万节点 / 1,000 可用时，facts 查询 10.5ms、当页 payload 1.44ms、PHP 全流程 39–44ms）。其余为按进程模型与配置推算的估算区间，需 P0 阶段实测确认。

| 组件 | 实例 | 单实例估算 | 合计估算 | 说明 |
| --- | --- | --- | --- | --- |
| PHP API（webman） | 4 worker + master | 30–45MB / worker | 140–200MB | 另有 per-worker `memory_limit=128M`，24k 可用节点时单请求就可能打爆 |
| node-source | 1 | 20–30MB | 20–30MB | Go 服务 |
| Node 转换器 | 单飞，一次一个 | 40MB + 最多 192MB 堆 | 60–250MB（瞬时） | `--max-old-space-size=192` |
| node-liveness | 1 + 12 Xray + 12 Mihomo | 20–35MB + 内核 | 1.0–1.7GB | 12+12 并发，8s 超时 |
| node-exit | 1 + 4 Mihomo | 15–25MB + 内核 | 250–420MB | 4 并发，25s 超时 |
| node-attributes | 1 | 15–25MB | 15–25MB | 纯 HTTP + 配额节流 |
| 容器/镜像开销 | 5 容器 | — | 25–50MB |  |
| **合计（不含 PG）** | | | **1.5–2.7GB** |  |
| PostgreSQL 连接 | PHP 4×8 + Go 各 2–4 | — | 峰值 40+ 连接，服务端 200–400MB | 若 PG 同机，这部分不可忽略 |

规模参照：当前 5,717 注册 / 952 可用；`.env.example` 按 2.4 万节点规划（"8 并发、12 秒超时一轮 9 小时"的注释即来自这里）。

## 3. 关键算术：为什么只换语言不够

测活一轮的时间由并发与单节点耗时决定：

- 24k 节点、3 并发、8s 超时 ≈ **17.8 小时**；24 并发 ≈ **2.2 小时**。
- 要做到 30 分钟一轮，需要约 **12–13 个节点/秒**的完成速率，按单节点 2s 平均即约 **24 路并发**。
- 进程模型下并发上限 = 同时在跑的内核数；每个内核 25–100MB。
- 所以"30 分钟刷新"⇒ 24–72 个内核 ⇒ **1–2GB 内存**，且每次探针还要付 100–300ms 的进程启动成本。

结论：**在当前"每节点一内核"模型下，无论用 Go、PHP 还是 Rust，低配服务器都装不下。** 改语言只是把编排层的几十毫秒省掉，对 1–8 秒/探针的基数影响不到 5%。

## 4. 目标架构

### 4.1 进程与二进制

一个 Cargo workspace，产出 5 个静态二进制（api / source / liveness / exit / attributes），共享 domain、数据库、错误码、日志。

- `musl` 静态链接，`lto = "fat"`、`codegen-units = 1`、`panic = "abort"`、`strip = true`
- 分配器用 `mimalloc`（大量短生命周期小对象，碎片与 RSS 都更低）
- 不再需要 PHP、Composer、PHP 扩展、Node 运行时（P4 完成后）

### 4.2 内核批处理（核心改动）

**只替换"执行层"，不动"调度与状态层"** —— 这是功能保全的关键原则。

- **Xray**：一个进程装载一批节点（B=200–500）。每个节点一个 inbound（unix socket）+ 一个 outbound，用 `routing.rules` 的 `inboundTag → outboundTag` 精确绑定。批内并发 = 批大小，批末整体重启换下一批。
- **Mihomo**：一个进程装载一批节点，用 N 个 `listeners`，每个 listener 绑定一个 `proxy`（需要在 1.19.27 上验证该字段行为）。批末重启。
- **批前自检**：整批配置先跑一次离线校验（Xray `run -test`，约 50ms），失败则二分拆批定位坏配置，避免一个坏节点带走整批。
- **每内核固定**：`GOMAXPROCS=1`、`GOMEMLIMIT=64–96MiB`、`GOGC=50`；`nofile ≥ 4096`（单进程 200–500 个 socket）。
- **保留的语义**：Xray 优先、Mihomo 兜底、双目标（gstatic / cloudflare）、直连对照、指数退避、incarnation 与配置摘要校验、3:1 交错调度、单实例 advisory lock —— 全部沿用现有实现，只是把"起一个进程"换成"从批里拿一个入口"。
- **必须承认的取舍**：故障隔离粒度从"单节点"变成"单批（200–500 节点）"。缓解手段：批前自检、二分重试、批大小可调、单批崩溃只影响本批且当轮立即重排。

收益：内核内存从约 50MB/节点降到约 0.1–0.5MB/节点；24k 节点一轮从"数小时 + 1–2GB"变成"6–16 分钟 + 200–300MB"。

### 4.3 Rust 侧选型

| 模块 | 选型 | 要点 |
| --- | --- | --- |
| api | axum + tokio + tokio-postgres + tower-http | 单进程单连接池 8–12 条（对比 PHP 4 worker × 8 的 32 条）；静态资源直接由 tower-http 提供 |
| 会话 | HMAC 签名 Cookie | 无状态，保留"重启即失效"的语义；不引入 Redis |
| 限流 | 进程内滑动窗口 | 每来源 IP 15 分钟 10 次，语义不变 |
| 开放接口 | hmac + sha2 + 现有 nonce 表 | 验签、防重放语义逐字对齐 |
| source | reqwest + notify | 目录监听、订阅抓取、公开代理源、Qilan |
| liveness / exit / attributes | tokio + 进程池 + 专用锁连接 | 调度器逻辑原样平移，只换 Probe 实现 |
| 共享领域层 | serde + serde_json | 直接承载现有 `domain.Node` 形状，等价替代 PHP 里 19KB 的手工 `NodePresenter` |

### 4.4 接口查询下推（低配下是硬需求，不是优化项）

当前每个请求把全部可用节点读进内存再筛选排序。1,000 行时占 40ms、几十 MB；到 24k 行时是**每请求数十 MB**，PHP 在 128MB/worker 上限下会直接 OOM。低配服务器上必须改成：

1. 写入时生成持久化排序键（`sort_name`：去国旗 emoji + 小写 + 数字零填充），保留原有的 natural-sort 语义；
2. facets 用单条 `GROUP BY`；
3. summary 用 `percentile_cont(0.5)`；
4. 分页用 SQL `LIMIT/OFFSET` + 稳定排序键，payload 仍按当页 identity 取。

结果：每请求内存从 O(N) 降到 O(page)（约 1–2MB），与节点规模基本无关。

## 5. 资源预算

| 项 | 现状（24 内核） | 目标（1k 可用） | 目标（24k 可用） |
| --- | --- | --- | --- |
| Rust api | 140–200MB（PHP） | 25–40MB | 25–40MB |
| Rust source（含内置转换） | 60–250MB | 25–45MB | 25–45MB |
| Rust liveness + 批内核 | 1.0–1.7GB | 20–35MB + 100–150MB | 20–35MB + 150–250MB |
| Rust exit + 批内核 | 250–420MB | 15–25MB + 80–100MB | 15–25MB + 80–120MB |
| Rust attributes | 15–25MB | 15–25MB | 15–25MB |
| 容器/镜像 | 25–50MB | 0（可单容器多进程或 5 个精简镜像） | 同左 |
| **合计（不含 PG）** | **1.5–2.7GB** | **280–420MB** | **350–550MB** |
| PG 连接数 | 峰值 40+ | 8–12 | 8–16 |

结论：**2C2G 可跑且有余量；1C1G 在 PostgreSQL 外置时可跑**（24k 节点建议 2 核，否则一轮时间与接口延迟互相争抢）。

## 6. 分期与验收

| 阶段 | 内容 | 周期 | 验收指标 |
| --- | --- | --- | --- |
| P0 | 基线实测：`docker stats`、逐服务 RSS、内核数量与单内核 RSS、接口 p50/p95、PG 执行计划 | 3–5 天 | 拿到现状真实数字，替换本文估算 |
| P1 | 内核批处理（语言无关）：Xray 多 inbound 路由、Mihomo 多 listener、批前自检、二分重试、GOMEMLIMIT 固定 | 1–2 周 | 24k 节点一轮 ≤30 分钟；内核常驻 ≤300MB；单节点内存成本 ≤10KB；成功率与现网一致（±1pp） |
| P2 | API 迁移 Rust + 排序键 + SQL 下推 + 会话/限流/开放接口/静态 | 4–6 周 | 24k 可用时接口 p50 ≤15ms、p95 ≤40ms；单请求内存 ≤2MB；JSON 逐字节对齐 |
| P3 | 四个 Go 服务迁移 Rust（调度层平移，执行层接 P1） | 6–8 周 | 全功能回归通过；控制面合计 ≤120MB；race/压力测试通过 |
| P4 | 转换器 Rust 化（可选） | 2–4 周 | 对 `source_connections` 语料 canonical 100% 一致，影子运行 1 周零差异；否则保留 Node 并 `--max-old-space-size=64` |
| P5 | 压测、灰度、回滚演练 | 1–2 周 | 低配机型实测达标；回滚脚本可用 |

**顺序不能反**：P1 决定机器装不装得下，P2/P3 决定 CPU 与内存余量。先做语言迁移会白花两个月，最后还是被内核内存卡住。

## 7. 功能保全矩阵

| 功能 | 现实现 | 新实现 | 验收方式 |
| --- | --- | --- | --- |
| 列表筛选/排序/分页/分面/概要 | PHP `LiveResults` | Rust + SQL 下推 | 同一份数据逐字段对比；natural-sort 与 NULLS LAST 语义一致 |
| 节点 JSON 形状（字段顺序、omitempty、nil→null） | PHP `NodePresenter` | serde 结构体 | 逐字节 diff |
| 登录/会话/登出/过期 | Workerman 文件 session | HMAC 签名 Cookie | 8 小时有效期、重启失效、SameSite/HttpOnly 一致 |
| 登录限流（每 IP 15 分钟 10 次） | PHP 进程内 | Rust 进程内 | 并发下计数准确 |
| 复制节点链接（rawLink / generatedLink） | PHP + registry | Rust 直读 | 相同 identity 返回相同链接；普通列表仍剥离 |
| 服务监控 `/api/services` | PHP 读心跳 | Rust 读心跳 | 五个服务 + 两组队列 + 在途数一致 |
| 开放接口 HMAC + nonce 防重放 | PHP | Rust | 同签名同 nonce 二次请求被拒 |
| 采集：目录监听/订阅/公开源/Qilan | Go | Rust | 各来源批次、幂等重放、部分失败语义一致 |
| 严格指纹与 Sub-Store 语义 | Node 转换器 | P4：Rust 转换器（门禁不过则保留 Node） | canonical 指纹 100% 一致 |
| 测活：Xray 优先 / Mihomo 兜底 / 双目标 / 直连对照 | Go 每节点一进程 | Rust 批内核 | 成功率、判定码、退避、incarnation 校验一致 |
| 出口探测与归属地固定 | Go | Rust | verified 语义、pinned_country 行为一致 |
| IP 属性多供应商投票与配额 | Go | Rust | 投票结果、冷却、跨副本配额一致 |
| 静态资源与 404 语义 | PHP | tower-http | `404 page not found\n` + nosniff 逐字对齐 |
| 部署与自动更新 | compose + shell | 精简 compose + 同款脚本 | 一键起停、健康检查、回滚 |

## 8. 风险与对策

| 风险 | 影响 | 对策 |
| --- | --- | --- |
| 批内核故障放大 | 一批 200–500 节点同时判"基础设施错误" | 批前 `-test` 自检、二分重试、批大小可调、失败批当轮重排 |
| Mihomo `listeners` 绑定 proxy 的行为与版本不符 | 兜底路径不可用 | P1 第一件事在 1.19.27 上验证；不行则退回"每批一进程 + 批内顺序探测" |
| Xray 多 inbound 路由规则规模 | 配置体积、连接建立开销 | 用 `inboundTag` 精确规则（非线性匹配可用 `balancers` 分桶）；单批上限 500 实测 |
| Sub-Store 语义重写 | 指纹变化 ⇒ 重复节点、链接丢失 | P4 用现有语料做门禁；不过关就保留 Node（唯一非 Rust 运行时） |
| JSON 字节契约漂移 | 前端字段缺失/多字段 | serde 结构体 + 逐字节回归 |
| Rust 生态细节（YAML、unix socket HTTP、子进程回收） | 实现摩擦 | YAML 用 `serde_norway`；HTTP over UDS 用 hyper 自定义 connector；`kill_on_drop(true)` + 显式 wait |
| 时间与回滚 | 迁移期不可用 | 每个二进制独立可回滚；数据库只增列不出删列；灰度按服务切换 |

## 9. 工作量

- P1：1–2 周（1 人）
- P2：4–6 周（1 人）
- P3：6–8 周（1 人）
- P4：2–4 周（可选）
- P5：1–2 周

合计 **约 3.5–4.5 人月**（不含 P4）；两人并行约 **8–10 周**。

## 10. 不做什么

1. **不用 Rust 内核替换 Xray/Mihomo**。现成 Rust 实现的协议覆盖远不如，Xray 91.1% 的配置接受率是项目核心资产。
2. **不为省内存加长期结果缓存**。现有设计明确禁止快照回退与跨请求长期缓存；实现只保留 5 秒内的请求合并缓存（`RESULTS_CACHE_MS`），不改变数据新鲜度语义。省内存主要靠下推与批处理。
3. **不在 P1 之前做语言迁移**。顺序反了，会在最后发现机器还是装不下。
4. **不一次性切换全部服务**。每个二进制独立灰度、独立回滚。
