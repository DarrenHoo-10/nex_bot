# 聊天听写

按住后客户端先在本地收音。`/api/dictation/stream` 沿用聊天工作区的会话，Core 直接读取本地有效期和撤销状态，听写期间由到期或退出事件关闭连接。开始和继续听写都无需请求账号中心。Core 按 `NEXBOT_DICTATION_PROVIDER` 选择豆包或 Google Cloud Speech-to-Text。

## 客户端协议 v1

| 顺序 | 客户端与 Core 交换的消息 |
| --- | --- |
| 开始 | 客户端发送 `{"type":"start","version":1}`，收到 `{"type":"ready"}` 后开始发送音频。 |
| 录音 | 二进制帧是 16 kHz 单声道、小端有符号 PCM16。每帧最多 32 KiB，一次最多 5 分钟，到达上限时 Core 自动请求定稿。 |
| 预览 | Core 发送 `{"type":"transcript","text":"…","final":false}`。每次用整段文本替换上一版预览。 |
| 定稿 | 用户松手后，客户端发完剩余音频并发送 `{"type":"stop"}`。松手确认和 `final:true` 都到达后，将本次非空文字填入当前草稿，供用户编辑和发送。 |
| 取消或失败 | 客户端发送 `{"type":"cancel"}` 或断开连接。Core 也可返回 `{"type":"error","code":"…"}` 并关闭连接。未定稿的预览随会话丢弃。 |

## 使用 Google Cloud Speech-to-Text

在 Google Cloud 项目中启用结算和 Speech-to-Text API。为运行 Core 的身份授予 `roles/speech.client`，通过 Application Default Credentials（ADC）授权。例如，在外部服务器上可用 `GOOGLE_APPLICATION_CREDENTIALS` 指向工作负载身份联合配置文件，本机开发也可使用 `gcloud auth application-default login`。[Google Cloud 鉴权说明](https://docs.cloud.google.com/speech-to-text/docs/authentication) · [IAM 角色](https://docs.cloud.google.com/iam/docs/roles-permissions/speech)

在 Core 的进程环境中设置以下两项，然后重启 Core。

```dotenv
NEXBOT_DICTATION_PROVIDER=google
NEXBOT_GOOGLE_STT_PROJECT_ID=your-project-id
```

项目 ID 也可取自 `GOOGLE_CLOUD_PROJECT`。默认使用 `us` 多区域的 `chirp_3` 模型和简体普通话 `cmn-Hans-CN`。音频通过 Core 的出站 gRPC/HTTP2 连接发往 `us-speech.googleapis.com:443`。可用 `NEXBOT_GOOGLE_STT_LOCATION`、`NEXBOT_GOOGLE_STT_MODEL` 和 `NEXBOT_GOOGLE_STT_LANGUAGE` 选择其他受支持的组合。`chirp_3` 需要区域或多区域端点。[Google 模型说明](https://docs.cloud.google.com/speech-to-text/docs/models/chirp-3) · [语言与区域表](https://docs.cloud.google.com/speech-to-text/docs/speech-to-text-supported-languages)

Core 启动时在后台预连 Google，每个 Core 实例常驻一个 SDK 客户端，所有工作区共用。后台每分钟检查本地 gRPC 通道并唤醒空闲连接，预热失败后会重试。只有听写才创建识别流，每段录音的音频、文字和取消操作各自独立。Core 关闭时先结束各工作区的录音，再释放共享客户端。

[Google 适配器](google.ts) 将单句定稿累积为整段预览，收音结束后等待上游确认整段文字。单次长录音会在约 4 分 55 秒时自动收音，为 Google 的五分钟流限制留出定稿时间。热词沿用 `NEXBOT_DICTATION_HOTWORDS`。[Google 流式识别限制](https://docs.cloud.google.com/speech-to-text/docs/quotas)

## 使用豆包或新增适配器

豆包当前用资源 ID 选择模型版本和计费方式。切换兼容版本时，在 Core 环境中修改 `NEXBOT_DOUBAO_ASR_RESOURCE_ID`。密钥使用 `NEXBOT_DOUBAO_ASR_API_KEY`，热词使用 `NEXBOT_DICTATION_HOTWORDS`。重启 Core 后生效。豆包的鉴权、帧格式、断句参数和结果映射都在 [doubao.ts](doubao.ts) 中。[火山引擎实时语音识别文档](https://docs.volcengine.com/docs/doubao-voice/bidirectional-streaming-automatic-speech-recognition-websocket?lang=zh)

新增供应商时实现 [DictationProvider](provider.ts)，在 [configuration.ts](configuration.ts) 注册，并配置 `NEXBOT_DICTATION_PROVIDER`。适配器负责把 PCM 转成上游需要的格式，再把上游增量或修订结果转换为全段文本快照。`finish()` 提交最后一帧并等待定稿，`close()` 释放资源并中止尚未完成的连接。Core 的工作区路由、鉴权、聊天发送和客户端录音都通过这个边界与供应商解耦。

[stream.test.ts](stream.test.ts) 用可替换的识别器覆盖上述协议。[doubao.test.ts](doubao.test.ts) 覆盖豆包的二进制格式，[google.test.ts](google.test.ts) 覆盖 Google 的分句合并、音频分帧、定稿与取消。
