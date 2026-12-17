# Glisse 前端本地验收

新 React 工作台由 Rust API 提供静态资源；浏览器不调用 GitHub、外部图片或独立的 Node 服务。

| 路径 | 验收内容 |
| --- | --- |
| /login | 登录、CSRF、会话失效和退出 |
| / | 搜索、筛选、排序、分页、当前验证出口、属性/证据、复制原链接 |
| /services?view=sources | 当前可用节点的来源分布及采集心跳，点击来源进入对应筛选 |
| /services | 进程心跳、队列与失败分类、可见性状态 |
| /settings | Qilan 来源凭据状态、保存、确认清除，保存后不回显原始凭据 |

普通来源由服务端配置，不提供手工导入。运行视图展示真实的服务级指标，不模拟逐条任务、历史或重试功能。未验证/冲突不推断，IPv6 未评分也不等于节点不可用。

## 构建与界面测试

在仓库根目录执行：

```sh
npm ci
npm run typecheck
npm run build
npm run test:e2e
```

本机可通过 `PLAYWRIGHT_CHROMIUM_EXECUTABLE` 选择已安装的 Chromium/Chrome。以上默认运行合成响应的界面测试；真实服务测试需准备专用的本地 PostgreSQL：

1. 按 README 的本地启动方式，指向独立 PostgreSQL 数据库 `node_glisse_isolated`；使用测试登录账号、不同于任何真实账号的临时密码，以及独立的 Qilan 测试文件/设置。仅启动 Rust API，使用 `PUBLIC_DIR=dist`。在本地仅用普通 HTTP 时显式设 `AUTH_COOKIE_SECURE=false`。不要启动来源、测活或属性写入进程。
2. 启动后，将 `tests/frontend-fixture.sql` 通过 psql 导入该空库。脚本检查名称和环回地址，只插入保留测试地址、合成节点及虚拟心跳，每个空库执行一次。
3. 设置环境变量 `NODE_EXPLORER_UI_REAL_URL=http://127.0.0.1:<监听端口>`、`NODE_EXPLORER_UI_TEST_READY=isolated-glisse`、`NODE_EXPLORER_TEST_UI_USER` 和 `NODE_EXPLORER_TEST_UI_PASSWORD`，再执行 `npm run test:e2e`。真实测试会测试保存和清除虚拟 Qilan 凭据；不要指向生产或共用数据库。
4. 设置 `NODE_EXPLORER_PREVIEW_DIR` 为临时输出目录，执行 `node tests/capture-preview.mjs` 生成桌面、手机、登录、详情和运行视图，以及不包含会话资料的本地浏览器观察数据。代码不将身份信息写入预览目录。
