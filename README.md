# Node Explorer

收集订阅和公开节点，通过代理观察当前出口，再按唯一 IP 补查归属地、网络性质（如家宽/机房）、原生/广播证据和纯净度。上游声明和实际观测分开；未确认或冲突不猜测。

## 默认运行拓扑

| 服务 | 内容 |
| --- | --- |
| node-source | 指纹去重；相同来源内容不重新转换或写库；维护各来源当前引用 |
| node-liveness | 一批节点只启动相应 Xray/Mihomo；走同一个代理做测活及到期出口回显，批量写库 |
| node-attributes | 对已验证的当前出口按 IP 抢占；分类、归属、风险各自记录时间、证据和冲突；失败有退避 |
| api | Axum 提供既有 HTTP/开放签名接口，也提供 React 构建后的静态页面 |

Xray、Mihomo 和可选的 subs-check 保持为外部项目。锁定版本的 Sub-Store 仅在来源变化后通过短命 Node 进程读取/转换协议，没有常驻的自有 Node 服务。不再构建或运行 Go 和 PHP/Webman。

## 本地开发

- PostgreSQL 16+，Cargo stable，Node.js 22.14+（界面构建和 Sub-Store 转换器），必要时本机安装 Xray/Mihomo。
- 复制 .env.example 到 .env，填独立测试库和登录配置，不把真实凭据提交到 Git。
- npm ci；npm --prefix services/node-source-converter ci --ignore-scripts；npm run build。
- npm run start 启动 API。API 默认读 public，服务本地构建产物可设 PUBLIC_DIR=dist；开发期使用 npm run dev。
- npm run dev:source、npm run dev:liveness、npm run dev:attributes 分别按需启动。测试或本地开发不需要访问远程来源时设 SOURCE_PROVIDERS=none。
- 登录哈希通过 api --hash-password 从标准输入生成，密码 12 至 72 字节。可用绝对路径指定 XRAY_BIN、MIHOMO_BIN。

## 测试和发布

- npm test 运行 Rust 测试。提供 NODE_EXPLORER_TEST_PG（本机、专用测试库）才运行数据库和真实 API 集成验证。npm run test:e2e 运行前端测试。
- docker compose pull / docker compose up -d 使用标准 compose.yaml。现有 Go/Webman 环境不要直接升级；先阅读 [升级与回滚](docs/rust-migration-implementation.md)。
- 原历史 SQL 仍保留在 deploy/sql，用于版本考证及回滚。028 物理清理不随启动、CI 或普通升级执行；备份验收后再单独批准。

[运行拓扑与数据边界](MODULAR_SERVICES.md) · [2C2G 资源与可观测性](docs/rust-migration-low-spec.md) · [删减字段和数据](docs/database-write-audit.md)
