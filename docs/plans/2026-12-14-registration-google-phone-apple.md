# NexBot 开放注册：手机号、Google、Sign in with Apple

状态：方案已定，未实现（2026-12-14）。涉及两个仓库：`nex_user`（用户中心，user.nexorai.com.cn，部署在首尔）和本仓库（Core 与四端客户端）。

## 1. 已定决策

| 项 | 决定 |
| --- | --- |
| 实现位置 | 身份全部在 `nex_user` 实现，Core 只负责换会话。Core 仍以 `nex_user` 的 userId 作为工作区键，同一个人不管用哪种方式登录，都进同一个工作区 |
| 手机号 | App 内表单直接登录或注册，新号码验证后选择绑定原邮箱账号或确认注册。一期只开放 +86，通道用阿里云号码认证服务的短信认证（个人实名账号可用，系统赠送签名） |
| Google | 走系统浏览器 + 用户中心托管登录页，四端和 Web 共用 |
| Sign in with Apple | 一期与 Google 同时上线。iOS/macOS 用原生按钮，Web/Windows/Android 走托管登录页 |
| 邀请码 | 取消 |
| 境外用户 | 用 Google、Apple 或邮箱登录。境外手机号放到二期 |
| 国内用户 | 默认用手机号。Google、Apple、邮箱账号暂不强制绑定手机号，表结构支持以后补绑 |
| 工作区容量 | 去掉写死的 100，改为可配置。一期不做按需加载/卸载，用户多了再扩容 |
| 服务器级资源 | 记忆检索默认模型、语音识别、附件 OSS 都不按账号限额，属于基础功能（未来是付费订阅） |
| 注销 | App 内注销，账号立即失效，数据在后台异步删除；不设冷静期，不可恢复（见 §7） |

## 2. 登录方式与各端入口

| 方式 | Web / Windows | Android | iOS / macOS |
| --- | --- | --- | --- |
| 邮箱 + 密码（已有） | App 内表单 | App 内表单 | App 内表单 |
| 手机号验证码 | App 内表单 | App 内表单 | App 内表单 |
| Google | 浏览器登录（Web 当前页跳转，Electron `openExternal`） | 浏览器登录（Custom Tabs） | 浏览器登录（`ASWebAuthenticationSession`） |
| Apple | 浏览器登录 | 浏览器登录 | iOS 原生 `ASAuthorizationAppleIDProvider`；macOS 浏览器登录 |

`GET /api/client/identity` 的 `loginMethods` 从 `["password"]` 扩展为 `["password","sms","browser:google","browser:apple","apple"]`。客户端只显示自己支持且列表里有的方式，`apple`（原生）只在苹果平台生效。

邮箱注册仍然走用户中心网页 `/register/nexbot`，去掉邀请码字段。

## 3. 流程

### 3.1 手机号（App 内）

1. 客户端 `POST /api/auth/start {method:"sms", account:"+86…", name, clientInstanceId}`。
2. Core 建立登录事务，调用 `nex_user` 的 `POST /v1/nexbot/sms/code`，同时附上签名后的客户端 IP（见 §6）。返回 `{transactionId, bindingToken, stepId, challenge:"sms_otp", expiresAt}`。
3. 客户端 `POST /api/auth/respond {transactionId, bindingToken, stepId, code}`。
4. Core 调用 `POST /v1/nexbot/login/sms {phone, code}`。`nex_user` 核验验证码；号码已绑定就登录，未绑定先让用户选择原邮箱账号或确认新建。完成后才返回 `nexbot_session` Cookie 和 CSRF。
5. Core 沿用现有的 `routeVerified` 签发 Core token。

验证码由 `nex_user` 自己生成和核验，阿里云只负责发送。有效期、尝试次数、重发间隔和邮箱验证码一致，以后换短信通道也不影响。

### 3.2 浏览器登录（Google 全平台；Apple 用于非苹果平台）

1. 客户端 `POST /api/auth/start {method:"browser", provider:"google"|"apple", delivery:"poll"|"cookie"}`。
2. Core 建立 `protocol='oidc'` 的事务（现有表已有 `state_hash`，PKCE verifier 加密后存进 `secret_ref`），返回 `authorizeUrl = https://user.nexorai.com.cn/nexbot/authorize?provider=…&state=…&code_challenge=…&redirect_uri=<Core>/api/auth/callback`。
3. 客户端用系统浏览器打开。用户中心跳到 Google/Apple 授权，回调落在用户中心自己的地址上，由用户中心按 `(provider, sub)` 查找账号，未匹配时先处理同邮箱冲突或进入账号选择。
4. 用户中心生成一次性 code（与 `code_challenge` 绑定，60 秒有效，只能用一次），302 跳到 Core 的 `/api/auth/callback?code=…&state=…`。
5. Core 用 `code + code_verifier` 调用 `POST /v1/nexbot/token` 换取 `nexbot_session`，再走 `routeVerified`：
   - `delivery:"cookie"`（Web）：Core 直接设置 Cookie，跳回应用首页。事务绑定在浏览器的 HttpOnly 临时 Cookie 上。
   - `delivery:"poll"`（原生客户端）：Core 把签好的 token 加密暂存在事务上。客户端凭 `bindingToken` 调用 `POST /api/auth/poll` 取一次，取完即删。浏览器页面只显示"登录完成，可返回 NexBot"。

URL 和自定义 scheme 里都不出现长期 token（10-07 身份设计文档的约束）。用户中心只接受白名单里的 `redirect_uri`（配置项 `USER_SERVICE_NEXBOT_REDIRECTS`）。

### 3.3 Apple 原生（iOS/macOS）

1. `POST /api/auth/start {method:"apple"}`，Core 返回 `challenge:"apple_id_token"` 和一个 nonce。
2. 客户端用 `ASAuthorizationAppleIDProvider` 发起请求，请求里的 nonce 用该值的 SHA-256；拿到 `identityToken`、`authorizationCode`，首次授权时还有姓名。
3. `respond` 时把这几样交给 Core，Core 转给 `POST /v1/nexbot/login/apple`。`nex_user` 校验签名、`iss`、`aud`（iOS/macOS bundle ID）、`exp` 和 nonce；用 `authorizationCode` 换取 refresh token 并加密保存，注销账号时撤销要用到。

### 3.4 账号关联

- 按 `(provider, sub)` 绑定，不按邮箱自动合并。
- Google/Apple 返回的已验证邮箱和已有账号的邮箱相同时，托管登录页要求当场输入该账号的密码，验证通过后再绑定，防止抢注劫持。Apple 隐藏邮箱时返回中转地址（`@privaterelay.appleid.com` / `@private.icloud.com`），一般不会撞车。
- 一个账号最多绑定一个手机号、一个 Google、一个 Apple。

## 4. `nex_user` 改动

### 4.1 迁移 006

```sql
ALTER TABLE user_accounts
  MODIFY email_lookup_hash BINARY(32) NULL COMMENT '<保留原注释>',
  MODIFY email_ciphertext VARBINARY(512) NULL COMMENT '<保留原注释>',
  MODIFY password_hash VARCHAR(255) CHARACTER SET ascii COLLATE ascii_bin NULL COMMENT '<保留原注释>; NULL = 未设置密码',
  ADD CONSTRAINT ck_user_accounts_email_pair CHECK ((email_lookup_hash IS NULL) = (email_ciphertext IS NULL));

CREATE TABLE user_login_identities (
  provider VARCHAR(16) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,  -- google | apple | phone
  lookup_key VARBINARY(255) NOT NULL,      -- google/apple: sub 原值；phone: E.164 号码的带密钥哈希
  user_id CHAR(32) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  value_ciphertext VARBINARY(1024) NULL,   -- phone: 加密号码；apple: 加密 refresh token
  created_at BIGINT UNSIGNED NOT NULL,
  PRIMARY KEY (provider, lookup_key),
  UNIQUE KEY uk_login_identity_user (user_id, provider),
  CONSTRAINT fk_login_identity_user FOREIGN KEY (user_id) REFERENCES user_accounts(user_id)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;

-- 结构照抄 user_email_challenges，lookup 为号码哈希
CREATE TABLE user_phone_challenges (...);

-- 浏览器登录交还给 Core 的一次性 code：code 哈希、user_id、code_challenge、redirect_uri、过期、消费时间
CREATE TABLE user_nexbot_auth_codes (...);
```

`MODIFY` 必须把原 COMMENT 一起写上，否则注释会丢。

### 4.2 必须同步修改的代码

- `service.go` 中的 `session()`：每次会话校验都会解密邮箱，邮箱为 NULL 时会报 `invalid encrypted email`，导致 `/v1/nexbot/session` 失败。要改成邮箱可空。
- `service.go` 的邮箱密码登录、`reauth.go`、`mail.go` 的改密码：`password_hash` 改用可空类型读取，NULL 一律按密码错误处理，并保留现有的防计时攻击假哈希比对。
- `/v1/session` 的 `email` 对手机号账号不返回。其他接入用户中心的项目如果读取 email，要先核对。
- `/v1/session/reauth` 只支持密码。无密码账号在 NexBot 一期不需要它；以后如有高危操作，再补短信或第三方重新验证。

### 4.3 新接口

| 接口 | 调用方 | 说明 |
| --- | --- | --- |
| `POST /v1/nexbot/sms/code` | Core（带服务签名） | 仅限 +86，按号码和客户端 IP 限流 |
| `POST /v1/nexbot/login/sms` | Core | 核验验证码，登录或进入账号选择 |
| `POST /v1/nexbot/login/apple` | Core | 校验 Apple 原生 identity token |
| `GET /nexbot/authorize` | 浏览器 | 托管登录页（Google、Apple 按钮），带 CSP |
| `GET /v1/oauth/google/callback` | 浏览器 | Google 回调 |
| `POST /v1/oauth/apple/callback` | 浏览器 | Apple 回调（请求姓名/邮箱时为 form_post） |
| `POST /v1/nexbot/token` | Core | 一次性 code + PKCE 换取 `nexbot_session` |
| `POST /v1/apple/notifications` | Apple | 处理撤回授权、删除 Apple 账号、关闭邮件转发 |
| `POST /v1/nexbot/account/delete` | Core | 注销：同步完成账号失效，返回 202，其余在后台删除（见 §7） |
| `POST /v1/nexbot/register*` | 浏览器 | 去掉邀请码校验 |

上线后会出现无邮箱或无密码的账号，旧版程序处理不了这些行，因此只能往前修，不能回滚程序。迁移本身向后兼容，可以先迁移、再部署。

## 5. Core 改动

- `identity-provider.ts`：`NexUserProvider` 增加短信发码/登录、Apple 登录、code 交换、注销，复用现有的 Cookie 解析。
- `identity.ts`：`start`/`respond` 支持 `sms` 和 `apple`；新增浏览器登录的 `startBrowser`/`callback`/`poll`，使用 `login_transactions` 已有的 `oidc` 列。
- `index.ts`：扩展 `loginMethods`；新增 `/api/auth/callback`、`/api/auth/poll`、`/api/account/delete`；`/api/auth/start` 现有的 HTTPS 和 `throttleLogin` 限制同样适用于新方式。
- `workspaces.ts`：去掉写死的 100，改为环境变量 `NEX_CORE_MAX_WORKSPACES`，未设置表示不限。
- 注销账号：见 §7。主 owner 工作区禁止注销。

## 6. 防刷

- 只接受 +86 手机号（`1[3-9]\d{9}`），统一按 E.164 存储。
- 同一号码 60 秒冷却，10 分钟有效，最多尝试 6 次，并设每日上限。
- 按客户端 IP 限流：`nex_user` 看到的来源都是 Core，所以由 Core 用共享密钥（`USER_SERVICE_NEXBOT_CORE_SECRET` / `NEX_CORE_USER_SERVICE_SECRET`）对 `客户端 IP + 时间戳` 做 HMAC，放进请求头；`nex_user` 只信任签名有效的值。
- 设全站每日短信熔断上限：超出就停发并告警。这是防刷，不是功能限额。
- 人机验证（阿里云验证码 2.0）等出现滥用再加。

## 7. 注销与异步删除

决定（2026-12-14）：注销后账号立即失效，数据在后台异步删除。不设冷静期，不可恢复。

### 7.1 同步部分（请求内完成）

1. 客户端二次确认后调用 Core `POST /api/account/delete`。Core 先用 fresh 方式重新校验上游会话，主 owner 工作区直接拒绝。
2. Core 在主库写入删除意图（账号 subject、工作区键、状态），然后调用 `nex_user` 注销。
3. `nex_user` 在一个事务内完成：
   - 设置 `delete_at`
   - 撤销该账号所有会话
   - 把 Apple refresh token 转存到删除任务
   - 删除 `user_login_identities` 中该账号的行（手机号、Google、Apple 释放，可以重新注册新账号）
   - 写入删除任务
   - 管理员账号拒绝注销
4. Core 撤销该工作区的全部 Core 会话，关闭工作区（停止运行中的任务、例行任务、飞书/企业微信通道），从内存路由中移除，再把目录移到 `<数据目录>/deleted-workspaces/<key>-<时间>`。
   - 不能留在 `account-workspaces/` 下改名：启动时那里只允许 64 位十六进制的目录名，否则直接报错（`workspaces.ts:95`）。
5. 返回 202，客户端退出登录，显示"账号已注销"。

### 7.2 异步部分（后台任务，失败重试）

- `nex_user`：
  - 调用 Apple `/auth/revoke` 撤销授权
  - 清空邮箱两列、密码哈希、简介，昵称改为"已注销用户"
  - 删除会话行
  - `user_accounts` 行作为墓碑保留，因为有外键引用；不含个人信息
  - 审计记录只保留 user_id
- Core：
  - 撤销该工作区已连接的 Gmail、GitHub 授权（provider 已有 `revoke`）
  - 解除飞书/企业微信的绑定
  - 删除该工作区在 OSS 上的附件对象
  - 删除 `deleted-workspaces/` 下的目录
- 两边都按删除意图或任务表推进，每一步都可以重复执行。Core 在注销中途崩溃时，启动后从删除意图继续，不会留下孤立数据。`nex_user` 注销成功但 Core 来不及关工作区时，该账号的会话在下次上游校验时即失效。
- 发布用的备份（`~/nexbot/backups/<release>-pre`）里可能还有该账号的数据，按备份的保留期自然过期。这一点要写进隐私政策。

## 8. 客户端

- Web/Electron（`src/personal/auth.tsx`）、Android（`ConnectScreen.kt`）、iOS/macOS（`LoginView.swift`）的登录页加手机号表单和 Google、Apple 按钮；"去注册"改为 App 内手机号注册，邮箱注册保留网页入口。
- 四端设置页都加"注销账号"（App Store 5.1.1(v)）。
- iOS 目前没有 entitlements 文件，需要在 `project.yml` 为 iOS 新增 `CODE_SIGN_ENTITLEMENTS`，并给 iOS、macOS 加上 `com.apple.developer.applesignin`。

## 9. 外部配置

- **阿里云**：开通号码认证服务的短信认证，使用赠送签名和模板 100001；建一个只有 dypns 权限的 RAM AccessKey，只放在 `nex_user` 主机的环境变量里。
- **Google**：同意屏幕选外部、发布到 Production；新建 Web 类型 OAuth client，回调地址 `https://user.nexorai.com.cn/v1/oauth/google/callback`；scope 只要 `openid email profile`。不和 Gmail 连接器的 client 混用。
- **Apple**：
  - iOS/macOS 的 App ID 开启 Sign in with Apple。
  - 新建 Services ID，登记域名 user.nexorai.com.cn 和回调地址。
  - 新建私钥 .p8。`client_secret` 每次请求时现签、短有效期，不需要定期轮换。
  - 在 Apple 后台登记 `nex_user` 的发信域名，并配好 SPF/DKIM，否则发给中转邮箱的邮件会退信。
  - 配置服务器通知地址为 `/v1/apple/notifications`。

## 10. 合规与审核

- 隐私政策要补充：手机号的收集与用途、第三方服务（阿里云、Google、Apple）、注销与数据删除。同步更新 iOS 的隐私标签。
- App Store 4.8：同时提供 Apple 登录即满足。App Store 5.1.1(v)：一期提供 App 内注销。
- 面向国内公众正式开放前，单独评估生成式 AI 备案/登记，以及模型备案号公示（网信办 2026-01-09 公告），并请律师确认。

## 11. 发布顺序

1. `nex_user`：迁移 006 → 部署新程序。旧接口保持兼容，NexBot 现有版本不受影响。
2. Core：新增登录方式和注销接口，按 AGENTS.md 的流程发布到 Mac Air。
3. 四端客户端同时发版。

## 12. 二期

- 境外手机号：接 Twilio Verify，按国家白名单开放，并设每日预算。
- 本机号码一键登录（Android/iOS）。
- 原生 Google SDK（Android Credential Manager、iOS GoogleSignIn）。
- 无密码账号的再次验证、解绑和换绑；不强制绑定手机号。
- 工作区按需加载、空闲卸载，以及多机扩容。

## 13. 接口契约（实现依据，2026-12-15 定稿）

本节是各部分实现的唯一依据。与前文冲突时，以本节为准。已实现的部分：用户中心的手机号接口与客户端 IP 签名（`nex_user/docs/nexbot-registration.md`），以及 Core 的手机号登录。

### 13.1 Core ↔ 客户端

所有错误都返回 `{ "error": "<中文提示>" }`，客户端直接展示。登录结果与现有密码登录相同：`{ token, sessionId, expiresAt, coreId, protocol, version }`，Web 同时收到会话 Cookie。

`GET /api/client/identity` 的 `loginMethods` 是下列值的子集，由 Core 根据配置和用户中心的能力决定：

| 值 | 含义 | 显示在 |
| --- | --- | --- |
| `password` | 邮箱 + 密码（现有） | 全部 |
| `sms` | 手机号验证码，首次使用先选择绑定或注册 | 全部（国内默认第一项） |
| `browser:google` | 系统浏览器完成 Google 登录 | 全部 |
| `browser:apple` | 系统浏览器完成 Apple 登录 | Web / Windows / Android / macOS |
| `apple` | 原生 Sign in with Apple | 仅 iOS（iOS 不显示 `browser:apple`）。macOS 不在 App Store 发布，用浏览器流程，不需要 Sign in with Apple entitlement |

客户端只显示自己支持、且列表里出现的方式。旧客户端只认 `password`，不受影响。

**手机号**

- `POST /api/auth/start {method:"sms", account:"<用户输入的号码>", name, clientInstanceId}`
  → 200 `{transactionId, bindingToken, stepId, challenge:"sms_otp", expiresAt, resendAfterSeconds}`
- `POST /api/auth/respond {transactionId, bindingToken, stepId, code:"<6 位数字>"}`
  → 200 登录结果；401 验证码错误，同一事务可重试，最多 5 次；400 格式错误。
- 重发：等 `resendAfterSeconds` 秒后重新调用 start，会得到新事务。

**浏览器登录（Google 全平台；Apple 用于非苹果平台）**

- `POST /api/auth/start {method:"browser", provider:"google"|"apple", name, clientInstanceId, appReturn?:true}`
  → 200 `{transactionId, bindingToken, authorizeUrl, expiresAt, pollIntervalSeconds}`
- 客户端用系统浏览器打开 `authorizeUrl`：Web 用 `window.open` 打开新标签；Electron 用 `desktop.openExternal`；Android 用 Custom Tabs；iOS/macOS 用 `ASWebAuthenticationSession`，`callbackURLScheme` 为 `nexbot`。禁止使用内嵌 WebView。
- 浏览器流程结束后，回到 Core 的 `/api/auth/callback`，页面只显示"登录完成，可以返回 NexBot"或"登录未完成"。传了 `appReturn:true` 时，该页改为跳转到 `nexbot://auth/complete`，仅用于把 App 唤回前台，不携带任何凭据。
- 客户端每 `pollIntervalSeconds` 秒调用一次 `POST /api/auth/poll {transactionId, bindingToken}`：
  - 202 `{status:"pending"}`：继续轮询；
  - 200：登录结果，停止轮询；
  - 4xx `{error}`：用户取消、过期或失败，停止并展示；
  - 到 `expiresAt` 时停止。
- 用户关闭浏览器或 `ASWebAuthenticationSession` 报取消时，客户端停止轮询。

**Apple 原生（仅 iOS）**

- `POST /api/auth/start {method:"apple", name, clientInstanceId}`
  → 200 `{transactionId, bindingToken, stepId, challenge:"apple_id_token", nonce, expiresAt}`
- 客户端发起 `ASAuthorizationAppleIDRequest`，`requestedScopes = [.fullName, .email]`，`request.nonce = hex(SHA256(nonce))`（小写十六进制）。
- `POST /api/auth/respond {transactionId, bindingToken, stepId, identityToken, authorizationCode, givenName?, familyName?}`
  → 200 登录结果。一个事务只能提交一次，失败就重新 start。

**首次验证与账号设置（以[批准的交互稿](../design/account-linking.html)为准）**

- 新手机号、未匹配老账号的 Google / Apple 完成凭据验证时，`respond` 或 `poll` 的 200 也可能是 `{status:"choose_account",provider,transactionId,bindingToken,stepId,expiresAt}`。此时停止轮询，既不签发登录会话，也不创建工作区。Core 轮换事务和客户端凭证，加密保管用户中心返回的短期 ticket。
- 使用新事务调用 `/api/auth/respond`，原邮箱登录并绑定传 `{choice:"link",email,password}`；确认创建独立工作区传 `{choice:"register"}`。Core 代调用户中心的 `/v1/nexbot/login/choice`。错误密码可重试，最多五次；取消不创建账号。已有同邮箱冲突依然按 §13.2 处理。
- 设置 → 账号与登录设备 → 登录方式：`POST /api/account/methods {}` 查询，`link/start` 验证当前密码并获取会话绑定的 ticket；手机号同一表单收号码和密码，接收短信后 `link/confirm` 提交 ticket 和验证码。Google、Apple 设置绑定都经系统浏览器（含 iOS），`link/poll` 返回身份标签后再 `link/confirm`。`/api/account/` 对应用户中心的 `/v1/nexbot/account/`；需要当前会话、上游 CSRF 和 Core 签名。回调页不替换会话。冲突拒绝，不合并工作区。
- 一期针对已有邮箱密码账号开放设置绑定；不提供解绑或换绑。用户中心内存中的一次性票据在重启时失效，不影响已绑定账号。

**注销账号**

- `POST /api/account/delete {confirm:"DELETE"}`，用当前会话鉴权
  → 202 `{status:"deleting"}`：客户端清除本地登录状态，回到登录页；
  → 403 `{error}`：主账号（这台 Core 的 owner）不能注销。
- 界面：设置页底部"注销账号"。确认框文案为"注销后账号立即失效，所有数据将被删除且无法恢复。"，按钮为"取消"和"注销"。

### 13.2 Core ↔ 用户中心（nex_user）

下列 POST 都必须带 Core 的客户端签名（`X-NexBot-Client-*`，见 nex_user 文档）。签名无效时返回 403 `client_attestation_required`。

| 接口 | 说明 |
| --- | --- |
| `GET /v1/nexbot/providers` | 无需签名。返回 200 `{phone, google, apple, appleNative}`（布尔值），Core 缓存 5 分钟 |
| `GET /nexbot/authorize?provider&state&code_challenge&code_challenge_method=S256&redirect_uri` | 浏览器访问。`redirect_uri` 必须精确命中 `USER_SERVICE_NEXBOT_REDIRECT_URIS` 白名单；参数无效时显示错误页，不跳转 |
| `GET /v1/oauth/google/callback`、`POST /v1/oauth/apple/callback`（form_post） | 用户中心自己的回调。换取并校验 ID Token，按 `(provider, sub)` 查找账号，未匹配时先处理同邮箱冲突或进入账号选择 |
| `POST /v1/nexbot/token {code, codeVerifier, redirectUri}` | 用一次性 code 换取 200 `{user, csrfToken, created}` 和 `nexbot_session` Cookie；400 `invalid_grant` |
| `POST /v1/nexbot/login/apple {identityToken, nonce, authorizationCode?, givenName?, familyName?}` | 原生 Apple 登录。返回 200 同上；401 `invalid_credentials` |
| `POST /v1/nexbot/account/delete` | 用 `nexbot_session` Cookie、`X-CSRF-Token` 和签名鉴权。返回 202；管理员返回 403 `admin_cannot_delete` |
| `POST /v1/apple/notifications` | Apple 服务器通知 |

**回调与一次性 code**

- 成功：302 到 `redirect_uri?code=<一次性 code>&state=<Core state>`。code 为 32 字节随机值，只存哈希，绑定 user_id、code_challenge、redirect_uri，60 秒有效，只能用一次。
- 用户取消或失败：302 到 `redirect_uri?error=access_denied&state=<Core state>`。
- 用户中心自己的 state、nonce 和 Core 传来的参数，放在加密的短期 Cookie 里（10 分钟，`SameSite=Lax`；Apple form_post 是跨站 POST，这个 Cookie 必须改为 `SameSite=None; Secure`）。

**账号关联**

- 只按 `(provider, sub)` 关联。
- 新出现的 sub，如果其已验证的邮箱已属于某个现有账号：托管页要求输入该账号的密码；密码正确就把新身份关联到该账号，否则不建号。
- Apple 的中转邮箱（`@privaterelay.appleid.com` / `@private.icloud.com`）不参与关联判断。

**原生 Apple 令牌校验**

用 Apple JWKS 校验 RS256 签名，并检查：`iss = https://appleid.apple.com`；`aud` 属于 `USER_SERVICE_APPLE_BUNDLE_IDS`；`exp` 未过期；`nonce` 声明等于 `hex(SHA256(Core 传来的 nonce))`。

**注销**

按 §7 执行。用户中心迁移 007 新增两张表：`user_nexbot_auth_codes` 和 `user_deletion_jobs`。

**用户中心新增配置**

- `USER_SERVICE_NEXBOT_REDIRECT_URIS`
- `USER_SERVICE_GOOGLE_CLIENT_ID`、`USER_SERVICE_GOOGLE_CLIENT_SECRET`
- `USER_SERVICE_APPLE_TEAM_ID`、`USER_SERVICE_APPLE_KEY_ID`、`USER_SERVICE_APPLE_PRIVATE_KEY_FILE`
- `USER_SERVICE_APPLE_SERVICES_ID`、`USER_SERVICE_APPLE_BUNDLE_IDS`
