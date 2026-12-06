# NexAgent 文件引用与预览

2026-12-06 定稿并实现（未发布）。用户确认：HTML 原型可以联网加载 CDN；读取范围不限于会话目录。原型见 [nexagent-file-preview-prototype.html](nexagent-file-preview-prototype.html)，用浏览器直接打开即可操作；顶部的「查看端 / 宽度」只是原型开关，不进产品。

## 1. 问题

用户在电脑上用 NexAgent 跑 Claude Code / Codex 时：

- 回复里提到的文件点不开。Markdown 链接在渲染时被去掉了 `href`（`src/personal/static-html.ts` 只保留 http(s) 和附件），行内代码路径只在助手模式下才变成可点的文件块，`path:42` 这类带行号的写法也识别不了。工具行（读取、写入、编辑）里的路径是纯文本。
- 让 Agent 先做的 UI 原型（通常是一个 HTML 文件）渲染不出来。Agent 把文件写在磁盘上，对话里只有路径；现有的 `html-preview` 沙箱只接收消息里内联的 HTML，而且断网，原型里引用的同目录 CSS/JS 和 CDN 都加载不了。
- 读不到会话电脑上的文件。设备端只有 `history_image`（限图片/视频）；`/api/preview` 读的是 Core 自己的目录和助手的 `device.read` 记录。
- 桌面客户端没有「打开文件」「在文件夹中显示」的桥接。

## 2. 交互

| 场景 | 行为 |
| --- | --- |
| 回复里的文件引用 | Markdown 链接、行内代码、正文里带目录和扩展名的路径，都显示为绿色下划线链接，样式不变重、不加图标。支持 `a.ts:42`、`a.ts:42:7`、`a.ts#L42`、`a.ts#L42-L50`、`file://` 和绝对路径。网址仍按网址打开。 |
| 工具行与卡片 | 活动展开后，读取 / 写入 / 编辑 / Codex 补丁里的路径可点；Git 卡片的更改文件同样可点。 |
| 原型卡片 | 一轮里 Agent 写入或修改了 `.html` 文件，这轮最后一条回复的正文下方、复制按钮上方出现卡片（最多 3 张，最新在前）：`</>` 图标、页面 `<title>`、一行 `<meta name="description">`（没有则显示文件名）。点击在右侧打开并直接运行。参照 2026-12-06 用户给的另一款工具截图。 |
| 点击 | 在右侧工作区新开一个文件页签（与侧边聊天、远程终端共用页签栏），同一文件只开一个页签（按解析后的绝对路径去重），每个会话最多 3 个文件页签，再开时关掉最早的。窗口变窄时右侧栏改为浮层；手机上占满宽度，右上角收起或系统返回键回到会话。只写了文件名（`items.ts`）时，按本会话工具调用碰过的完整路径解析。 |
| 代码 / 文本 | 带行号和语法高亮；带行号的引用滚动到该行并标黄。只读。 |
| Markdown | 默认渲染，可切到源码；文档里的相对链接按该文档所在目录解析，继续在页签里打开。 |
| HTML | 默认直接运行，可切到源码；同目录的 CSS、JS、图片和 CDN 资源都能加载。提供重新读取和「放大」：文件页占满整个对话区，页面不重载、状态保留（不用浏览器全屏，避免桌面客户端整窗进入系统全屏）。 |
| 图片 / 视频 | 直接显示。其他二进制文件只显示名称和大小。 |
| 页签顶部 | 文件名、所在目录（项目内显示相对目录），「预览 / 源码」切换（仅 HTML 和 Markdown），重新读取，放大（仅 HTML），「⋯」菜单。底部一行：哪台电脑、修改时间、大小。HTML 页面的页签名和标题行用页面 `<title>`，页签图标为 `</>`，小字为「目录 · 文件名」。 |
| 右侧栏宽度 | 打开文件时右侧默认占内容区 55%（侧边聊天、终端维持原宽度）。宽屏下拖动右侧栏左边缘调整，记住宽度（之后对所有页签生效），双击恢复默认；对话区最窄保留 360px。窄窗口和手机仍是浮层 / 整屏。 |
| 「⋯」菜单 | 所有端：复制路径；远程查看时另有「下载」。在会话所在电脑上另有「用默认应用打开」（HTML 为「在浏览器中打开」）和「在文件夹中显示」。 |
| 快捷方式 | 在会话所在电脑上，Ctrl / ⌘ + 点击直接用默认应用打开。 |
| 读不到 | 不在会话目录内：说明原因，会话所在电脑上给出「用默认应用打开 / 在文件夹中显示」。文件不存在、太大、电脑离线、电脑上的 NexBot 需要更新：一行原因 + 重新读取。 |

「会话所在电脑」指当前客户端就是该会话的设备（桌面客户端上报的 `deviceId` 等于会话的 `deviceId`）。网页、手机或另一台电脑查看时，本机操作不出现。

## 3. 技术方案

```mermaid
flowchart LR
  UI["Web / Windows / Android / Apple"] -->|"GET /api/cli-agents/file"| Core
  UI -->|"POST /api/cli-agents/file/site → 页面地址"| Core
  Frame["沙箱 iframe（无同源）"] -->|"GET /api/cli-agents/site/<token>/…"| Core
  Core -->|"cli.op file"| Device["设备执行器"]
  Device --> FS["会话目录"]
  UI -.->|"本机：openPath / showItemInFolder"| Shell["桌面客户端主进程"]
```

### 3.1 识别文件引用（Web）

- `RichText` 增加 `onOpenFile(ref)`，替代 NexAgent 里的旧 `onPreviewFile`。只有 NexAgent 的回复和侧边聊天传入它，助手模式不变。
- 新的 `shared/file-refs.ts` 负责解析：剥离 `file://`、`:行[:列]`、`#L行[-L行]`，判断相对 / 绝对路径（Windows 盘符、UNC 拒绝），扩展名或文件名必须在 `file-formats.json` 目录里，或是图片、视频、HTML、PDF。
- 静态 HTML 清洗不再丢掉文件型 `href`，改写成 `data-file-ref`，由 `MarkdownLink` 渲染为按钮；原有网址和附件逻辑不变。
- 正文里的裸路径用一个 remark 插件识别：必须包含 `/` 或 `\`，且以已知扩展名结尾，避免把普通中文句子误判成路径。
- 活动行按工具名识别路径字段（`Read/Write/Edit/MultiEdit/NotebookEdit`、Codex `apply_patch` 的每一行）。

### 3.2 设备操作 `file`

新增只读操作 `file`，能力标记 `files`；旧执行器返回「电脑上的 NexBot 需要更新」。

```ts
// args
{ ref: CliSessionRef; path: string; root?: string; maxBytes: number }
// result
{ path: string; size: number; mtime: number; data: string /* base64 */; truncated: boolean }
```

- `path` 为绝对路径、`~/…` 或相对会话 `cwd` 的路径；读取范围不限于会话目录（用户 2026-12-06 决定；所有者本就拥有这台电脑的远程终端）。`root`（HTML 页面用）给出时，文件的 `realpath` 必须在其中。
- 拒绝：UNC / 设备名、目录、非普通文件、路径中任一段以 `.git` 开头、以及密钥类文件（`.env`、`.env.*`，但放行 `.env.example/.sample/.template`；`*.key`、`*.pem`、`*.p12`、`*.pfx`、`*.keystore`、`*.jks`、`id_rsa*`、`id_ed25519*`、`.credentials.json`、`auth.json`、`.npmrc`、`.netrc`、`.pypirc`、`.git-credentials`），另含 `.ssh`、`.gnupg`、`.aws`、`.azure`、`.kube`、`.docker` 目录。符号链接解析前后各查一次。与 Agent 模式「不读凭据」的约定一致。
- 只读前 `maxBytes`（文本 512 KB，二进制 600 KB，受设备回复 900 KB 上限约束），超出时 `truncated`。设备本机暂停时拒绝，与其他操作相同。

### 3.3 Core 接口

| 接口 | 说明 |
| --- | --- |
| `GET /api/cli-agents/file?key=&path=` | 所有者登录态。返回 `{ path, name, kind, size, updatedAt, truncated, content?, format?, highlights? }`。`kind` 为 `text / markdown / html / image / video / binary`。文本解码沿用 `file-preview.ts` 的 BOM 处理，复用 `highlightFileSource` 做高亮（≤ 200 KB 才高亮）。审计记 `cli.file`，只记会话 key，不记路径和内容。 |
| `GET /api/cli-agents/file/raw?key=&path=` | 所有者登录态，图片、视频和「下载」用；`Content-Disposition` 按需设置，`nosniff`，`no-store`。 |
| `POST /api/cli-agents/file/site` `{ key, path }` | 所有者登录态，仅 `.html/.htm`。签发一个页面令牌，范围是该 HTML 所在目录，返回 `{ url: "/api/cli-agents/site/<token>/<文件名>" }`。 |
| `GET /api/cli-agents/site/<token>/<相对路径>` | 不看 Cookie，只认令牌（沙箱页是无源文档，`SameSite=Strict` 的登录 Cookie 本就不会随子资源发送）。令牌 32 字节随机数，绑定登录会话、设备、会话和目录；最后一次使用后 20 分钟过期，最长 2 小时；退出登录或吊销设备时作废。路径含 `..` 越出目录、令牌失效一律 404。 |

页面响应头：

```
Content-Security-Policy: sandbox allow-scripts allow-forms allow-modals;
  default-src 'self' https: data: blob:; script-src 'self' 'unsafe-inline' 'unsafe-eval' https: blob:;
  style-src 'self' 'unsafe-inline' https:; img-src 'self' https: data: blob:; font-src 'self' https: data:;
  connect-src 'self' https:; form-action 'none'; base-uri 'self'; frame-ancestors 'self'
Access-Control-Allow-Origin: *
Cache-Control: no-store
X-Content-Type-Options: nosniff
Referrer-Policy: no-referrer
```

`sandbox`（无 `allow-same-origin`）让页面即使被单独打开也是无源文档，读不到 Core 的 Cookie、存储和接口，也不能导航顶层窗口。iframe 再加同样的 `sandbox` 属性。`Access-Control-Allow-Origin: *` 让无源文档能加载同目录的 ES 模块和 `fetch('data.json')`；令牌之外没有任何凭据。

### 3.4 本机打开（桌面客户端）

预加载桥新增 `openPath(path)` 和`revealPath(path)`，只有当前客户端是会话设备时网页端才显示入口。主进程校验：绝对路径、存在且为普通文件、不是 UNC。`openPath` 另外拒绝可执行与脚本类扩展名（Windows：`exe com bat cmd ps1 psm1 vbs vbe js jse wsf wsh msi msp scr hta cpl lnk url reg jar pif scf inf msc`；macOS：`app command tool sh pkg terminal workflow scpt`），这些文件只能「在文件夹中显示」。

### 3.5 各端

| 端 | 做法 |
| --- | --- |
| Web | 上述识别、右侧文件页签、文件阅读组件 `FileTab`；手机宽度整屏。 |
| Windows | 同 Web（界面来自 Core，安装包内也带一份）；新增本机打开桥；设备执行器随客户端更新获得 `file` 操作。 |
| Android | 打包同一 Web 界面；页面地址走现有 `/api` 转发；无本机打开。 |
| macOS / iOS | NexAgent 的回复、工具行、Git 卡片里的文件链接接入 `openURL`，打开文件面板：文本用等宽视图，Markdown 用 `MarkdownText`，图片直接显示，HTML 用独立、非持久化的 `WKWebView` 加载页面地址。macOS 作为会话设备时提供 `NSWorkspace` 打开和在访达中显示。 |

### 3.6 兼容

- 旧执行器没有 `files` 能力：页签显示「电脑上的 NexBot 需要更新」。
- 旧客户端忽略新的 Core 接口，行为不变。
- 不改提示词，不改会话记录格式。

## 4. 本期不做

- 预览本机开发服务器（`localhost:5173`）。远程查看需要设备端端口转发，另行设计；会话所在电脑上点击这类链接仍会用浏览器打开。
- 文件编辑、差异视图、PDF 内嵌预览、文件树浏览。

## 5. 风险与边界

- HTML 原型能联网加载 CDN（用户确认），这与聊天内 `html-preview` 的断网策略不同。原因：AI 生成的原型普遍依赖 Tailwind、React、字体等 CDN，断网就渲染不出来。代价：一个恶意 HTML（例如克隆来的仓库里的文件）在用户点开后，可以读取页面目录（页面在会话目录内时为整个会话目录）里未被拒绝的文件并发到外网，影响面与在本机浏览器打开同一文件相近。密钥类文件和 `.git` 始终拒绝。
- Android 外壳只放行页面预览自己的外站 GET 请求（应用自身页面的 CSP 禁止外站），其余仍按原规则拦截。
- 远程预览经 Core 转发，每个资源一次设备往返；单文件超过 600 KB 的资源加载失败。
- 桌面客户端的界面来自 Core，Core 被攻破时可以请求打开本机文件；可执行与脚本类文件被主进程拒绝，只能显示所在文件夹。

## 6. 验证计划

遵守 [docs/verification/README.md](../verification/README.md)，在隔离夹具中完成：

1. 解析：各种路径写法、行号、网址、误判样本（中文句子、版本号、域名）。
2. 设备操作：目录内 / 外、符号链接跳出、`.git`、密钥文件、UTF-16、超大文件、暂停状态、旧执行器。
3. 页面令牌：越界路径、过期、退出登录后作废、单独打开页面时的沙箱、子资源与模块加载、无 Cookie。
4. 浏览器：桌面、1150px 以下浮层、390px 手机；在真实会话记录上点开回复、工具行、Git 卡片里的路径（`?data=real` 回放）。
5. 桌面客户端：本机打开、在文件夹中显示、可执行文件被拒。
6. Apple：随发布准备在 Mac 上编译与验收。
