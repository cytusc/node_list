# Qilan 自动登录与 Session 续期

Qilan 的 `/admin/login` 强制启用 Cloudflare Turnstile（`/api/auth/providers` 返回 `turnstile.login_required=true`）。无头 Chromium 或机房 IP 会被 Turnstile 以 `600010` 拒绝，因此不能用纯 HTTP 或服务器侧无头浏览器完成自动登录。

当前实现采用“本地真实 Chrome 登录 + node_list 设置接口回写”的方式：

- 登录脚本：`deploy/qilan-session-refresh.ps1`
- 运行位置：已登录的 Windows 桌面（本机 Chrome、真实桌面指纹和住宅网络可通过 Turnstile）
- 凭据位置：`%LOCALAPPDATA%\NodeListQilan\config.json`，仅当前 Windows 用户可读写，**不进入版本库**
- 状态与日志：同目录下的 `state.json`、`refresh.log` 和 `chrome-profile/`
- 登录成功后，脚本通过 `POST /api/settings/qilan` 把 Qilan 的 `session` Cookie 写入 `node_explorer_settings` 的 `qilan.session`；`source-ingest` 下一轮拉取会优先读取该设置，无需重启服务

## 工作方式

1. Startup 目录中的 `NodeListQilanRefresh.vbs` 在用户登录时以隐藏窗口启动循环脚本。
2. 每 4 小时运行一次 `qilan-session-refresh.ps1`：
   - 本地缓存 Session 距离过期超过 6 小时时，先用 `/api/nodes?page=1&limit=1` 验证 `link` 是否仍可用；有效则直接复用并推送；
   - 缓存即将过期或已被 Qilan 拒绝时，启动放在屏幕外的真实 Chrome，打开 `https://www.qilan.de/admin/login`，提交账号并等待 Turnstile 自动签发令牌，登录成功后通过 Chrome DevTools Protocol 读取 `session` Cookie；
   - 保存本地状态（权限收紧到当前用户），并调用 node_list 管理接口更新 `qilan.session`。
3. Qilan 的 `session` Cookie 有效期约为 24 小时；本地循环在桌面登录期间每 4 小时检查一次，过期前会自动重新登录。

## 本地配置文件

`%LOCALAPPDATA%\NodeListQilan\config.json` 示例（不要把真实值写入仓库）：

```json
{
  "apiBaseUrl": "http://192.3.110.240:49327",
  "apiUsername": "admin",
  "apiPassword": "<node_list admin password>",
  "qilanBaseUrl": "https://www.qilan.de",
  "qilanUsername": "<qilan username>",
  "qilanPassword": "<qilan password>",
  "chromePath": "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe"
}
```

## 手动执行与验证

```powershell
# 走缓存校验 + 推送
pwsh -NoProfile -File deploy/qilan-session-refresh.ps1

# 强制重新登录并推送
pwsh -NoProfile -File deploy/qilan-session-refresh.ps1 -ForceLogin

# 只验证登录不推送
pwsh -NoProfile -File deploy/qilan-session-refresh.ps1 -SkipPush
```

推送成功后，`node_list-source-ingest-1` 日志中不再出现 `Qilan session rejected`；`node_explorer_node_registry` 中 `node->>'subTag' = 'qilan'` 的节点数会恢复正常。

## 已知限制

- 自动刷新依赖这台 Windows 桌面处于登录状态（Chrome 需要正常桌面环境，不可改为 `--headless`）。
- 长期无人登录本机或本机长期关机时，超过 24 小时的 Qilan Session 会过期；重新登录桌面后循环脚本会立即补刷。
- 若 Qilan 调整 Turnstile 策略或登录页面结构，需要同步更新脚本中的页面选择器与等待逻辑。