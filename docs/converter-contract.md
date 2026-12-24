# 节点转换器契约冻结（M2.1）

更新：2026-12-24。状态：M2.1 完成，M2.2 完成，M2.3 离线差分完成；隔离库双跑待部署机/CI。本文冻结 `services/node-source-converter/converter.mjs`（旧 Node 参考实现）对 Rust 侧暴露的输入输出契约、身份算法、拒绝原因与全部非直观行为；M2.2 的 Rust 实现与 M2.3 的新旧对拍以本文和 `backend-rust/tests/fixtures/converter/` 下的样本为准。

参考实现与外部边界：

- 入口：`services/node-source-converter/converter.mjs`（项目自有适配代码）。
- 上游发布件：`services/node-source-converter/vendor/proxy-utils.esm.mjs`，Sub-Store 2.44.2，AGPL-3.0，原文件未修改，SHA-256 `ed870a8728056663acee57629472261a83d0277ba7ff3b8ec8b8f0fe98d52847`（`converter.mjs` 启动时校验完整性和 `vendor/NOTICE` 记录）。只调用 `parse` / `produce`，不启用 Sub-Store 的远端脚本、处理器或常驻应用。
- Node 侧依赖：`canonicalize@2.1.0`、`yaml@2.8.1`、`dotenv@16.4.7`（`package-lock.json` 锁定；dotenv 仅被上游包引用）。Node >= 22.14.0。
- 版本标识：`VERSION = "strict-v2/sub-store-2.44.2"`。**禁止修改该字符串或指纹材料**；任何改动都会让全部历史节点重新登记。注意旧 Go 实现（`backend/internal/ingestion/converter.go`）写的是 `strict-v1/...`，Rust 与当前 Node 参考实现均为 `strict-v2/...`，Go 仅作历史参照。

## 1. 进程调用契约（Rust → converter）

`backend-rust/src/ingestion/convert.rs` 的 `Converter` 以短生命周期子进程调用参考实现：

| 项 | 契约 |
| --- | --- |
| 命令 | `<SOURCE_NODE_BIN|node> --max-old-space-size=<SOURCE_NODE_HEAP_MB> <脚本绝对路径>`；堆大小默认 128，范围 64–512 |
| 工作目录 | 每次调用新建临时目录，退出即清理（`SUB_STORE_DATA_BASE_PATH` 也指向该临时目录） |
| 环境 | `env_clear()` 后仅传 `PATH`（Linux 为 `/usr/local/bin:/usr/bin:/bin`；Windows 继承调用方 PATH）、`HOME=<临时目录>`、`LANG=C.UTF-8`、Windows 另传 `SystemRoot` |
| 输入 | stdin 为单个 JSON 请求，UTF-8；进程侧上限 32 MiB（`MAX_BYTES`，Rust 也校验 32 MiB） |
| 输出 | stdout 为单个 JSON 响应，上限 64 MiB；成功退出码 0，stderr 为空（启动时静默了上游 `console.*`） |
| 失败 | 任意异常：stdout 为空，stderr 固定 `conversion-failed\n`，退出码 1；不回显输入、URI 或凭据 |
| 超时/并发 | Rust 侧信号量串行（1 个转换进程），队列等待与执行各 45 秒超时；超时或非零退出转成 Rust 错误 |
| 响应校验 | `version` 必须等于 `strict-v2/sub-store-2.44.2`；`0 <= total <= 50000`；`nodes.len() + rejected.len() == total`，否则 Rust 报 `invalid converter response` |

### 请求形态

两种二选一，取值规则是 `request.items ?? itemsFromText(request.text)`（`items` 为 `null`/缺省才走 `text`）：

1. `{"items": [ {"name"?: string, "rawLink"?: string, "rawConfig"?: object}, ... ]}`
   - 非数组或长度 > 20000 → 进程级 `input-limit`。
   - `rawConfig` 必须是对象且至少有 1 个键才会被使用，否则视为未提供。
   - `name` 是唯一会保留到输出 `name` 的来源（见 §3）。
2. `{"text": string}`（订阅原文）
   - 非字符串或 UTF-8 字节数 > 32 MiB → 进程级 `input-limit`。
   - 解析顺序（`itemsFromText`）：
     1. 先尝试 `yaml.parseDocument(text)`（`yaml@2.8.1`，`maxAliasCount: 20`）；解析无错且结果含数组 `proxies` → 每个元素成为 `{rawConfig}`，不计算行号。
     2. 否则按行切分 `/\r?\n/`，每行 `trim()`，丢弃空行和 `#` 开头注释行。
     3. 若只剩 1 行且不含 `://`：把整段 `text.trim()` 按 Node `Buffer.from(..., 'base64')` 解码为 UTF-8，要求解码文本含 `://`（否则 `invalid`），再按行切分并保留 `line.trim()` 非空的行，每行一个 `{rawLink}`。
     4. 其余情况每行一个 `{rawLink}`。
   - 合法 YAML 但不是 `proxies:` 映射（如普通标量/列表）会走第 2 步按行处理，通常全部落到 `rawLink` 后逐项 `invalid`。

### 分块与合并（Rust 侧，M2.2 需保持同样语义）

- 分块大小：`SOURCE_CONVERT_CHUNK_SIZE`，默认 5000，夹取到 1–20000。
- `items` 超过块大小按数组 `chunks` 切分；`text` 为大 `proxies:` YAML 时按代理结构切出带 `proxies:` 头的子文档；否则按 URI 行切分；单行 Base64 先解码再按行切分。不超过块大小时整批一次调用。
- 每块独立起进程。合并时按累计 `total` 重排每块的 `index`（`index += offset`），其余字段原样保留；总条数上限 50000。
- 分块必须不改变结果：同一项无论落在哪一块，`fingerprint` / `canonical` / `config` / 链接完全一致；`contract-input.json` 的 `cross_chunk_duplicates`（`chunkSize: 2`）会在快照测试中同时校验整批与分块合并结果相等。

## 2. 输出契约（JSON 线上格式）

```json
{
  "version": "strict-v2/sub-store-2.44.2",
  "nodes": [
    {
      "index": 0,
      "fingerprint": "<64 位小写十六进制>",
      "canonical": "{\"config\":{...}}",
      "config": { "...规范化并剥离默认值后的配置..." },
      "name": "",
      "rawLink": "原始链接或空字符串",
      "generatedLink": "生成链接或空字符串",
      "originalEvidence": "输入中的原始 rawLink（可能为空字符串）",
      "linkStatus": "original | generated_verified",
      "conflict": false
    }
  ],
  "rejected": [{ "index": 1, "code": "invalid" }],
  "total": 2
}
```

约定：

- `nodes` 与 `rejected` 分别按 `index` 升序（即原输入顺序）；`index` 为 0 起始原位下标，分块合并后为全局下标。
- 每个输入项要么进入 `nodes` 要么进入 `rejected`，`total` 等于输入项总数。
- `config` 是规范化后并经 `stripDefaults` 的对象（不是原始 `rawConfig`）；`canonical` 是对 `{"config": stripDefaults(clean(config))}` 做 RFC 8785 风格确定性序列化后的字符串（键按 UTF-16 码元/字节序升序、无多余空白）。JS 对象中值为 `undefined` 的字段在 JSON 序列化时被丢弃，Rust 只观察到丢弃后的形态（例如 Sub-Store `produce` 写入的 `undefined` 占位不出现在 JSON 中）。
- `linkStatus`：`original` 表示 `rawLink` 非空且直接沿用原始链接，`generatedLink` 为空；`generated_verified` 表示 `rawLink` 为空、使用通过往返校验的 `generatedLink`。不存在其他取值。
- `conflict`：`Boolean(original && (!uriParsed || conflict))`，即同时给了原始链接但无法解析，或解析后与 `rawConfig` 规范化结果不一致（见 §4 的已知行为）。
- Rust 当前 `Converted` 结构只反序列化 `index/fingerprint/canonical/config/name/rawLink/generatedLink`，`originalEvidence/linkStatus/conflict` 在 Rust 侧被忽略（但仍在契约输出中，M2.2 实现必须输出）。持久化时 `repo.rs` 只把 `config` 写入 `rawConfig`、把非空 `rawLink` 写入 `rawLink`。

## 3. 身份算法（strict-v2）

```text
clean(config):
  删除顶层 name、sub_tag
  若 type == "socks5"：删除值为 "" 的 username、password
stripDefaults(config):
  克隆后：
  删除所有以 "_" 开头的顶层键
  删除 packet-encoding 若其值为 "" 或 "xudp"
  删除 skip-cert-verify 若其为 false
  删除 udp 若其为 true
canonical = canonicalize({ "config": stripDefaults(clean(config)) })   // canonicalize@2.1.0
fingerprint = hex(SHA-256(UTF8(VERSION) + 0x00 + UTF8(canonical)))
```

固定校验向量（来自快照 `vless_uri_spellings` 第 4 项 / `yaml_and_json_subscriptions` VLESS 项）：

```text
config      = {"type":"vless","server":"example.com","port":443,"uuid":"11111111-1111-4111-8111-111111111111","tls":true,"network":"ws","ws-opts":{"path":"/x"},"servername":"example.com"}
canonical   = {"config":{"network":"ws","port":443,"server":"example.com","servername":"example.com","tls":true,"type":"vless","uuid":"11111111-1111-4111-8111-111111111111","ws-opts":{"path":"/x"}}}
fingerprint = 5bef88e0b55f6244fa43a5f86495004f54705042eda66e2a8f93a0ec0bf335bb
```

指纹只含规范化后的传输配置：URI 片段（`#name`）与非传输查询参数（如 `unknown=a`）不参与身份；同一出站的 URI 与 Clash YAML 两种来源收敛到同一指纹；`name` / `sub_tag` 不影响身份；`udp:true`、`packet-encoding:""`/`"xudp"`、`skip-cert-verify:false` 被剥离，因此 URI 导入产生的 Sub-Store 默认值与 YAML 导入收敛；SOCKS5 空用户名/密码与缺省等价。认证、TLS、传输与未知但可保留字段（例如 VLESS `alpn`）进入身份。

## 4. 单项处理流程与行为细节

以下步骤严格对应 `converter.mjs` 的 `convert(item)`，M2.2 需逐条复现：

1. `original = typeof item.rawLink === 'string' ? item.rawLink : ''`；`config = rawConfig 非空对象时 clone，否则 null`。
2. 若 `original` 非空：尝试 `uriParsed = one(original)`；失败时若 `config` 为空则抛出 `invalid`（原始错误码被吞掉）。
3. 若 `config` 存在：
   - `safeFields(config)`：递归检查所有对象键，任意键以 `_` 开头 → `unsupported`。
   - `raw = clone(config)`；`parsed = one(JSON.stringify({proxies:[config]}))`（经 Sub-Store `parse` 解析 YAML 文本）。
   - `normalised = mihomo(parsed)`（`produce([clone(proxy)], 'mihomo', 'internal')` 后 `clean`）。
   - 严格性检查：对 `clean(raw)` 的每个顶层键，`canonicalize(raw[key])` 必须等于 `canonicalize(normalised[key] ?? null)`，否则 `unrepresentable`。这保证 Sub-Store 会丢弃或改写的字段（如 HTTP 的 `sni`、未知扩展、字符串端口被转成数字）不能借规范化悄悄洗白。
   - `config = stripDefaults(normalised)`。
   - 若同时存在可解析的 `uriParsed`：`back = mihomo(uriParsed)`；`conflict = canonicalize(mihomo(parsed)) !== canonicalize(back)` 或 `clean(config)` 任一键的值与 `back[key] ?? null` 不等。
4. 否则若 `uriParsed` 存在：`parsed = uriParsed`；`config = stripDefaults(mihomo(parsed))`。
5. 两者都没有 → `incomplete`。
6. 若 `parsed._ca` 存在 → `unsupported`。
7. `endpoint(config)` 校验：
   - `config` 必须是非数组对象；`server` 为字符串、`trim()` 非空且不含空白或控制字符（`[\s\x00-\x1f]`）；`port` 经 `Number()` 后须为 1–65535 的整数；`ssh` 必须有 `username` 且 `password` 或 `private-key` 至少一个非空字符串。
   - 类型白名单：`http`、`socks5`、`ss`、`vmess`、`vless`、`trojan`、`hysteria`、`hysteria2`、`tuic`、`anytls`、`wireguard`、`ssh`、`snell`；其他类型 → `unsupported`。
   - 必填字符串字段：`ss`: `cipher`,`password`；`vmess`/`vless`: `uuid`；`trojan`: `password`；`hysteria2`: `password`；`tuic`: `uuid`,`password`；`anytls`: `password`；`snell`: `psk`；`wireguard`: `private-key`,`public-key`。任意缺失或非字符串/空 → `incomplete`。
8. `material = { config: stripDefaults(clean(config)) }` → `canonical` / `fingerprint`。
9. 链接决策：若 `!original || !uriParsed || conflict` → `generatedLink = generated(config, parsed)`，`rawLink = ''`；否则 `rawLink = original`，`generatedLink = ''`。
10. 返回 `name = item.name || config.name || ''`、`originalEvidence = original`、`linkStatus = rawLink ? 'original' : 'generated_verified'`、`conflict = Boolean(original && (!uriParsed || conflict))`。

辅助函数：

- `one(text)`：`http://` 或 `https://` 开头时手工构造代理：不允许任何 query，pathname 只能是空或 `/`，其余情况抛 `unsupported`；端口缺省 http 80 / https 443；https 设 `tls:true`；用户名/密码做 `decodeURIComponent`；主机去除 IPv6 方括号。**注意**：`convert` 在 `original` 路径捕获了 `one()` 的任何异常并转成 `invalid`；但 `generated()` 中重新 `one(生成的链接)` 时不吞错误。其他协议交给 Sub-Store `parse(text)`，要求返回数组且长度恰为 1，否则 `invalid`。
- `mihomo(proxy)`：`produce([clone(proxy)], 'mihomo', 'internal')`，要求输出数组长度 1，再 `clean(output[0])`。
- `basicHTTP(config)`：仅用于 `type === 'http'` 的生成链接。对 `stripDefaults(clean(config))` 的键检查必须全部属于 `type/server/port/username/password/tls`，且 `tls` 存在时须为布尔，否则 `unrepresentable`；用 `new URL` 拼接，用户名/密码缺省为空字符串，hash 取 `config.name`（实际已被 `clean` 剥离，生成链接无 fragment），随后重新解析校验 host/port/username/password 一致，否则 `unrepresentable`。输出形如 `http://192.0.2.1:8080/`、`http://:a@192.0.2.1:8080/`、`http://a@192.0.2.1:8080/`、`https://a%40b:p%3A%2F%23%3F@[2001:db8::1]:8080/`、`https://198.51.100.7/`（默认端口省略为无端口且保留尾 `/`）。
- `generated(config, parsed)`：`http` 走 `basicHTTP`；其他类型走 `produce([clone(parsed)], 'URI')`，要求返回字符串 `trim()` 后非空、不含 `\r`/`\n`；把生成的 URI 经 `one()` 重新解析，对其 `mihomo(roundtripConfig(...))` 与原 `parsed` 的 `mihomo(roundtripConfig(...))` 做 `stripDefaults` 后 canonical 比较；再对原始 `clean(config)` 的每个键与重解析后的 `mihomo(back)[key] ?? null` 做 canonical 比较，任一不一致 → `unrepresentable`。

### 拒绝原因

`convertBatch` 仅输出四种 `code`（其它异常统一归 `invalid`）：

| code | 触发场景（合成样本验证） |
| --- | --- |
| `invalid` | 无法解析的 URI（`invalid`、`not-a-link`）；未知协议类型（Sub-Store `parse` 先抛错）；HTTP URL 带 query 或路径（`one()` 抛 `unsupported`，但在 `original` 路径被吞为 `invalid`）；YAML/JSON 文本结构错误 |
| `incomplete` | `rawConfig` 缺少必填字段（如 VLESS 缺 `uuid`）；端口缺失/非整数/越界；SSH 缺凭据；既无 `rawConfig` 又无可解析 `rawLink` |
| `unsupported` | `rawConfig` 任意层级出现 `_` 前缀键（如 `_ca`、`_h2`、嵌套 `_hidden`）；`parsed._ca`；白名单外协议类型（当 Sub-Store `produce` 未先抛错时） |
| `unrepresentable` | 原始配置字段在规范化后被丢弃或改写：HTTP 的 `sni`、`skip-cert-verify:true`、未知扩展字段、字符串端口被转成数字；`rawConfig` 中未知扩展与原始 URI 并存；生成的链接往返校验失败 |

进程级错误（不是逐项 `code`）：`input-limit`（items > 20000、输入 > 32 MiB、输出 > 64 MiB）、非法 JSON、`text` 非字符串等，统一表现为 stderr `conversion-failed` + 退出码 1。

## 5. 冻结的非直观行为（M2.2 必须一致，M2.3 对拍复核）

1. **同时提供 `rawConfig` 与 `rawLink` 一律 `conflict = true`**：当前实现下，只要两者同时存在（包括 `http://192.0.2.1:8080` 这种语义相同、甚至仅片段不同的链接；实测 HTTP、VLESS、SOCKS5 均如此），`mihomo(parsed)` 与 `mihomo(uriParsed)` 的规范化结果不等价，导致 `conflict = true`：`rawLink` 被清空、`originalEvidence` 保留原链接、`generatedLink` 生成并校验、`linkStatus = generated_verified`。生产调用方（`source.rs` / `publicproxy.rs` / `repo.rs`）通常只提供单边输入（URI 行或 Clash 配置），不受影响；但在 M2.3 双跑时要把该行为作为基线，任何修复都必须单独记录影响面与迁移方案，不能顺手“修正”。
2. **`name` 只取 `item.name`**：`rawConfig.name` 与 URI `#fragment` 在 `clean()` 时被剥离，最终 `config.name` 不存在，因此输出名称为 `item.name || ""`；`publicproxy.rs` 通过顶层 `name` 显式传入名称。
3. **HTTP URL 带 query/path 归为 `invalid`**：`one()` 明确抛 `unsupported`，但 `convert()` 的 `catch` 在没有 `rawConfig` 时统一 `fail('invalid')`。
4. **`rawConfig` 未知协议先归为 `invalid`**：Sub-Store `parse` 抛错被统一归为 `invalid`，`endpoint()` 的 `unsupported` 只对能通过 `produce` 的非白名单类型生效。
5. **SOCKS5 无认证生成链接带 `Og%3D%3D`**：`socks://Og%3D%3D@192.0.2.1:1080#socks5 192.0.2.1:1080`（Sub-Store `produce('URI')` 输出，`Og%3D%3D` 是 `:` 的 Base64）；再次导入该链接与原始无认证配置指纹一致。
6. **`rawConfig` 顶层字符串端口被拒为 `unrepresentable`**：Sub-Store 规范化为数字端口后与原始字符串不相等，严格性检查拒绝；YAML 文本中的 `proxies` 元素同样被映射为 `{rawConfig}`，`port: "8080"` 也得到 `unrepresentable`（已实测）。
7. **JS `undefined` 字段只存在于内存对象**：线上 JSON 会省略；M2.2 比较应以 JSON 文本结构为准，不做内存对象键比较。
8. **YAML 文本走 `parseDocument` → `proxies`**：不保留行号；多文档/锚点超过 20 个别名会解析失败并回落按行 URI 处理。

## 6. 冻结样本与使用方法

位置：

- 输入：`backend-rust/tests/fixtures/converter/contract-input.json`（16 个 case + 1 条 `constraints`）
- 期望（参考实现线上 JSON）：`backend-rust/tests/fixtures/converter/contract-expected.json`
- 快照/对拍脚本：`services/node-source-converter/contract.mjs`（`--check` 校验，`--write` 仅允许在评审后有意更新）
- 自动测试：`services/node-source-converter/converter.contract.test.mjs`，随 `npm --prefix services/node-source-converter test` 一起运行（当前 12 项测试：原 `converter.test.mjs` 9 项 + 契约 3 项）

Case 覆盖（全部为合成凭据、RFC 5737 文档地址）：

| case | 覆盖点 |
| --- | --- |
| `http_config_variants` | HTTP 配置名称/sub_tag 不影响指纹；认证/TLS 改变指纹；`udp:true` 默认收敛；`sni`/`skip-cert-verify:true`/未知嵌套字段拒绝 |
| `http_ipv6_credentials` | IPv6、用户名密码 URL 编码、HTTPS/HTTP 默认端口省略 |
| `socks5_empty_auth` | SOCKS5 空认证等价、显式认证差异、IPv6 |
| `vless_uri_spellings` | VLESS URI 片段/非传输查询参数收敛；URI 与 Clash YAML 收敛；`originalEvidence` 保留原始字节 |
| `yaml_and_json_subscriptions` | 多节点 Clash YAML（含一个不完整节点被拒）、顺序/索引 |
| `json_subscription_text` | JSON `proxies` 订阅文本 |
| `base64_subscription_text` | Base64 订阅（有效 URI + 非法行 + 有效 URI），索引保留 |
| `protocol_matrix` | ss/trojan/vless(grpc、reality)/hysteria2/tuic/anytls/vmess/http/https 全协议保留原始链接 |
| `ss_plugin_and_unknown_query` | SS 插件参数改变身份；未知非传输查询参数不改变身份 |
| `rejections` | 13 项覆盖 `invalid`/`incomplete`/`unsupported`/`unrepresentable` 与具体触发条件 |
| `conflicts_and_evidence` | `rawConfig`+`rawLink` 冲突与 `originalEvidence`；当前实现全部 `conflict=true`（见 §5.1） |
| `name_precedence` | `item.name` 生效；rawConfig.name 与 URI 片段名被剥离 |
| `http_uri_yaml_convergence` | HTTP URI 与 YAML 配置指纹一致 |
| `normalization_numeric_and_defaults` | 字符串端口拒绝；默认字段剥离；`_` 字段拒绝；VLESS `alpn` 保留与 canonical 键序 |
| `generated_link_roundtrip` | HTTP/HTTPS/SOCKS5 生成链接再次导入，指纹与原始配置一致 |
| `cross_chunk_duplicates` | 5 项、块大小 2：整批与分块合并的 `index` 重排、重复身份一致 |
| `constraints.items_limit` | 20001 项触发 `input-limit`（不落盘巨型输入，由脚本即时构造） |

命令：

```bash
node services/node-source-converter/contract.mjs --check
node services/node-source-converter/contract.mjs --write   # 仅在有意变更契约并完成评审后
npm --prefix services/node-source-converter test
```

## 7. M2.2 / M2.3 接口约束与待办

1. Rust 实现放在 `backend-rust/src/ingestion/`，保持 `Conversion` / `Converted` / `Rejection` 输出形状与 §2 一致（补齐 `originalEvidence`、`linkStatus`、`conflict` 若 Rust 侧需要保留）；保留 `strict-v2/sub-store-2.44.2` 版本常量与指纹公式，不改 `CONVERTER_VERSION`。
2. 必须复现 `canonicalize@2.1.0` 的确定性 JSON 规则（键排序、数字格式、字符串转义、数组顺序）与 Sub-Store 2.44.2 的 `parse` / `produce` 规范化行为；建议先以 `contract-expected.json` 为单元测试夹具，逐 case 对比 `version/nodes/rejected/total` 全字段，再补全协议字段级对拍样本。
3. Rust 侧现有转换器测试（`convert.rs` 中 4 条 `#[ignore]`）只覆盖空批、VLESS URI 与分块索引；M2.2 应新增不依赖 Node 的契约测试读取上述两份 JSON，M2.3 再在隔离库对同批输入双跑并核对节点身份零漂移。
4. 在 M2.3 签名确认前，保留 `converter.mjs`、`vendor/`、`package-lock.json` 作为离线参考；M2.4 再移除 `SOURCE_NODE_BIN` / `SOURCE_CONVERTER` 子进程与镜像中的 Node 复制步骤。
5. 已知未覆盖：真实大规模订阅语料（本轮仅合成样本）、`wireguard`/`snell`/`hysteria` 等非 URI 矩阵协议的具体字段归一、N>20000 分块与 32 MiB 边界的大报文实测、M1 遗留的真实 API 联调（仍记在 `docs/frontend-rust-refactor.md` 验收清单）。

## 8. M2.2 Rust 离线转换

在 `backend-rust/` 执行 `cargo test --locked --lib ingestion::native`。`src/ingestion/native/mod.rs` 提供 `convert_batch(&Value)`，`links.rs` 复用历史链接解码并补充协议默认值和链接生成。测试直接读取冻结的两份 JSON，无需 Node 或数据库。

已核对 16 组样本的完整输出、20,001 条拒绝约束和按 `chunkSize` 分片后还原的索引。另测 SS、Trojan、TUIC 配置生成链接后再次导入的身份一致性。分块对拍在测试中合并完整 JSON，生产桥接仍使用 `convert.rs` 的分块和合并。

当前验收范围仅覆盖上述输入。未支持生成的配置返回 `unrepresentable`，包括 WireGuard、Snell、SSH、Hysteria 和 AnyTLS。M2.3 需扩充协议选项、数值格式及边界报文的差分样本，并在隔离库核对身份和关联关系。生产仍调用旧转换器，进程限时和输入输出字节限制仍由原路径负责。

## 9. M2.3 离线差分对拍（2026-12-24）

新增文件：

- `backend-rust/tests/fixtures/converter/diff-input.json`：187 组 case（186 组单位置输入 + `chunked_mixed` 12 项、块大小 3）。覆盖协议默认值、raw 数值词法（YAML/JSON 浮点与指数端口）、配置生成往返、URI 解析边界、SS 插件、VMess/WireGuard 等协议选项、文本订阅和进程级错误。
- `backend-rust/tests/fixtures/converter/diff-expected.json`：由 `services/node-source-converter/diff.mjs --write` 对旧 Node 参考实现生成；`convertBatch` 抛出的进程级错误固化为 `{"error":"invalid"}`。
- `services/node-source-converter/diff.mjs`、`converter.diff.test.mjs`：Node 侧快照检查与测试入口（已纳入 `npm test`）。
- `backend-rust/examples/convert_batch.rs`：stdin 单 JSON 请求、stdout 单 JSON 响应的离线适配示例，与 Node CLI 协议一致，可用于后续在线差分。
- Rust 测试 `ingestion::native::tests::diff_snapshot`：逐 case 对比快照，并验证 `chunkSize` 分片的索引重排和合并结果。

本轮修复的行为差异（保持 `strict-v2/sub-store-2.44.2` 与指纹规则不变）：

1. **raw 数值与严格性**：JSON/YAML 浮点和指数端口按 JS number 归一（`8080.0`、`8.08e3` → `8080`），字符串端口仍为 `unrepresentable`；补充 `rawConfig` 字段与规范化结果的严格比较及生成链接往返比较。
2. **协议默认值**：按 Sub-Store mihomo 输出补齐 `network:"tcp"`、域名或 VMess/VLESS ws `Host` 派生的 `sni/servername`、`cipher:"auto"`、`alterId:0`、TUIC `version/alpn/congestion-controller/udp-relay-mode` 等；reality 的默认 `client-fingerprint:"chrome"` 仅在规范化配置补齐，不进入 raw 生成链接。
3. **SOCKS**：`socks5://` 解析带 `tls:false`；兼容 `socks5://user@host:port` 与 `socks://` 的宽松 Base64/无认证边界；生成链接的 fragment 保持原样。
4. **SS**：支持 `v2ray-plugin`（含 `obfs`/`mode`、`obfs-host`/`host` 别名）与 `obfs-local`/`simple-obfs` 解析和生成，未知插件为 `invalid`；生成后往返校验插件嵌套字段。
5. **VMess/VLESS/Trojan**：VMess gRPC/ws/http 传输、`tls:false` 丢弃 servername、alpn 逗号数组；VLESS `encryption`、xhttp、`packetEncoding` 仅按原实现影响配置/链接、query 顺序；Trojan `grpc-opts`、`allowInsecure`、alpn、`fp`、缺失 sni 的生成默认 server。
6. **Hysteria/Hysteria2/TUIC/AnyTLS/WireGuard**：Hysteria1 字段映射与 `protocol` 默认；Hysteria2 忽略 alpn/up/down、必填 `tfo`、兼容未加方括号 IPv6；TUIC `reduce_rtt`/`disable_sni` 布尔值与 query 顺序；AnyTLS `fp/sni`；WireGuard URI 解析进入配置校验分支。Hysteria1 配置生成已支持；WireGuard/Snell/SSH/AnyTLS 生成仍返回 `unrepresentable`。

验证命令与结果：

- `cargo test --locked --lib`：58 passed / 4 ignored（冻结契约、`diff_snapshot`、生成链接身份一致性均通过）。
- `npm --prefix services/node-source-converter test`：13 passed（原 12 项 + diff 快照 1 项）。
- `node services/node-source-converter/contract.mjs --check`、`node services/node-source-converter/diff.mjs --check` 均匹配。
- 临时在线差分探针（Node `convertBatch` 直调 vs `convert_batch` 示例二进制）：186 组单请求零差异。

未完成：隔离 PostgreSQL 双跑（比较接受集、拒绝集、指纹与节点测活、出口、IP 属性关联）因本机无 PostgreSQL/Docker，待部署机或 CI 执行；M2.4 移除 Node 路径尚未开始，生产路径仍保留 Node 桥。