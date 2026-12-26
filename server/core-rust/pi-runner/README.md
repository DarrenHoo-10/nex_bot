# Pi 执行器与 runner/v1

在已安装仓库依赖的环境中用 Node 24 启动本目录的 `index.ts`。传给 `Supervisor` 的可执行文件和脚本使用绝对路径，`slots` 在普通运行与维护间共享。每次独立进程使用临时工作目录。测试入口为仓库根目录下的 `node --test server/core-rust/pi-runner/test/continuity.test.ts`。

## 传输与提交边界

- stdin/stdout 每帧为四字节大端长度和 UTF-8 JSON，限 1 MiB。帧头 `v=1, run, generation, seq, requestId?, type, payload`。两侧 seq 各自从 1 递增。父发 Hello，子回 Ready，父发完整 Checkpoint 后只发一次 StartRun。双方必须支持约定帧长、内容类型、工具、窗口、流和压缩能力。Ping/Pong 回显 nonce，等待审批期间也响应。
- 每个检查点先将 `session::v1::Snapshot` 编码为 UTF-8 JSON。每 524288 字节切一片，最后一片可以短，合计至多 32 MiB。data 为带填充的标准 Base64。totalBytes 和小写十六进制 SHA-256 digest 针对切分前整串字节。part 从 0 开始。启动历史的 checkpointId 等于 run，baseId 为空。后续子进程发增量，每次指向上个已提交 checkpointId，整组共享 requestId。任一步出错都不能应用部分事件。
- `RunEvent::Checkpoint` 是验完顺序、摘要、代次和父链后的整份增量。W 负责在当前工作区和运行代次下复核输入、工具、敏感字段与授权，提交后用最后一帧 seq、原 requestId 和新水位 committedThrough 回 Ack。Finish 另需事务和 Ack。即便 Ack 写出失败，已提交的 Finish 仍有效。未消费的引导留在父端队列。用本轮已落盘的 consumed_input_ids 和末条助手消息可以恢复 Finish。
- 新工具只在提案检查点确认后发 ToolIntent。恢复中的未决调用只发 ToolLookup，按持久 callId 查原收据。ToolPending 标出 approval 或 executing。未证实的外部结果返回 UnknownEffect，禁止自动重发。状态变化由父端先持久化。媒体只传引用，MediaRead 按 attachmentRef、offset、limit 请求，父端在同一区内验权，回 MediaChunk 的 offset、Base64 data 和 eof。
- 父端保留身份、模型连接版本、输入收据、密钥、数据库和工具执行权。子进程只继承 Windows 所需 SystemRoot，HOME、PI_CODING_AGENT_DIR 和临时目录均重新设置。stderr 原文丢弃，每秒最多一条固定提示。启动器仍须提供低权账号、独立文件权限、出网策略和系统资源限额。部署者按实测内存设置槽数。

## 旧 IPC 字段对照

以 `server/personal-os/contracts.ts` 的 WorkerReply、WorkerConfig、WorkerEvent 为字段全集。下表依据 `runtime.ts` 486–499、573–665、682–885、983–1153、1252–1253、1445–1599、1758–1818 和 `worker.ts` 119–162、310–488、611–853、990–1255 的实际发送和消费路径。表中“同名”指 runner/v1 的 JSON 字段。持久会话字段使用 snake_case。

### 父进程发往执行器

| 旧 type / 字段 | 新合同与处理 |
|---|---|
| start.config 的 mode、maintainReason、taskId、conversationId、taskInputIds | StartRun 同名。answer 有 taskId，maintain 的 budget / prepare 可无 taskId，无回答输入或工具派发。taskInputIds 包含恢复前已应用输入。 |
| runtimeId、generation、dir | runtimeId 留在 W 关联任务与记录，跨进程用 run 和 conversationId。generation 进入帧头，dir 改为监督器创建的独立 cwd。 |
| provider、endpoint、model、systemPrompt、volatilePrompt、contextWindow、maxOutputTokens、reasoning、imageInput、contextBudget | StartRun 同名。初始提示用于估算，每次实际发送前重新取许可。 |
| connectionId、apiKey | connectionId、连接版本和长效凭据留在 W。每次 ModelPermit 下发 credential 和 expiresAt，只在许可请求的 HTTP 头中使用。 |
| calibration、calibrationTrusted、blocked、openingGap(inputId,gapMs,topic) | StartRun 同名，保留校准、退避、开场间隔和新话题决策。 |
| preparedHandover(firstEntry,lastEntry,startedAt,endedAt,body,createdAt)、handoverIdleTimeoutMs、handoverTotalTimeoutMs、handoverExtendedTimeoutMs | StartRun 同名，对应预备交接和前后台超时。 |
| entries、history[{ref,role,content}] | 导入方转为 session/v1 事件，ref 放 source_ref，role 转事件种类，内容转结构块。完整检查点携带模型、branch_id、branch_head、summary_id、privacy_epoch、through 和待决 ID。按 parent_id 回溯选中分支，对撤回目标和受影响摘要做替换。 |
| inputs[]、steer.input 的 id、text、hash、seq | StartRun.inputs[] 或 AddInput 的 eventId、content 中的 text、requestHash、seq，加 delivery 为 prompt / steer / supplement。eventId 是规范输入标识，seq 是输入序号，和会话 seq、管道 seq 各自独立。 |
| extensionPaths、brokerOnly、restrictPrivateNetwork、allowedPrivateModelHosts | brokerOnly、两项网络设置同名。extensionPaths 由受信配置端解析为允许的 tools(name,description,inputSchema) 和 policyRef，执行器不接收第三方代码路径。 |
| reply.requestId、result、error | requestId 在帧头。结果按请求类型返回 ModelPermit、ToolResult、HandoverInfo、Activated、MediaChunk 或 Ack。拒绝 RPC 返回有 requestId 的 Failure.code，不透传错误原文。 |
| stop、disconnect、父端直接 kill | Cancel.reason、管道 EOF、宽限后终止 Windows Job Object 或 Unix 进程组并 wait。取消排队不启动进程，已启动的名额在回收后归还。 |

### 执行器发往父进程

| 旧 type / 字段 | 新合同与处理 |
|---|---|
| 公共 requestId、entries、inputs | requestId 关联 RPC。entries 转已提交水位之后的规范事件，先发 Checkpoint 并等 Ack。旧 projected 集合只表示收到，实际写入的输入记 applied_input_ids，最终采用的记 consumed_input_ids。 |
| request.purpose | ModelPermitRequest 带 purpose(answer / compact)、model、maxTokens。回复 invokeId、systemPrompt、volatilePrompt 同名，另含按次凭据。 |
| tool.providerId、entryId、toolName、args、rawArgs | ToolIntent.entryId 标出来源。proposal 含 callId、providerId、name 和原始 arguments。broker 的 arguments 是 args，桥接工具的 arguments 是 rawArgs、mappedArguments 是 args。W 按原提案重新验证映射。 |
| tool 的 reply.result、images、error、isError、outcome | ToolResult 按 callId 携带结构化 result、media 引用和 outcome，区分 succeeded / failed / rejected / cancelled / unknown。图片按需取 PNG、JPEG、WebP。未知结果停止该次执行。 |
| extension_tool.phase、providerId、entryId、toolName、args、result、isError | ExtensionToolTrace.start 关联 entryId 和 proposal，end 关联同一 callId 的 result 和 outcome。审计本身不触发执行。 |
| snapshot.entries、invokeId、purpose、modelStatus、inputTokens、outputTokens、cacheRead、cacheWrite、estimatedTokens | 历史走 Checkpoint。Usage 同名，modelStatus 改为 status，输入总数含缓存读写。带 requestId 的用量需 Ack。原 saved=true 对应 Ack。 |
| delta.text | TextDelta.text 和 offset。进度位置以 UTF-16 单元计，保留段落分隔。 |
| done.text、inputs、progressLength | Finish.output、consumedInputIds、progressLength，最后检查点另含同一消费水位与进度。原 accepted=true 对应 Ack。 |
| error.error | 无 requestId 的 Failure.code，原始异常不出进程。 |
| handover_context.coveredIds | HandoverContext 同名。HandoverInfo 返回 workingNote、jobReports、notesSnapshot、gatheredAt、entryIndex。每条 jobReports 保留 ref、jobId、title、state、reportedAt、summary、detail。 |
| handover_discard | HandoverDiscard，原 discarded=true 对应 Ack。 |
| compact.compactMode、firstEntry、lastEntry、startedAt、endedAt、gatheredAt、isEpisodeBoundary、contextTokens、originalTokens、text、invokeId、notesSnapshot、durationMs | Compact 同名。prepare 和 record_failure 的 prepared / recorded 对应 Ack，失败 text 仅传安全类别。activate 和 activate_prepared 回 Activated(summary,checkpoint,episode)，写入同会话 handover 事件并保留 keep_from、覆盖区间。 |
| compact.inputTokens、outputTokens、cacheRead、cacheWrite | 复用同一 invokeId 已确认的 Usage，防止两份计费记录分歧。 |

### Pi 实现边界

`engine.ts` 采用旧 worker 的上下文整理、限额、失败退避、流式交接、溢出重试与提示注入逻辑。旧模块加载时直接绑定 Node IPC，缺少可导入入口，因此这些私有函数随新入口独立维护。两个入口继续共用 context-tools、context-relief、handover-format、request-prompt、net-guard、broker-tool、tool-fields 与 pi-extensions 的内置 computer_use、参数映射和提示规范。第三方扩展的 JS 可绕开授权直接执行，因而只接收工具声明并经 Core 派发。依赖第三方生命周期钩子或自定义提示的扩展需要逐个在受信端适配。

session/v1 不保存 SDK 记录、模型请求头、推理签名或图片字节。单条来源的上下文节选用 from 等于 through 的 summary 表示，整段交接保留起止和尾部边界。原始投影导入、持久化、审批、媒体读取、模型许可和工具执行由相应业务域提供。替换时传已确认的规范历史、待处理输入和未决调用，各次运行可以使用全新的临时目录。
