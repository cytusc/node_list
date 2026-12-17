# Node Explorer Rust 后端

四个入口：api（HTTP 和静态资源）、node-source（采集）、node-liveness（测活和出口）、node-attributes（属性）。环境变量全部使用项目根目录 .env；应用启动不执行物理清理。配置、运行和首次迁移见仓库根 README 和 docs/rust-migration-implementation.md。

## 本地验证

在 Windows 使用 Rust MSVC 和 Visual Studio Build Tools。在 Linux/容器使用 Rust stable。Cargo 锁定依赖；目标代码按单一 Rust 后端构建。

```bash
cargo build --locked --release --bins
cargo test --locked --all-targets
# 需要先在仓库根运行 npm --prefix services/node-source-converter ci --ignore-scripts
cargo test --locked --lib -- --ignored
XRAY_BIN=/path/to/xray MIHOMO_BIN=/path/to/mihomo cargo test --locked --test kernel_batch -- --ignored
```

NODE_EXPLORER_TEST_PG 仅允许回环专用测试库，集成测试使用临时 Schema 和合成节点，验证旧视图升级、来源休眠恢复、批量写入、鉴权和真实 HTTP 响应。内核集成验证仅建立本机代理到本机目标，不访问外网或真实订阅。
