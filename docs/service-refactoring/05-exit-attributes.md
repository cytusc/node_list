# 独立出口 IP 属性服务

状态：已重写并完成本地验收，尚未部署。日期：2026-10-26。

入口：[node-attributes](../../backend/cmd/node-attributes/main.go)。实现：[internal/attributes](../../backend/internal/attributes)。Compose 名称保留 `exit-attributes`，命令改为 `node-attributes`。

## 服务边界

仅依赖 PostgreSQL 与供应商 HTTP API。自行轮询缺失数据；没有 Redis 队列、manager 调用、下游任务、恢复或退役联动。分类和地区请求从服务所在服务器发出；IPPure 与 IPFinal 风险查询从当前可用、已验证节点中随机选取最多 3 个作为 carrier，经本机 Mihomo 代理转发。carrier 只改变风险供应商看到的请求源地址，目标 IP 仍由接口路径携带，不重新探测出口。

只写 `node_explorer_ip_attributes`、自有 `node_explorer_attribute_attempts`、`node_explorer_attribute_limits`、`node_explorer_ippure_carriers`、`node_explorer_ipfinal_carriers` 和自身 `node_explorer_service_status` 心跳。注册表、节点可用状态、出口事实、测活、生命周期、历史快照和通用任务均只读或不访问。住宅分类结果不再回写 `historical_residential`。

复用现有 `ipcheck` 供应商客户端与分类模型、`collector` 的 IPPure 协议客户端和 ASN 缓存，以及 `kernel` 的 Mihomo 批处理启动能力；PostgreSQL 使用 `pgx/v5`/现有 Rust 连接池。没有另写供应商协议、通用任务系统或代理内核。

## 输入与补缺规则

每秒有空闲 worker 时，扫描注册表和出口事实，满足以下全部条件才入选：

1. 至少一个节点 `available=true`。
2. 出口 `verified=true`、无错误、payload 与列中的 IP 一致。
3. 出口 incarnation 等于当前注册表 incarnation，避免复用旧节点记录的出口。
4. IP 是有效公网地址；排除私网、回环、链路本地、组播、保留/文档地址以及 CIDR、zone 和映射 IPv4 表示。
5. 该 IP 缺少分类或风险结果，且自有重试时间已到。

旧出口没有 incarnation 或 verified 时暂不处理，等待独立出口服务重新核验。注册表是可用状态的唯一输入，不要求历史快照或旧 connectivity 记录存在。不用节点服务器地址代替出口 IP。

以 IP 为去重键，扫描时先对符合条件的出口 IP 去重，再关联共享属性和重试记录。多节点共用一个 IP 只查询、保存一份属性；新节点使用已有 IP 时直接复用已完成组件，风险补全也保留已有国家代码。分类、风险和地区分别判断缺失：

| 组件 | 已有数据判定 | 缺失时行为 |
| --- | --- | --- |
| 网络分类 | classification.types 非空，或历史 attributes 含明确网络类型标签 | 调用配置的 ipcheck 来源，汇聚网络类型和来源证据 |
| IPv4 风险 | status=success | 同时调用 IPPure 与 IPFinal 两个来源，补 ASN、组织、国家、来源、评分、标签和可选流量统计；IPPure 结果作为主字段来源，IPFinal 结果另存 `ipfinal` 对象并参与分类证据；IPPure 未成功时由 IPFinal 回填主字段并记录 `riskProvider=ipfinal` |
| 地区 | country 非空 | 仅对仍有可用节点使用的有效出口 IP 补查；IPPure 未返回国家代码时调用免费的 ipwho.is HTTPS API，校验响应 IP 与查询 IP 一致，不覆盖 IPPure 已有结果 |
| IPv6 风险 | 当前供应商不支持 | 不发送风险请求；仍可补网络分类 |

住宅、机房、商业、移动等明确类型都算已获取；不强制住宅。只有失败、配额冷却、空证据或“类型未知”不算成功分类。已有的成功组件不重新查询、不按 TTL 周期刷新，只有缺失组件重试。可选 ASN 流量统计的 no-data / query-failed 不会让已成功的风险评分反复重查。此服务不承诺对已有属性长期刷新；其职责就是补缺。

失败保留已有成功信息和对应查询时间；风险尝试状态另存，两个风险来源各自记录尝试状态（`riskQuery*` 与 `ipfinalQuery*`）。分类成功但风险失败时只会再次请求风险，反之亦然。类型证据与风险结果保持现有读取结构兼容；分类仍使用现有来源汇聚规则，不以一次 HTTP 成功或 unknown 结果代替明确类型。

### IPFinal 协议与归一化

- 上游页面 `https://ipfinal.com/ip?q=...` 是 Vue SPA，实际接口为 `GET {IPFINAL_ORIGIN}/pow` 与 `GET {IPFINAL_ORIGIN}/report/{ip}`（默认 `https://api.ipfinal.com/api`），请求带 `x-client: ip-risk-client`、每客户端随机的 24 位十六进制 `ip-session`、`Origin`/`Referer` 站点头和浏览器 UA。
- PoW：取 `/pow` 返回的 `challenge` 与 `difficulty`，计算 `SHA-256("<challenge>:<nonce>")` 前 `difficulty` 个 bit 为 0 的 `nonce`（上限 30 bit、8 秒超时），随报告请求带 `x-pow-challenge`、`x-pow-nonce`；若返回 HTTP 428，按响应体 `pow` 重新计算并重试（最多 2 次）。`/pow` 与 `/report` 必须经同一个 carrier 出口发出。
- 报告成功响应为 `application/x-ipf-enc`：`iv(12) || ciphertext || tag(16)`，AES-256-GCM，密钥为 `SHA-256("aes:" + challenge)`，无 AAD；使用 `ring` 解密后解析 `{ok,data}`，并校验 `data.ip` 与目标 IP 一致。
- IPFinal 纯净度 `score.total` 0–100 越高越干净；写入共享字段时换算为 `score = 100 - score.total`（越低越纯净），`label` 复用现有分段。`ipType` 映射到现有网络类型标签（residential→住宅IP、hosting→机房IP 等），`isNative` 映射原生IP/广播IP，`humanRatio` 映射 human/bot 流量比，`geo.countryCode` 映射国家代码。
- IPFinal 独立明细保存在 payload 的 `ipfinal` 对象：`purity`/`level`/`band`/`ipType`/`isNative`/`humanRatio`/`usageType`/`companyType`/命中的 `factors`/命中的 `blacklists`/`updatedAt`/`checkedAt`/`queryMode`。

## 调度、限流与提交

- 默认 3 个 worker、每 IP 总预算 45 秒，最多在途 worker 数量的任务；同 IP 不并发。
- 缺失组件失败或未完成后默认冷却 1800 秒，自有尝试表持久化，重启不会立即重试。
- 供应商客户端保留来源隔离、缓存、配额头和 Retry-After；冷却时间另存自有 PostgreSQL 表，重启保留。Redis 限流依赖已删除。
- IPPure 请求序列全局串行，成功及目标级拒绝的序列间隔至少 1.5 秒；只有服务级错误（HTTP 5xx、未知错误或直连兜底失败）才对该上游全局冷却 30 分钟，避免为单个出口或单个目标放大故障。
- 每次 IPPure 查询从当前可用、已验证节点中按实际出口 IP 去重，优先最久未使用且不在冷却中的出口 IP，随机打散后最多选择 3 个不同出口作为 carrier，通过本机 Mihomo 代理访问供应商；carrier 只改变 IPPure 看到的请求源地址，目标 IP 仍由接口路径携带。传输失败、`upstream-quota`、HTTP 403/429 等归因到当前 carrier 出口：写入 `node_explorer_ippure_carriers` 并冷却该出口（配额耗尽默认 6 小时，403/429 默认 30 分钟且 429 优先遵循 Retry-After（秒数或 HTTP 日期，不设上限），其他传输失败默认 30 分钟），继续尝试下一个不同出口；若取样的全部出口都返回 403/429/`upstream-refused`/`signature-failed`/`invalid-json`，按服务级错误冷却 IPPure 30 分钟；只要混有传输错误或配额耗尽，就只按出口级失败处理。`incomplete-data`/`ip-mismatch` 等目标数据问题只记入该目标并进入 6 小时重试，不冷却 IPPure。无可用 carrier 或 Mihomo 启动失败时不消耗目标重试额度，仅短退避。成功时在属性中记录 `queryMode=carrier`（直连兜底为 `direct`），便于区分来源。
- 服务器直连兜底默认关闭（`IPPURE_DIRECT_FALLBACK=0` / `IPFINAL_DIRECT_FALLBACK=0`）；显式开启后仅在全部 carrier 传输失败时直连，直连失败按服务级错误处理。
- IPFinal 与 IPPure 使用同一套 carrier 选择、错误分层与限流逻辑，但状态完全隔离：独立串行锁与 1.5 秒序列间隔、独立 `node_explorer_attribute_limits(provider='ipfinal')` 服务级冷却（30 分钟）、独立 `node_explorer_ipfinal_carriers` 出口级冷却（403/429/传输失败等，配额耗尽 6 小时，429 优先遵循 Retry-After）；`pow-failed`/`decrypt-failed` 归为 carrier 级阻断错误，全部取样出口均被阻断时冷却 IPFinal 30 分钟。同一目标先查 IPPure 再查 IPFinal，任一来源有结果即视为风险已补全，另一来源的失败单独记录且不覆盖已成功字段。
- 调度按当前可用节点出口的 IP 去重后轮流处理，优先尚未真正请求过风险供应商的 IP；正在执行中的目标 IP 跨调度周期保持占用并在任务结束（含提前返回）时释放，避免重复派发；两个风险供应商都处于全局冷却期间不派发仅缺风险的 IP。免费地区/分类补全可以保存占位，但不会提前消耗该 IP 的风险重试时间；只有风险供应商实际返回了该目标的结果（成功或目标级拒绝）才写入新的重试 `next_at`，避免 carrier 或冷却问题批量把未查询 IP 推迟 6 小时。
- 免费地区补缺先使用 ipwho.is；失败或限流时回退到 IP-API，并校验响应 IP。地区查询全局串行，成功序列间隔至少 2 秒；两个来源都失败时持久冷却 30 分钟。只保存国家代码供现有地区筛选和展示使用，不把单一地理库结果当成精确城市定位。
- 执行前重检是否仍符合输入条件；地区兜底和其他属性查询共用此限制，只处理至少一个可用节点仍在使用的有效出口 IP。提交前重新查询并对仍在使用该 IP 的一个可用节点及其出口行加共享锁，持有到提交。
- 若最后一个可用使用者已失活、换 IP 或 incarnation 不匹配，丢弃迟到结果；若另一个可用节点仍使用同 IP，结果仍可保存。
- 使用与旧属性 worker 一致的 PostgreSQL advisory lock，拒绝双实例；事实写入和心跳全部经持锁独占连接串行执行。所有权连接丢失后旧实例不能提交。
- 每 5 秒心跳，30 秒过期；退出取消并等待全部任务，自身心跳标记停止。供应商失败不导致节点变不可用。

## 配置与启动

```sh
go -C backend run ./cmd/node-attributes
go -C backend run ./cmd/node-attributes -health
npm run build:attributes
```

| 变量 | 默认值 | 约束/用途 |
| --- | --- | --- |
| PGHOST / PGPORT / PGDATABASE / PGUSER / PGPASSWORD | 标准 PG 环境 | PostgreSQL 16+；独立小连接池 |
| ATTR_WORKERS | 3 | 1～32 |
| ATTR_TIMEOUT_SECONDS | 45 | 5～120 秒，单 IP 总预算 |
| ATTR_RETRY_SECONDS | 1800 | 10～86400 秒，仅缺失组件 |
| IP_PROVIDERS | 空=现有全部来源 | ipinfo,ip-api,ipregistry,abuseipdb,ipapi,ip2location 子集 |
| IPPURE_API_ORIGIN | https://api.123169.xyz | 经当前可用节点 carrier 转发的风险供应商地址 |
| IPPURE_EXIT_FAIL_COOLDOWN_SECONDS / IPPURE_EXIT_QUOTA_COOLDOWN_SECONDS / IPPURE_EXIT_HTTP_COOLDOWN_SECONDS | 1800 / 21600 / 1800 | carrier 出口级冷却：传输失败 / 配额耗尽 / 403·429 等拒绝 |
| IPPURE_DIRECT_FALLBACK | 0 | 1 时允许全部 carrier 传输失败后直连兜底 |
| IPFINAL_API_ORIGIN / IPFINAL_SITE_ORIGIN | https://api.ipfinal.com/api / https://ipfinal.com | IPFinal 接口地址与请求头站点来源 |
| IPFINAL_EXIT_FAIL_COOLDOWN_SECONDS / IPFINAL_EXIT_QUOTA_COOLDOWN_SECONDS / IPFINAL_EXIT_HTTP_COOLDOWN_SECONDS | 1800 / 21600 / 1800 | IPFinal carrier 出口级冷却：传输失败 / 配额耗尽 / 403·429·PoW·解密等拒绝 |
| IPFINAL_DIRECT_FALLBACK | 0 | 1 时允许全部 carrier 传输失败后直连兜底 |
| ipwho.is / IP-API | 固定 API | 无需 token；仅在 IPPure 和已有数据均无国家代码时自动查询，ipwho.is 失败时使用 IP-API |
| IPINFO_TOKEN / IP_API_PRO_KEY / IPREGISTRY_API_KEY / ABUSEIPDB_API_KEY | 空 | 对应来源凭证 |

显式配置的 IP_PROVIDERS 若没有任何有效来源，启动失败。供应商现有客户端负责解析、认证和重试；部分公共源可能拒绝服务器出口，请配置供应商凭证或可用来源，不通过重新引入节点租约解决。

不运行共享 schema 迁移。启动只建立自有属性输出、尝试和冷却表；注册表、出口和公共心跳表需预先按共享契约建立。

## 删除与精简

- 删除旧 node-worker 的 exit-attributes 角色和 Config / Runner / admission / probes / schedule / paths / observations / limits 中的旧任务执行实现。
- 删除旧的 manager 风险租约；Rust 实现重新在服务内按当前可用节点选择 carrier，通过复用的 Mihomo 代理转发 IPPure 请求，仅在 carrier 传输失败时直连兜底。
- 删除属性/风险任务自续期、优先级通道、任务补投、住宅历史标记回写和无调用的 Redis taskqueue / ratelimit 包及依赖。
- 删除旧 attributes-repair 命令；删除覆盖历史和不可用节点属性的 ip-type-clean 命令及部署脚本，避免继续绕过本服务写属性。
- 保留 IPPure carrier 转发能力与供应商适配器；旧只读审计命令已删除。四个独立业务服务均不再依赖 manager；后续按用户要求删除 manager 及共享 Mihomo / Redis 部署，见 [退役记录](11-project-cleanup.md)。

## 验收与切换

隔离 PostgreSQL 测试不建立 snapshots、connectivity、work、Redis 或 manager，供应商测试使用受控响应，不消耗生产配额。

- [x] 只选可用、已验证、当前 incarnation 的有效公网出口；共享 IP 去重。
- [x] 已完成组件不重查；失败重试冷却；商业分类与 IPv6 行为。
- [x] 最后可用使用者失活、换 IP、换 incarnation、出口失效时不提交；其他可用使用者仍存在时可以提交。
- [x] 不写节点可用状态，不产生任务或依赖快照；部分成功字段保留。
- [x] 供应商冷却持久化、重复实例拒绝、失锁禁止提交、停止心跳失效。
- [x] 并发上限、执行前复检、取消后等待全部任务退出。
- [x] 全后端 race 测试、go vet、10 项部署脚本测试、新二进制构建及 Compose 属性依赖断言通过。
- [ ] 生产镜像及容器验收（本机无 Docker）、生产配额/直连成功率观测和部署。

切换先停止旧 exit-attributes worker，再部署新二进制。旧 attributes / risk 工作表记录和 Redis 引用不再消费，不阻塞自有扫描；本轮不连接生产删除历史队列或属性。回退必须先停新服务再恢复旧版本，不能混跑两套写入者。保留新增表可供回退后排查。
