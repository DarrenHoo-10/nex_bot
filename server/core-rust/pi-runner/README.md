# Pi 执行器与 runner/v1

在已安装仓库依赖的环境中用 Node 24 启动本目录的 `index.ts`。传给 `Supervisor` 的可执行文件和脚本使用绝对路径，上层分别注入 `chat_slots` 和 `maintenance_slots` 两个独立信号量，普通任务不排在维护队列之后。每次独立进程使用临时工作目录。测试入口为仓库根目录下的 `node --test server/core-rust/pi-runner/test/continuity.test.ts`。

## 传输与提交边界

- stdin/stdout 每帧为四字节大端长度和 UTF-8 JSON，限 1 MiB。帧头 `v=1, run, generation, seq, requestId?, type, payload`。两侧 seq 各自从 1 递增。父发 Hello，子回 Ready，父发裁剪过的历史 Checkpoint 后只发一次 StartRun。子端完成初始化后回 Initialized，父端收到才开始心跳。初始化期间仅可读取媒体、查询旧工具回执或终止报错。双方必须支持约定帧长、内容类型、工具、窗口、流和压缩能力。Ping/Pong 回显 nonce，等待审批期间也响应。
- 规范历史在父端按分支头回溯，先应用跨分支的撤回，再从最近有效 handover 的 keep_from 或 summary 的覆盖终点裁剪。保留工具配对和待处理输入。首条保留事件保留原 parent_id。anchor 绑定 parent_id、parent_seq、first_id、summary_id、summary_seq、through、branch_id 和 privacy_epoch。没有有效摘要才回溯到 session_start。已裁剪视图不能代替规范历史持久化。撤回改变隐私代次后，丢掉旧锚点，从规范源重新投影。
- 对 UTF-8 JSON 的每次传输限 32 MiB。分片长为 min(524288, floor(协商帧长 / 2)) 字节，末片可短。data 用带填充的标准 Base64。totalBytes 和小写十六进制 SHA-256 digest 针对该页切片前的整串字节。启动历史由 Core 流式编码，每四片一页，前后页可跨 UTF-8 字符。page、part 从 0 开始，part 在每页重新编号。页号、摘要、水位和 lastPage 全部通过才可接收 StartRun。超长未整理历史仍能启动后台压缩。启动 checkpointId 等于 run，baseId 为空。子端增量为单页，baseId 指向上个已确认 checkpointId，所有片共享 requestId。发送期间到确认前仅 Pong 可穿插。
- `RunEvent::Checkpoint` 是验完顺序、摘要、代次和父链后的整份增量。W 负责在当前工作区和运行代次下复核输入、工具、敏感字段与授权，提交后用最后一帧 seq、原 requestId 和新水位 committedThrough 回 Ack。Finish 另需事务和 Ack。即便 Ack 写出失败，已提交的 Finish 仍有效。未消费的引导留在父端队列。用本轮已落盘的 consumed_input_ids 和末条助手消息可以恢复 Finish。
- 新工具只在提案检查点确认后发 ToolIntent。恢复中的未决调用只发 ToolLookup，按持久 callId 查原收据。RunSpec.pending_calls 由父端传入 approval、executing 或 settled，必须与未决集合匹配。ToolPending 更新其状态。未证实的外部结果返回 UnknownEffect，禁止自动重发。D09 可封存主人私聊设备中断为不可重放的 interrupted，并给出说明让模型继续回答。仅模型在途的取消正常返回 Cancelled。状态变化由父端先持久化。媒体只传引用，MediaRead 按 attachmentRef、offset、limit 请求，父端在同一区内验权，回 MediaChunk 的 offset、Base64 data 和 eof。单图片 32 MiB，并发上限 4，支持空尾片。过期时回 Failure(media_unavailable)，执行器代入占位文字。
- 父端保留身份、模型连接版本、输入收据、密钥、数据库和工具执行权。子进程只继承 Windows 所需 SystemRoot，HOME、PI_CODING_AGENT_DIR 和临时目录均重新设置。stderr 按读取批次限频，只输出 run 哈希前缀，每秒最多一条。强杀后前台最多等待 5 秒，未证实组空即移交后台回收并保留临时目录和名额。启动器仍须提供低权账号、独立文件权限、出网策略和系统资源限额。部署者按实测内存设置槽数。

## 单次预热

发布构建在启动器显式提供 `CORE_PI_RUNNER` 且路径符合随包 Pi 入口时默认尝试预热。设置 `CORE_PI_PREWARM=0` 可关闭，开发环境设置 `CORE_PI_PREWARM=1` 可启用。测试和 `compose-fixtures` 跳过预热。维护任务及 PDF 仍按原路径启动。

一个宿主进程最多保留一个空闲预热执行器。它只加载公共依赖，独享临时目录，在收到父端握手前不装载任务。空闲进程只供创建它的工作区领取一次，运行结束后销毁。加载失败、无法安全继承代理配置、没有就绪进程或交接超过 25 毫秒时走冷启动。已交接并开始握手的任务沿用原有错误处理，避免重复调用。空闲超过两分钟会回收，不循环拉起。

## 时限与退出

将 `Timeouts::default()` 和 `Reaper::new()` 注入监督器。握手默认 180 秒，涵盖进程启动后的协商、全部历史传输和 SDK 初始化。首次加载较慢的模块及多页历史时，允许比一次运行期停顿更长的等待时间。运行期每 5 秒发一次 Ping，连续 90 秒收不到合法帧才判失联，给 Node 同步 JSON 解析、垃圾回收和调度停顿预留 18 个周期。运行期单次写入默认 120 秒，父端消费队列等待默认 180 秒，避免把磁盘或 Core 背压当成心跳失败。上述预算均受任务绝对截止时间及取消信号约束。相应错误为 handshake_timeout、heartbeat_timeout、write_timeout、consumer_timeout。异常退出只记录运行标识摘要、阶段、退出码或信号。

五项时限都必须大于零，失联时限必须长于心跳周期。用户停止必须调用 `handle.cancel.cancel()`。只给 `commands` 排入 `Message::Cancel` 无法打断阻塞中的写管道和事件交付。

首进程退出后继续读完 stdout，交付已收到的事件，保留 Usage 和终止 Failure 的分类。初始化或运行中写管道断开时同样排空标准输出。退出后，读取空闲上限为 350 毫秒，跨帧累计读取时间最多 5 秒，防止孙进程继承 stdout 后持续慢写占用名额。等待 Core 接收事件仍受消费时限约束，取消和绝对截止时间始终优先。

Windows 用 Job Object。Linux 用 waitid(WNOWAIT)，macOS 用 kqueue 的 EVFILT_PROC/NOTE_EXIT 监听首进程退出。注册时遇到 ESRCH 说明尚未回收的首进程已经退出，其他注册错误只记录错误号，回收时至多等待配置的宽限期。Unix 只在首进程仍占用 PID 时对组发一次终止信号，后续只探测组是否仍存在。任务被丢弃时立即移交后台线程。超时的组默认每秒复查一次，确认退出后才清目录、退还槽位。`supervisor.reaper.quarantined()` 供上层告警。停机应先停止接单，取消并等待所有在途运行，再调用 `supervisor.reaper.shutdown().await`。停机最后一轮仍未证实退出的组保留目录，名额隔离到该服务销毁。

## 规范历史与导入约定

- D06、D08 和导入器以 `kind` 决定角色。`source_ref` 只是来源标识，值为 `message:...` 的 input 仍按输入 ID、序号和请求哈希幂等还原，assistant 仍为助手。旧 history 需要按引用展示时显式写 `notice`，payload 中的 `role` 选 user、assistant 或 system，`content` 为内容块，`source_ref` 保留原 ref。该类型不参与输入消费。
- 裁剪和恢复均跳过 session_start、branch、excerpt、删除墓碑及不指向自身的独立 redaction。遗忘、替换的自身墓碑仍还原占位文字。节选仅替换模型视图，原条目中的文字和结构化结果仍供分页使用，已替代的图片不取回。仅在助手文本直接紧邻独立工具请求且该助手尚无调用时才合并，引用合并前的请求 ID 会解析到保留条目。
- `handover` 的 `from`、`through` 表示本次话题范围。以 `source_first_id`、`source_first_ms`、`source_last_id`、`source_last_ms` 保留原始两端，时间为 Unix 毫秒。无 episode 时保留原始起点，已关闭 episode 时从其覆盖终点后的新内容开始。原始前缀即使裁掉，退避和预备交接复用的边界也不得改成摘要事件自身。
- Rust 在一致读取快照时记录整个会话的最后序号 W。启动时传原始历史，禁止给 Supervisor::start 传带 anchor 的已裁剪快照。投影收集全会话的撤回，再沿当前分支的 parent_id 顺序计算命中祖先事件的最大撤回序号。只有该序号大于生成水位，摘要、交接或预备交接才因祖先撤回失效。即使被撤回条目不在本次话题范围内，也按此处理。其他分支独有事件的撤回不计入。工具调用与结果仍一起隐藏。
- 投影前的原始父链用于校验来源边界。保留起点和节选目标按投影后的可见集合校验。禁止撤回 session_start。撤回任一工具半边时先计算两边各自的隐藏与剥离，再扫描父链。节选指向完全隐藏的目标或墓碑时始终失效，提交时也拒绝。助手只剥离了某些工具且仍有内容时，剥离之后新建的节选有效。
- 预备交接相当于生成时分支头之后的虚拟节点。Rust 持久化 branchHead、historyThrough、privacyEpoch。只有生成时的分支头仍在当前父链内且整条父链命中的最大撤回序号不超过该准备的水位时才能携带。覆盖范围和时间仅用于协议和激活校验。维护运行不携带旧准备。
- 父端在投影及过滤准备后，固定本次运行的生成水位。全会话 checkpoint.through 包含兄弟分支的最新序号。新摘要和交接取这个序号与有效准备的 historyThrough 的较小值，无准备时使用全会话序号。新节选和新准备直接使用全会话序号。父端在交付前覆写每个事件的 payload.history_through，缺失按 0。Compact 的证明字段只由 Rust 赋值。增量 Ack 只推进提交游标。
- 旧数据按父在子前的顺序还原。先核对 agent_messages、memory_forgotten_tasks 和群聊清理队列。旧删除和遗忘在原位置写自身墓碑。旧交接、范围摘要、节选水位统一为 0，墓碑之后的后继交接与摘要失效。没有占位时才可导入旧准备，绑定导入后的分支头。之后发生的撤回追加独立 redaction。详见上级 README 的组 9 切换步骤。

## 旧 IPC 字段对照

以 `server/personal-os/contracts.ts` 的 WorkerReply、WorkerConfig、WorkerEvent 为字段全集。下表依据 `runtime.ts` 486–499、573–665、682–885、983–1153、1252–1253、1445–1599、1758–1818 和 `worker.ts` 119–162、310–488、611–853、990–1255 的实际发送和消费路径。表中“同名”指 runner/v1 的 JSON 字段。持久会话字段使用 snake_case。

### 父进程发往执行器

| 旧 type / 字段 | 新合同与处理 |
|---|---|
| start.config 的 mode、maintainReason、taskId、conversationId、taskInputIds | StartRun 同名。answer 有 taskId，maintain 的 budget / prepare 可无 taskId，无回答输入或工具派发。taskInputIds 包含恢复前已应用输入。 |
| runtimeId、generation、dir | runtimeId 留在 W 关联任务与记录，跨进程用 run 和 conversationId。generation 进入帧头，dir 改为监督器创建的独立 cwd。 |
| provider、endpoint、model、systemPrompt、volatilePrompt、contextWindow、maxOutputTokens、reasoning、imageInput、contextBudget | StartRun 同名。另有明确的 apiProtocol 和 authScheme。初始提示用于估算，每次实际发送前重新取许可。 |
| connectionId、apiKey | connectionId、连接版本和长效凭据留在 W。每次 ModelPermit 下发 credential 和 expiresAt，只在许可请求的 HTTP 头中使用。 |
| calibration、calibrationTrusted、blocked、openingGap(inputId,gapMs,topic) | blocked 改为 blockedRanges 数组，每项含 firstEntry 和 lastEntry。其余同名，保留校准、退避、开场间隔和新话题决策。 |
| preparedHandover(firstEntry,lastEntry,startedAt,endedAt,body,createdAt)、handoverIdleTimeoutMs、handoverTotalTimeoutMs、handoverExtendedTimeoutMs | StartRun 同名，对应预备交接和前后台超时。 |
| entries、history[{ref,role,content}] | 导入方转为 session/v1 事件，旧 history 的 ref 放 source_ref，原角色放 notice.role，内容转结构块。完整检查点携带模型、branch_id、branch_head、summary_id、privacy_epoch、through 和待决 ID。按 parent_id 回溯选中分支，对撤回目标和受影响摘要做替换。 |
| inputs[]、steer.input 的 id、text、hash、seq | StartRun.inputs[] 或 AddInput 的 eventId、content 中的 text、requestHash、seq，加 delivery 为 prompt / steer / supplement。eventId 是规范输入标识，seq 是输入序号，和会话 seq、管道 seq 各自独立。 |
| extensionPaths、brokerOnly、restrictPrivateNetwork、allowedPrivateModelHosts | 两项网络设置同名。受信端按 brokerOnly 和 extensionPaths 选择 tools(name,description,inputSchema,promptSnippet,promptGuidelines) 和 policyRef，执行器不接收第三方代码路径。 |
| reply.requestId、result、error | requestId 在帧头。结果按请求类型返回 ModelPermit、ToolResult、HandoverInfo、Activated、MediaChunk 或 Ack。拒绝 RPC 返回有 requestId 的 Failure.code，不透传错误原文。 |
| stop、disconnect、父端直接 kill | Cancel.reason、管道 EOF、宽限后终止 Windows Job Object 或 Unix 进程组并 wait。取消排队不启动进程，已启动的名额在回收后归还。 |

### 执行器发往父进程

| 旧 type / 字段 | 新合同与处理 |
|---|---|
| 公共 requestId、entries、inputs | requestId 关联 RPC。entries 转已提交水位之后的规范事件，先发 Checkpoint 并等 Ack。旧 projected 集合只表示收到，实际写入的输入记 applied_input_ids，最终采用的记 consumed_input_ids。 |
| request.purpose | ModelPermitRequest 带 purpose(answer / compact)、model、maxTokens。回复 invokeId、systemPrompt、volatilePrompt 同名，另含按次凭据。 |
| tool.providerId、entryId、toolName、args、rawArgs | ToolIntent.entryId 标出来源。proposal 含 callId、providerId、name 和原始 arguments。arguments 为 rawArgs 或原 args。computer_use 的 device.computer 映射只在 Core 的 tools::action 执行。 |
| tool 的 reply.result、images、error、isError、outcome | ToolResult 按 callId 携带结构化 result、media 引用和 outcome，区分 succeeded / failed / rejected / cancelled / interrupted / unknown。仅未派发的本地校验错误可在增量中使用 validation_failed。图片按需取 PNG、JPEG、WebP。未知结果停止该次执行。 |
| extension_tool.phase、providerId、entryId、toolName、args、result、isError | 审计移至 Core。以 ToolIntent 的 entryId 和 proposal 开始，以同一 callId 的 ToolResult 和 outcome 结束。 |
| snapshot.entries、invokeId、purpose、modelStatus、inputTokens、outputTokens、cacheRead、cacheWrite、estimatedTokens | 历史走 Checkpoint。Usage 同名，modelStatus 改为 status，输入总数含缓存读写。带 requestId 的用量需 Ack。原 saved=true 对应 Ack。 |
| delta.text | TextDelta.text 和 offset。进度位置以 UTF-16 单元计，保留段落分隔。 |
| done.text、inputs、progressLength | Finish.output、consumedInputIds、progressLength，最后检查点另含同一消费水位与进度。原 accepted=true 对应 Ack。 |
| error.error | 无 requestId 的 Failure.code，原始异常不出进程。 |
| handover_context.coveredIds | HandoverContext 同名。HandoverInfo 返回 workingNote、jobReports、notesSnapshot、gatheredAt、entryIndex。每条 jobReports 保留 ref、jobId、title、state、reportedAt、summary、detail。 |
| handover_discard | HandoverDiscard，原 discarded=true 对应 Ack。 |
| compact.compactMode、firstEntry、lastEntry、startedAt、endedAt、gatheredAt、isEpisodeBoundary、contextTokens、originalTokens、text、invokeId、notesSnapshot、durationMs | Compact 同名。prepare 和 record_failure 的 prepared / recorded 对应 Ack，失败仅传 failure 安全枚举。activate 和 activate_prepared 回 Activated(summary,checkpoint,episode)，写入同会话 handover 事件并保留 keep_from、覆盖区间。 |
| compact.inputTokens、outputTokens、cacheRead、cacheWrite | 复用同一 invokeId 已确认的 Usage，防止两份计费记录分歧。 |

## 版本与兼容性

帧 v 和 runner major 均为 1。父端在 Hello 中发出最高 minor、sessionVersions、需要的工具顺序、内容类型和窗口。执行器验证声明，Ready 选取双方支持的 minor 和帧长较小值，当前支持 minor 0、sessionVersions [1]、64 KiB 至 1 MiB、最多 256 项工具、至多 16777216 上下文 token。未知必需能力或没有共同版本会拒绝启动。Snapshot、其中的 Checkpoint 和每条事件均有独立 schema_version，必须匹配握手结果。

可缺省的新字段才提升 minor。破坏既有字段语义时增加 major 和独立模块，新旧执行器按协商分流。会话存储格式变化时提升 schema_version，先部署可读取旧版并输出目标版的转换器，用冻结夹具验证投影、待处理输入及工具关联，再启用新版写入。旧执行器无法识别新会话版本时拒绝接入。

单条节选用 excerpt(target_id,content)，范围摘要用 summary(from,through,content)，即使范围只有一个事件也仍是摘要。系统通知用 notice，旧历史引用保存在 source_ref。已覆盖的媒体与被节选替代的媒体不再取回。审计、撤回、授权和执行均由 Core 在写事务中最终复核。

## 模型与工具

- apiProtocol 选择 openai_completions 或 anthropic_messages。OpenAI 配 bearer，Anthropic 配 x_api_key 或 anthropic_oauth。OAuth 由 SDK 按非机密标识选择 CLI 头、beta 能力和身份块，fetch 仅在拿到当次 ModelPermit 后替换认证头。FailureCode 与 Compact.failure 仅含安全枚举。Core 依据类别和当前连接设置生成提示，禁止将 SDK 异常、响应正文、地址、凭据回写到错误或日志。
- 每次 StartRun 显式声明所有工具。core-runner/src/tools.json 由旧 broker-tool.ts 和 pi-extensions/computer-use.ts 的导出值生成。测试逐项比对 schema、说明和提示。先调用 core_runner::tools::builtins()，受限会话只选首项，其余按原顺序附加受管工具。附加工具未设片段时，配置端可沿用旧版说明首行。维护也带完整声明以复用提示前缀，执行器和监督器均禁止维护派发工具。第三方 JS 生命周期钩子须在受信端另行适配。
- 每个动作都需先提交包含原始提案的检查点。未确认的增量不能改变头、水位、提案集合或消费记录。Core 只接受与已下发结果相同的工具回执，或者未派发的本地校验失败。检查点落盘后再确认，恢复只按 ID 查询。旧数据库导入、D08 写入、D09 授权、D14 媒体和 D15 凭据由相应业务域负责。

## 同步旧执行器

旧 worker.ts 加载时绑定 Node IPC，私有逻辑保留在独立入口。以下行号以旧代码提交 f246db091 为基线，组 3 首次移植为 24948bc59。修改旧版时检查同一行的两端，重新运行适配测试和 Rust 监督测试。

| engine.ts | server/personal-os/worker.ts | 行为 |
|---|---|---|
| 1–182 | 1–190 | 状态、取消、输入投影与上下文辅助函数。原 IPC 由 protocol.ts、bridge.ts 代替 |
| 183–603 | 191–610 | 上下文预算、图片和工具节选、交接触发与退避 |
| 604–697 | 611–788 | 会话、模型和工具注册。历史、未决工具恢复移至 bridge.ts |
| 698–794 | 789–887 | 模型许可、认证头、提示更新与出网检查 |
| 795–1035 | 888–1119 | 流式交接、超时、用量与后台整理 |
| 1036–文件末尾 | 1120–1239 | 前台上下文、增量、溢出重试与收尾 |
| index.ts、protocol.ts | 1240–1255 | 启动、回复、引导、取消与断连 |
