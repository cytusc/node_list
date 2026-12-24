# 前后端独立交付与自有后端全 Rust 重构

状态：执行中（2026-12-24）。M0 基线固化与 M1 独立 Web 已完成并提交，M2–M4 尚未开始；实施记录、验证数字与剩余项见第 7 节。审计基线为 `1769e00` 加本地未提交和未跟踪文件。以下行号对应审计时工作区。以 `docs/rust-migration-implementation.md` 为已有迁移记录，本文补充从工作区到正式发布还缺哪些步骤。

## 1. 审计结论

建议沿用 `backend-rust/` 的五个入口，按业务行为补齐差异。前端保留 React、TypeScript 和 Vite，单独构建与发布。完成条件是所有自有服务端逻辑由 Rust 执行，生产部署无需 PHP、Go 旧程序或自有 JavaScript 转换脚本，前端升级无需重建任何后端程序。

按 2 核 2 GB 单机、PostgreSQL 与后台任务共享资源、多浏览器轮询的情形评估。抽查了构建发布、路由、结果页、转换和存储路径及测试入口。没有逐个核对协议、旧实现的全部分支或外部项目内部代码，未运行线上采集、压测或数据库迁移。下表区分了已观察到的依赖和切换时可能出现的后果。

|优先级|证据与影响|处理及完成标志|
|---|---|---|
|P0 发布|审计时 `git ls-files backend-rust` 为零，`Dockerfile.rust`、两份 Rust Compose 及 `src/pages/Settings.tsx` 也未跟踪。`.github/workflows/release.yml` 第 63–93 行仍验证 Go/PHP，第 307 行归档未包含 Rust 源码。仅从提交检出无法复现本地方案。|先核对待纳入的源码、锁文件、SQL、页面和部署配置。用干净检出构建五个程序和前端，检查发布包内容。排除 target、运行数据、会话、临时归档及本地配置。|
|P0 数据一致性|`backend-rust/src/ingestion/convert.rs` 第 67–73、116、171 行依赖 Node 子进程及固定版本。`services/node-source-converter/converter.mjs` 第 164–175 行将版本和规范化结果用于节点指纹。直接换版本或序列化规则可能把旧节点重新登记，割裂测活和出口记录。|按第 4 节做同输入比对。旧身份集合一致后才切换写入。|
|P1 部署耦合|`Dockerfile.rust` 第 44–54 行把五个程序、转换器、内核和前端打进同一镜像。`backend-rust/src/api/mod.rs` 第 841–848 行负责页面路由与兜底。只删除静态文件会破坏深链接刷新。|先让独立 Web 服务接管页面，再删除 API 静态处理。分别验证页面刷新和 API 错误响应。|
|P1 数据库演进|`backend-rust/src/store/mod.rs` 第 609–613 行内嵌 schema，另有 `backend-rust/db/ingestion.sql`、`deploy/sql/` 与历史 Go 表定义。仅验证空库无法证明存量库可升级或可回退。|建立迁移版本清单，分别演练空库、存量副本、重复执行和上一版读取。|
|P1 验证缺口|`backend-rust/README.md` 单列需 Node 和真实内核的 ignored 测试，现有发布工作流没有 cargo 步骤。前端通过构建不能证明 Rust 接口兼容。|CI 单列转换、真实内核、PG 接口和浏览器测试，报告实际执行数量，缺依赖时明确标记未验证。|
|P2 前端维护|`src/App.tsx` 共 1048 行，同时构造查询、调度请求、维护表格和分页。第 211–313 行已有取消请求、后台跳过和轮询逻辑，拆分时可能出现重复请求和旧结果覆盖。|按第 3 节拆分，用延迟响应与快速切换筛选的用例验证。|

## 2. 边界与目标部署

保留单仓库，优先实现构建、运行和回滚独立。目录搬迁单独提交，避免路径调整掩盖行为差异。

|归属|目标位置和职责|
|---|---|
|前端|`frontend/` 收纳现有 `src/`、`public/`、HTML、Vite、TS、组件配置、npm 清单与锁文件。输出静态文件。根目录 `tests/` 暂留作跨服务验收，调整 Playwright 启动命令与依赖解析。|
|后端|保留 `backend-rust/` 和 Cargo 锁文件。共用一个 Rust 包，独立运行 `api`、`node-source`、`node-liveness`、`node-exit`、`node-attributes`。无需为目录统一先改名。|
|部署|`deploy/` 放 Web 路由、镜像与数据库迁移配置。Web 对外提供同源入口，`/api` 及其子路径转给 api，其余交给静态服务。数据库只向后端开放。|
|历史实现|`webman/`、`backend/` 和自有 `converter.mjs` 在迁移期作为行为参照。最终保留可追溯的历史标签与可用旧镜像，主线删除旧运行入口、依赖、构建和废弃说明。|

外部 GitHub 项目不纳入改写。`compose.subs-check.yaml` 的 subs-check、`Dockerfile.rust` 的 Xray-core 和 Mihomo 继续按上游版本使用。`services/node-source-converter/vendor/NOTICE` 标明 Sub-Store 2.44.2 的发布件和许可，原文件不改，保留来源与许可。Rust 自主实现项目需要的输入输出行为，旧发布件只用于离线对照。项目自写的调用、适配、错误处理和配置属于重写范围。Qilan 等远端来源只迁移本地适配器，不改远端服务。PostgreSQL 继续使用。Node.js 可用于前端构建和迁移期离线测试。

## 3. 前端拆分与接口冻结

先在原目录提取功能，再整体搬迁。保留 `src/lib/api.ts` 的受保护请求 401 事件，登录失败由登录页处理。把 `App.tsx` 缩至会话、导航和页面组合。将结果页分成查询参数与 URL 同步、请求及轮询 hook、表格与分页、详情及复制四部分。复用 `src/lib/data.ts` 和现有 Services、Settings 页面。保持主题、列偏好存储键和刷新后的筛选条件。

保持 `vite.config.ts` 的相对 `/api` 代理方式。生产入口透传 Cookie、Set-Cookie、请求方法、原始查询与鉴权头。`/`、`/login`、`/services`、`/settings` 直接刷新应返回页面。不存在的静态资源返回 404。API 的未知路径与方法错误继续返回既有接口格式，禁止回退到 HTML。核对容器健康检查改用 `/api/health`。

以 `backend-rust/src/api/mod.rs` 第 824–848 行、旧接口实测和 `docs/open-api.md` 建立脱敏请求与期望响应样本。若旧版与当前 Rust 行为不同，先记录具体差异及调用方，再确定兼容结果。

|接口|必须比较的行为|
|---|---|
|GET `/api/health`、`/api/services`|健康状态、鉴权边界、各任务状态与时间字段|
|GET `/api/auth/session`，POST `/api/auth/login`、`/api/auth/logout`|会话建立、失效、注销、Cookie 属性及 401 后页面跳转|
|GET `/api/results`，POST `/api/nodes/link`|筛选、排序并列、分页边界、空值与总数，复制成功和节点消失时的响应|
|GET、POST、DELETE `/api/settings/qilan`|读取、保存、清空与采集生效，响应和日志不含会话明文|
|GET `/api/open/v1/countries`、`/api/open/v1/nodes`|按开放接口文档验证鉴权、分页、字段和错误格式|
|`/api/download`、`/api/downloads`|保留不可用响应，避免被静态站点接管|

## 4. Rust 后端与数据迁移

数据主线为来源批次与出现记录 → 节点注册表 → 连通性及出口记录 → 按 IP 关联属性 → `node_explorer_live_facts`、`node_explorer_live_nodes` → API。箭头表示数据依赖，任务仍按现有调度独立运行。

|程序|职责与验收重点|
|---|---|
|node-source|拉取、解析、去重和登记来源。重复导入不新增身份，失败批次不能把上一次有效数据当成空订阅清除。|
|node-liveness|测活并更新 connectivity。验证超时、取消、重启和重复任务的状态更新。|
|node-exit|调用外部内核，更新 exits。验证批量结果与节点对应、部分失败及子进程清理。|
|node-attributes|按出口 IP 更新 ip_attributes。验证共享 IP、过期刷新及提供方失败时的展示。|
|api|查询、鉴权、设置和开放接口。页面迁出后独立启动，不依赖 dist 或旧服务。|

### 转换器替换顺序

1. 从 `converter.test.mjs` 与脱敏样本建立固定输入，覆盖 URI、Clash YAML、同配置不同名称、默认值、非法项、不可往返项及跨分块重复项。保存旧输出中的接受和拒绝原因、顺序、规范化文本、指纹、原始及生成链接。只使用合成凭据。
2. 在 `ingestion` 内实现 Rust 解析、校验、规范化和链接输出。保留 `strict-v2/sub-store-2.44.2` 作为兼容标识，逐字节比较 `SHA-256(版本 UTF-8 字节 + 0x00 + canonical UTF-8 字节)` 的十六进制值。验证键序、数值、转义和空字段处理。保持现有分块、大小限制与总数校验。
3. 在隔离库对同批输入运行新旧转换，比较接受集、拒绝集、指纹与关联记录。要求无未解释差异、同一节点身份零漂移。若确需修改身份规则，单独制定旧新映射、冲突处理和回退方案，本轮停止切写。
4. 切换为进程内 Rust 调用，移除 `SOURCE_NODE_BIN`、`SOURCE_CONVERTER`、Node 子进程及镜像复制步骤。用没有 Node 的后端镜像完成一次导入、重启、再导入验证。

### 数据库与资源

以 `backend-rust/db/` 为目标定义，逐项对照 `deploy/sql/` 的实际变更和现网迁移记录。先检查列、索引、视图及版本，禁止直接重放所有历史 SQL。用单次迁移任务负责 DDL，五个程序启动时检查版本。迁移期间优先新增兼容字段，清理旧列推迟到回滚窗口结束。保留 `store/mod.rs` 的重任务互斥语义，验证多进程争用和异常退出后重新取得锁。

在同一 2C2G 环境、相同脱敏数据和并发条件下对照旧版，记录整组容器内存峰值、PG 连接数、结果查询 P95、每轮处理量和失败率。包括刷新、批量导入与后台任务重叠的时段。以 `docs/2c2g-staging-acceptance.md` 为验收参考。若出现 OOM、任务持续积压或指标退化，记录基线与差值，定位后再扩大流量。

## 5. 实施批次和回滚

|批次|交付与放行条件|回退方式|
|---|---|---|
|M0 固化基线|核对未跟踪文件，干净检出能构建。保存前后端镜像摘要、配置版本、数据库备份和恢复演练记录，建立契约样本。|继续运行当前版本。|
|M1 独立 Web|前端拆分与搬迁分开提交，新增独立 Web 镜像。先代理现有 API，浏览器用例通过后移除后端静态资源。|将入口切回原一体镜像，或回退 Web 镜像。|
|M2 Rust 对齐|可与 M1 并行。补全五个入口的行为测试、迁移任务和纯 Rust 转换。只在副本写入，禁止两套 worker 同时写生产。|关闭候选任务，保留原写入方。|
|M3 切换|先发布兼容数据库变更，再切 API。暂停旧任务并确认在途写入结束，按采集、测活、出口、属性依次启动新任务，每步核对状态、记录数和抽样结果。|接口异常先退 API。写入异常先停新任务、核对切换后批次，再恢复原写入方。数据损坏时先在副本恢复备份并核对增量，避免覆盖新数据。|
|M4 收尾|至少完成一轮全流程、重启、独立升级和回退演练。更新默认 Dockerfile、Compose、npm 脚本、发布归档、README 与运维说明，移除旧自有实现。|保留已验证的兼容镜像与部署清单至约定回滚期结束。|

## 6. 验收清单

以下为后续执行项；已勾选项仅表示对应验证在本机完成，未勾选项及已勾选项中的跳过/未覆盖部分见第 7 节。

- [x] 迁移前在根目录运行 `npm ci`、`npm run build`，在 `backend-rust/` 运行 `cargo build --locked --release --bins` 和 `cargo test --locked --lib`。按 `backend-rust/README.md` 准备转换器和内核后另跑 ignored 用例，记录跳过项。**本机记录：`npm run build` 通过；`cargo test --locked --lib` 55 passed / 4 ignored；ignored 用例本轮未重跑。**
- [ ] CI 分开执行前端构建、Rust 测试与镜像构建，用临时 PostgreSQL 跑空库和升级库契约。单独修改前端时能只发布 Web，单独修改后端时能只发布 Rust 镜像。**进展：`.github/workflows/release.yml` 已按此改写（含临时 PG 空库 schema 校验与前后端镜像冒烟），尚未在 GitHub runner 实际运行；升级库契约仍未覆盖。**
- [ ] 以真实 Rust API 补充 Playwright 联调，覆盖 `tests/` 中登录、结果、复制、服务、属性和表格场景，增加设置保存清空、慢请求切换筛选、隐藏标签页及直接刷新。模拟响应测试单独统计。**进展：2026-12-24 本机全量套件 37 条：35 passed / 1 failed / 1 skipped，失败项为需要真实后端的匿名越权用例（本机 3001 无 API，经 Vite 代理返回 502）；新增 `tests/explorer-query.spec.ts` 3 条通过；真实 Rust API 联调未做。**
- [ ] 检查最终镜像和实际进程。五个自有入口均为 Rust，无 PHP、旧 Go worker、Node 转换调用或前端静态文件依赖。外部内核单列版本与来源。**进展：Rust 镜像已移除前端产物与 `PUBLIC_DIR`；Node 转换器按计划保留至 M2，镜像级检查待部署机执行。**
- [ ] 对照同批次节点身份、连通性、出口与属性关联，确认无重复写入。保存容量测试、切换和恢复结果后再关闭迁移任务。

## 7. 实施记录（2026-12-24）

### 已完成（M0 + M1）

| 提交 | 内容 |
| --- | --- |
| `9f3506e` | M0 基线固化：`.gitignore` 忽略 `.deploy/` 与临时归档/结果文件，纳入 `backend-rust`、`deploy`、`frontend` 原路径源码与页面（`git ls-files backend-rust` 由 0 变 40） |
| `c464592` | M1 前端拆分：`use-results-query.ts`（URL 同步）、`use-results.ts`（请求/轮询/取消/校验）、`filters-panel.tsx`、`results-table.tsx`、`node-detail.tsx`、`site-header.tsx`、`Explorer.tsx`、`lib/theme.ts`、`lib/results-query.ts`；`App.tsx` 缩为 35 行（AuthGate + 路由 + Toaster） |
| `c3d7108` | M1 目录搬迁：`src/`、`public/`、`index.html`、Vite/TS 配置、前端 npm 清单与锁文件移入 `frontend/`；根 `package.json` 改为跨服务脚本（`dev`、`build`、`preview`、`test:e2e`、`test:rust` 等）；Playwright 启动命令与测试导入路径同步 |
| `f5eb615` | M1 独立 Web 与 API 去静态化：新增 `deploy/web/default.conf`、`deploy/web/Dockerfile`；`Dockerfile.rust` 移除前端 stage、`/app/public` 与 `PUBLIC_DIR`；`compose.rust.yaml`、`compose.2c2g.yaml` 新增 `node-explorer-web`、移除 API 宿主端口与 PostgreSQL 宿主端口映射；`backend-rust/src/api/mod.rs` 删除页面路由与静态处理，非 `/api` 路径返回纯文本 404；`.github/workflows/release.yml` 与 `.github/scripts/publish_manifest.sh` 拆分前后端测试、镜像构建、冒烟与发布 |

契约样本：`docs/contract-samples.md`（健康检查、会话、服务状态、结果与复制链接、Qilan 设置、开放接口、下载入口与兜底，含已知差异记录）。

### 验证结果

- 前端：`npm --prefix frontend run build` 通过；Playwright 全量套件（8 个文件 37 条，Chrome 可执行文件经 `PLAYWRIGHT_CHROMIUM_EXECUTABLE` 指定）35 passed / 1 failed / 1 skipped。失败项 `tests/auth.spec.ts` 匿名访问受保护接口期望 401、实得 502，因本机 3001 端口没有运行中的 API（Vite 代理连接失败），需要有真实后端后再跑；跳过项为另一条需要真实后端的用例。
- 新增 `tests/explorer-query.spec.ts` 3 条均通过：筛选/排序/页大小刷新后保留；列偏好 `node-columns` 跨刷新保留；慢响应与快速切换筛选时旧响应不覆盖新结果。
- Rust：`cargo test --locked --lib` 55 passed / 4 ignored（单元测试含路由兜底、登录、会话、结果分页、开放接口验签、Qilan 设置归一、静态移除后的 404 行为等）。
- 配置：`release.yml`、`compose.rust.yaml`、`compose.2c2g.yaml` 通过 YAML 解析校验；`publish_manifest.sh` 未在本地执行（本机无 bash/docker）。
- Web 路由：`deploy/web/default.conf` 通过 CI 冒烟的模拟上游脚本覆盖设计，但本机无 docker，未实际启动 nginx 验证。

### 未执行 / 跳过项

- `kernel_batch`（需真实 Xray/Mihomo 二进制）、真实外网代理节点探测、存量库升级/回退演练、2C2G 容量压测：本机与普通 CI 均未执行。
- 本地无 PostgreSQL 与 Docker：真实 Rust API 的 HTTP 冒烟、镜像构建与容器健康检查只在 CI 工作流中定义，尚未实际跑过。
- `cargo test --locked --lib -- --ignored`（依赖 Node 转换器的 4 条用例）与转换器 `npm test`：本轮未重跑，已写入 CI。
- 旧 PHP 接口与 Rust API 的逐字段实测对拍：未做；差异以代码核对记录在 `docs/contract-samples.md` 第 8 节。
- 浏览器真实 API 联调、设置保存/清空、隐藏标签页、直接刷新等真实后端场景：仍只有模拟响应用例。

### 下一步

1. 在部署机或 GitHub Actions 首次运行新发布流程，确认备份/恢复演练记录、镜像摘要与空库 schema 校验结果。
2. M2：补五个入口的行为测试、迁移版本清单与单次迁移任务；按第 4 节先做转换器离线对拍，再在隔离库双跑新旧转换，确认节点身份零漂移后切换为进程内 Rust 转换并移除 Node 子进程。**M2.1 已完成（2026-12-24）：契约冻结见 `docs/converter-contract.md`，固定样本在 `backend-rust/tests/fixtures/converter/`，`npm --prefix services/node-source-converter test` 12 项通过（含新增契约测试 3 项）；M2.2 已完成（2026-12-24）：原生模块 `backend-rust/src/ingestion/native/` 实现批量转换、链接生成与冻结契约测试，`cargo test --locked --lib` 57 passed / 4 ignored，Node 契约测试 12 passed，生产路径仍保留 Node 桥至 M2.3 对拍通过。M2.3 离线差分已完成（2026-12-24）：新增 `diff-input.json`/`diff-expected.json` 187 组差分样本、`diff.mjs` 快照工具与 `convert_batch` 离线适配示例，修复数值词法、协议默认值、严格性/往返校验及 SS/VMess/VLESS/Trojan/Hysteria/TUIC/WireGuard 等差异，`cargo test --locked --lib` 58 passed / 4 ignored，Node 测试 13 passed，186 组在线探针零差异；隔离库双跑（非本机能力）与 M2.4 待部署机/CI 执行。**
3. M3/M4：按第 5 节顺序切换、全流程与回退演练，更新默认 Dockerfile/Compose/npm 脚本，移除旧自有实现；`deploy/update.sh` 目前只匹配 `ghcr.io/cytusc/node_list:`，尚未纳入 `node_list-web` 自动更新，需在 M4 前补齐。
