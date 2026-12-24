# Node Explorer

React／TypeScript 节点浏览器，接口层已迁移到 Rust（`backend-rust/`，输出 api / node-source / node-liveness / node-exit / node-attributes 五个二进制），保留原 PHP（webman）与 Go 实现用于回滚。实时展示 subs-check 和 Qilan 节点的当前连通性及出口 IP 属性。支持筛选、分页、详情、列设置和深浅主题。

Rust 迁移的实现、验证与低配部署说明见 [Rust 迁移实施记录](docs/rust-migration-implementation.md)；低配资源方案见 [Rust 迁移与低配方案](docs/rust-migration-low-spec.md)；2C2G 全功能容量方案与落地记录见 [2C2G 容量方向](docs/capacity-direction-2c2g.md)；接口契约样本见 [接口契约样本](docs/contract-samples.md)。前后端已拆成两个独立镜像：后端 `Dockerfile.rust` 只含 Rust 二进制，前端由独立 Web 镜像 `deploy/web/Dockerfile` 构建静态文件并提供同源入口与 `/api` 反向代理。2C2G 单机推荐全内置 PostgreSQL 的 `compose.2c2g.yaml`；需要外部 PG 时仍用 `compose.rust.yaml`：

```bash
docker build -f Dockerfile.rust -t ghcr.io/cytusc/node_list:rust-latest .
docker build -f deploy/web/Dockerfile -t ghcr.io/cytusc/node_list-web:rust-latest .
docker compose -f compose.2c2g.yaml up -d   # 2C2G：内置 PostgreSQL + PG 调优
# docker compose -f compose.rust.yaml up -d  # 外部 PostgreSQL
```

对外入口是 `node-explorer-web`（默认绑定 `127.0.0.1:3001`，可用 `BIND_ADDRESS`／`WEB_PORT` 调整），`node-explorer` API 只在 Compose 内网监听 3001；`compose.2c2g.yaml` 的 PostgreSQL 也不再映射宿主端口。

旧的 PHP/Go 路径仍保留在 `webman/`、`backend/`，`compose.yaml` 与 `Dockerfile` 未改动。

现在由五个应用服务运行：API、来源导入、独立节点测活、出口探测、IP 属性。**只有 `node-liveness` 测试并维护节点是否可用：兼容节点优先 Xray，其他节点及 Xray 失败回退 Mihomo。** 测活只依赖 PostgreSQL 和私有内核，不依赖 Redis、共享 manager 或其他业务服务，不执行恢复、退役和删除。

服务边界与升级见 [MODULAR_SERVICES.md](MODULAR_SERVICES.md)，测活实现见 [独立节点测活](docs/service-refactoring/10-node-liveness.md)。

## 开发与运行

前端源码、Vite/TS 配置与 npm 清单都在 `frontend/`；根目录 `package.json` 只保留跨服务脚本与 Playwright 测试工具。需要 Node.js 22.14+、PostgreSQL；接口/旧路径调试另需 PHP 8.1+（含 pdo_pgsql／pcntl／sockets／mbstring 扩展）与 Go 1.26+。复制 `.env.example` 为 `.env`，填写 PostgreSQL 连接配置。

```bash
npm ci                        # 根目录：Playwright、concurrently
npm --prefix frontend ci      # 前端依赖
npm run build                 # 构建前端到 frontend/dist
npm run dev                   # Vite(5173) + 开发期 API（当前脚本走 PHP 8 webman）
```

打开 http://localhost:5173 。生产由独立 Web 镜像提供静态文件，不再需要后端进程托管 `dist`。另外分别运行来源和工作进程（测活需安装 Xray / Mihomo 并导出 PG* 环境变量）：

```bash
npm --prefix services/node-source-converter ci --ignore-scripts
go -C backend run ./cmd/node-source
go -C backend run ./cmd/node-exit
go -C backend run ./cmd/node-attributes
go -C backend run ./cmd/node-liveness
```

前端生产构建使用 `npm run build`（= `npm --prefix frontend run build`）。Rust 生产路径用 `cargo build --locked --release --bins`（在 `backend-rust/`）产出 `api`、`node-source`、`node-liveness`、`node-exit`、`node-attributes` 五个二进制，或直接用 `Dockerfile.rust` 镜像；`api` 只提供 `/api/*`，页面由 `deploy/web` 的 nginx 提供并把 `/api` 反代到 `node-explorer:3001`。采集额外需要 Node.js >=22.14.0 与锁定的转换器依赖（镜像已包含）；实现说明见 [采集服务文档](docs/service-refactoring/02-source-ingest-implementation.md)。运行时必须接入 PostgreSQL，不再使用 SQLite。旧 PHP/Go 路径（`npm start`、`npm run build:source` 等）保留用于回滚。

## 容器部署

复制 `.env.example`，填写已有 PostgreSQL 的连接信息、所在外部 Docker 网络 `POSTGRES_NETWORK` 和宿主订阅目录 `SUBS_CHECK_HOST_DIR`。数据库用户需要建表权限。设置 `release.env` 中 `IMAGE_TAG` 为包含本次模块化实现的版本。

```bash
bash deploy/compose.sh config --quiet
bash deploy/compose.sh pull
bash deploy/compose.sh up -d
bash deploy/compose.sh ps
curl --fail http://127.0.0.1:3001/api/health
```

默认 `COMPOSE_FILE=compose.yaml:compose.subs-check.yaml`，包含五个应用服务和可选上游 subs-check。已有 subs-check 时可只使用 `compose.yaml`。数据库是已有外部服务，不自动新建。只有来源服务挂载订阅目录；测活和出口服务使用私有内核，不发布代理端口。Web 默认绑定 `127.0.0.1:3001`，可用 `BIND_ADDRESS`／`WEB_PORT` 调整。

首次启动执行 `psql -v ON_ERROR_STOP=1 -f backend/internal/database/schema.sql`。旧版本升级必须先停机备份，再执行 `psql -v ON_ERROR_STOP=1 -f deploy/sql/016-retire-legacy.sql`，然后执行 `psql -v ON_ERROR_STOP=1 -f deploy/sql/017-remove-snapshots.sql`；详见 [清理与迁移记录](docs/service-refactoring/11-project-cleanup.md)。升级至节点归属地固定版本时，部署新出口服务前执行 `psql -v ON_ERROR_STOP=1 -f deploy/sql/020-pin-node-country.sql`，以保留现有出口已确认的归属地。

升级至保留探测结果版本时，先停止测活和出口服务，再执行 `psql -v ON_ERROR_STOP=1 -f deploy/sql/021-preserve-observations.sql`，最后启动新服务。迁移会保留仍然有效的测活摘要，避免无关链接变化造成重复探测。

`deploy/node-list.service`、`deploy/node-list-update.service` 和 timer 可安装到 systemd。`deploy/update.sh` 会同步更新五个应用服务，健康检查失败时回滚对应版本。`NODE_EXPLORER_AUTO_UPDATE=false` 可关闭应用自动更新。

## 来源与当前状态

来源只导入配置，新节点等待测活服务验证，重复导入不覆盖可用状态。测活周期默认 2 小时（`LIVENESS_INTERVAL_SECONDS=7200`），异常默认 60 秒重试，间隔从每个节点完成后计算。出口与属性服务读取可用节点，各自维护出口、分类和风险事实；它们的失败不会把节点判为不可用。2C2G 下 liveness/exit/Node 转换通过 PostgreSQL advisory lock 串行占用高内存时段。

IP 分类使用多家供应商独立投票，保留来源、时间和明细。页面默认住宅优先，详情分别展示测活、出口和属性时间。`/services` 和 `/api/services` 展示五个应用服务心跳、测活两组队列和在途数、本轮耗时、峰值内存、内核启动/失败和 PG 等待；退役的队列和小时采样返回空值。心跳和队列采样不输出节点配置或任务载荷。

登录后可在 `/settings` 更新 Qilan 的 `session` Cookie。值保存在 `node_explorer_settings`，接口只返回配置状态和更新时间，不回显 Cookie；source-ingest 每轮优先读取面板值，清除后回退到 `QILAN_SESSION` / `QILAN_SESSION_FILE`。

## API 与后端

- `/api/results?page=1&limit=50`：实时查询当前节点并分页，默认住宅优先；支持 `sort=preferred` 或速度、名称等显式排序。
- `/api/results`：每次请求实时查询数据库，仅返回 `available=true` 的节点；不读取结果文件、不缓存节点结果、不附带来源告警或采集器状态。历史接口已移除。
- `/api/health`：HTTP API 存活。采集使用 `node-source -health`；出口使用 `node-exit -health`；属性使用 `node-attributes -health`；测活使用 `node-liveness -health`。
- `/api/open/v1/countries`、`/api/open/v1/nodes?country=HK&page=1`：独立 HMAC 验签的对外接口，标准模式排序，每页固定 10 条。启用前执行 `deploy/sql/023-open-api.sql` 并配置独立密钥；详见 [对外接口文档](docs/open-api.md)。

后端 `internal/liveness` 与 `cmd/node-liveness` 为独立测活服务；`internal/ingestion` 与 `cmd/node-source` 为独立采集服务；`internal/exitprobe` 与 `cmd/node-exit` 为独立出口服务；`internal/attributes` 与 `cmd/node-attributes` 为独立属性服务；共享 manager 与通用 worker 入口已删除。`internal/database/schema.sql` 定义共享表和视图，`internal/domain` 仅保留共享 JSON 模型与历史链接解码。HTTP 接口在 `webman/`。

旧 Node 运行时与重复调度器已移除。`npm test` 运行当前 PHP API 离线契约测试；`npm run test:backend` 验证 Go。集成测试使用显式 `NODE_EXPLORER_TEST_PG`，不自动连接生产环境。

GitHub Actions（`.github/workflows/release.yml`）按改动范围拆分前后端：`frontend/`、`deploy/web/`、`tests/` 等变更只构建并发布 Web 镜像，`backend-rust/`、`Dockerfile.rust`、转换器变更只构建并发布 Rust 镜像，部署与 SQL 变更两者都构建；打 tag 或手动触发时两者都构建。前端先独立执行 `npm --prefix frontend ci` 与 `npm --prefix frontend run build`；Rust 侧执行 release 全二进制构建、单测、转换器测试、依赖转换器的 ignored 用例，并在空的临时 PostgreSQL 上依次应用 `backend-rust/db/schema.sql`、`ingestion.sql` 与 `deploy/sql/026-qilan-settings.sql`。

发布流程中，`linux/amd64` 和 `linux/arm64` 分别使用 GitHub 原生 runner 构建，不经过 QEMU。每个架构构建后都执行镜像冒烟：Rust 镜像起空库 API 验证 `/api/health`、登录、空结果、未知路径 JSON 与纯文本 404，并验证 `node-liveness -health`；Web 镜像配模拟上游验证页面刷新、静态 404、`/api` 透传查询串/方法/Cookie/鉴权头。全部通过后才合并各自的 manifest、更新版本／`latest` 标签并创建 Release。未在 CI 内执行的 `kernel_batch`、真实外网节点探测、存量库升级/回退与 2C2G 压测在 `docs/frontend-rust-refactor.md` 实施记录中单列。

Docker 构建缓存保存到 `node_list` 镜像的 `buildcache-rust-amd64`／`buildcache-rust-arm64` 标签与 `node_list-web` 镜像的 `buildcache-amd64`／`buildcache-arm64` 标签，仅供缓存，不用于部署。工作流沿用 `GITHUB_TOKEN` 的 `packages: write` 权限，无需新增密钥。`backend-rust/src/api/mod.rs` 与 `store/mod.rs` 的契约样本见 [docs/contract-samples.md](docs/contract-samples.md)。

### 独立出口 IP 属性补全

使用 `node-attributes`，只处理可用节点当前已验证的公网出口，按 IP 去重、分类与风险分别补缺。已有成功属性不周期刷新；失败冷却重试。仅依赖 PostgreSQL 与供应商 HTTP API，不依赖 Redis、manager 或代理节点。旧全库属性清洗和任务修复入口已删除，详见 [服务契约与验收](docs/service-refactoring/05-exit-attributes.md)。

### 队列容量与并发

出口通过 `node-exit` 独立运行，只读取 `available=true` 的节点。`EXIT_WORKERS` 控制私有 Mihomo 最大进程数（默认 4），`EXIT_TIMEOUT_SECONDS` 限制启动与回显总耗时（默认 25 秒）；成功后 1800 秒、失败后 300 秒重试，可用 `EXIT_INTERVAL_SECONDS` / `EXIT_RETRY_SECONDS` 配置。出口失败保留上次地址并清除验证标记，不改变可用状态，不触发属性、风险或其他服务任务。独立账本持久化下一次执行时间，重启无需 Redis 补投。详见 [出口服务设计与验收](docs/service-refactoring/04-exit-provision.md)。

共享 manager、共享 Mihomo 和 Redis 部署已退役；四个业务服务独立运行。详见 [退役记录](docs/service-refactoring/11-project-cleanup.md)。

## 登录与复制节点

节点列表和服务监控需要登录；对应 API 同样校验会话，未登录返回 401。未配置账号时默认关闭数据访问，健康检查仍公开。使用 shadcn/ui 登录表单，支持错误提示、退出及会话过期重新登录。

在 Compose 使用的 `.env`（直接运行 webman 时为 `webman/.env`）配置 `AUTH_USERNAME`、`AUTH_PASSWORD_HASH`。先用以下命令生成密码哈希，输入至少 12 字节密码后按回车、Ctrl-D：

```bash
php webman/tools/hash-password.php
```

将结果用**单引号**包围后填入，例如 `AUTH_PASSWORD_HASH='$2y$…'`，避免 dotenv / Compose 对 `$` 插值。不要提交实际密码或哈希。生产通过 HTTPS 访问并保持 `AUTH_COOKIE_SECURE=true`；本地 HTTP 开发需设为 `false`。配置后重启 API（Compose 需重建 `node-explorer` 容器）。账号配置只传给 API，不进入前端构建。

会话为 HttpOnly、SameSite=Strict Cookie，固定 8 小时有效，容器重建或修改账号 / 密码哈希后失效。每个直连来源 IP 每 15 分钟最多尝试 10 次登录；反向代理下同一代理连接共享额度，不信任客户端提供的转发头。多副本部署需共享会话和限流存储；当前适用于单 API 容器、多 worker 部署。登录阻止匿名读取，不能阻止拥有有效账号的人采集。

列表每行和详情均提供「复制节点链接」。`POST /api/nodes/link` 在登录校验后按节点 identity 读取单个有效节点，优先复制数据库保存的原始分享链接 `rawLink`（逐字保留上游原文）；上游仅提供 IP、端口或 Clash 配置时，由采集服务转换并保存 `generatedLink`，接口直接读取已保存的链接。普通列表响应剥离 `rawLink` / `generatedLink` / `rawConfig`，复制响应禁止缓存。

链接保留规则：原文与生成链接分开保存。采集服务使用固定版本 Sub-Store 完成第三方解析、生成和回读验证，再按严格配置指纹去重；**当前**链接保存在 registry 的 `rawLink` / `generatedLink`，逐批链接历史不再写库（原 `node_explorer_source_links` 已停止写入，可用 `deploy/sql/024-trim-write-only-data.sql` 清理）。链接属于敏感凭据，禁止记录到日志或普通列表响应。

查询直接读取 PostgreSQL 当前记录，不使用历史回退或结果快照；API 仅保留 5 秒内的请求合并缓存（`RESULTS_CACHE_MS`）。监控页只读取当前服务心跳。快照清理与索引分析见 [实时查询清理](docs/service-refactoring/12-realtime-query-cleanup.md)。
