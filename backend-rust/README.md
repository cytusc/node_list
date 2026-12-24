# backend-rust

Node Explorer 的 Rust 后端：替代 PHP/webman 接口与四个 Go 服务。数据库 schema、JSON 契约、Xray/Mihomo 内核均沿用原项目。

## 构建

需要 MSVC（Windows）或 `build-base`（Linux），`mimalloc` 会编译 C 代码。

```bash
# Windows：必须先进 VS 环境，否则找不到 link.exe
cmd /c '"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" >nul && cargo build --release --bins'

# Linux / 容器
cargo build --release --bins
```

产物：`target/release/api`、`node-source`、`node-liveness`、`node-exit`、`node-attributes`。

## 测试

```bash
cargo test --lib
cargo test --lib -- --ignored          # 需要 Node 22 与 services/node-source-converter
XRAY_BIN=/path/to/xray MIHOMO_BIN=/path/to/mihomo \
  cargo test --test kernel_batch -- --ignored
```

`kernel_batch` 会在本机拉起真实内核，通过一个本地 HTTP 代理节点访问本地目标服务，验证批配置、进程启动、监听路由与代理客户端。

## 运行

每个 bin 读取仓库根 `.env`（也会向上查找项目根），环境变量优先级更高。

```bash
api
node-source
node-liveness
node-exit
node-attributes
```

健康检查：

```bash
api            # GET /api/health
node-source -health
node-liveness -health
node-exit -health
node-attributes -health
```

`-health` 读取 `node_explorer_service_status`，要求对应服务 `updated_at > now()-30s`、`running=true`、`error=''`；不满足返回 exit 1。

## 关键环境变量

| 变量 | 默认 | 说明 |
| --- | --- | --- |
| `PGHOST/PGPORT/PGDATABASE/PGUSER/PGPASSWORD` | — | PostgreSQL |
| `PGPOOL_MAX` | 8 | 单进程连接上限 |
| `API_HOST/API_PORT` 或 `API_LISTEN` | `127.0.0.1:3001` | API 监听 |
| `PUBLIC_DIR` | `public` | 前端静态目录 |
| `AUTH_USERNAME` / `AUTH_PASSWORD_HASH` | — | 登录账号；hash 兼容 PHP `$2y$` |
| `AUTH_COOKIE_SECURE` | `true` | HTTPS 下保持 true；本地 HTTP 调试设 false |
| `OPEN_API_APP_ID` / `OPEN_API_SECRET` | — | 开放接口；secret ≥32 才启用 |
| `RESULTS_CACHE_MS` | `5000` | facts 快照合并窗口（5s 请求合并） |
| `XRAY_BIN` / `MIHOMO_BIN` | `xray` / `mihomo` | 内核路径 |
| `KERNEL_MEMLIMIT` | `96MiB` | 传给内核的 `GOMEMLIMIT` |
| `LIVENESS_WORKERS` | 32 | 并发探针数 |
| `LIVENESS_BATCH_SIZE` | 200 | 单批节点数（上限 500） |
| `LIVENESS_PORT_BASE` | 21000 | 批监听端口起点 |
| `EXIT_WORKERS` / `EXIT_BATCH_SIZE` | 4 / 100 | 出口探测并发与批大小 |
| `EXIT_RETRY_SECONDS` | 300 | 失败重排间隔 |
| `ATTRIBUTES_WORKERS` | 6 | 属性并发 |
| `SOURCE_PROVIDERS` / `SOURCE_SUBSCRIPTIONS` | 见代码 | 采集源 |
| `SOURCE_CONVERTER` | `services/node-source-converter/converter.mjs` | Node 转换器 |

完整变量见 `compose.rust.yaml`、`backend-rust/.env.example` 与 `docs/rust-migration-implementation.md`。

数据库写入边界与低价值数据清理见 `docs/database-write-audit.md`；历史库清理脚本为 `deploy/sql/024-trim-write-only-data.sql`（不可逆，执行前备份）。

## 目录

```
src/api/         HTTP 契约、鉴权、结果分页、开放接口
src/kernel/      Xray/Mihomo 批配置与进程
src/liveness/    测活调度
src/exitprobe/   出口探测
src/attributes/  IP 属性
src/ingestion/   采集
src/store/       PgPool 与 SQL
db/schema.sql    主库 schema（从 Go 原样复制）
```
