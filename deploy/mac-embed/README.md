# 自建向量服务（Mac Air，Qwen3-Embedding-0.6B）

生产 Core 的记忆向量从 2026-12-06 起由它生成，替代硅基流动的 `Qwen/Qwen3-Embedding-8B`。原因是召回时的查询向量只有 2 秒预算，而从 Mac 调用硅基流动的中位耗时约 1.9–2.0 秒：14 天内 138 次查询向量有 83 次超时，召回退化成只有关键词检索。

```
Core（127.0.0.1:8799）──http://127.0.0.1:8082/v1/embeddings──> nex-embed（server.py，MPS fp16）
```

| 文件 | 位置 | 作用 |
| --- | --- | --- |
| `server.py` | Mac `~/Services/nex-embed/` | OpenAI 兼容的 `/v1/embeddings`（也接受 `/embeddings`）、`/health`、`/info`；只放行 `EMBED_ALLOW`（默认本机） |
| `com.darrenhoo.nex-embed.plist` | Mac `~/Library/LaunchAgents/` | launchd 常驻、崩溃重启；只监听 `127.0.0.1:8082` |

## 设计

- 独立进程，不并入重排服务：重排服务的单个 GPU 队列常被 Hindsight 的大批量请求占满（实测排队 65–90 秒），查询向量排在后面就会超时。
- 一次只编码一条文本，每次取剩余 token 最少的请求的下一条。后台一批 32 条长文本进行中，一条查询约 250 毫秒返回；单条查询约 45 毫秒。
- 每条文本单独编码、不补齐，取最后一个 token（分词器会自动追加 `<|endoftext|>`，不要再加 `<|im_end|>`），输出单位向量，1024 维。`dimensions` 小于 1024 时截断后重新归一化。
- `EMBED_MAX_TOKENS=1024`：超长文本只取前 1024 个 token，保证 Core 一次 32 条的请求在 30 秒超时内完成。关键词检索仍覆盖全文。
- 不记录文本内容，日志只有条数、token 数和耗时。

## 安装（Mac）

复用重排服务的 Python 环境（torch、transformers 已装），不另装依赖：

```bash
mkdir -p ~/Services/nex-embed/logs && cd ~/Services/nex-embed
HF_HUB_OFFLINE=0 ~/Services/nex-rerank/.venv/bin/python -c 'from huggingface_hub import snapshot_download; snapshot_download("Qwen/Qwen3-Embedding-0.6B", local_dir="model", endpoint="https://hf-mirror.com", allow_patterns=["config.json","model.safetensors","tokenizer.json","tokenizer_config.json","vocab.json","merges.txt","generation_config.json"])'
shasum -a 256 model/model.safetensors   # 0437e45c94563b09e13cb7a64478fc406947a93cb34a7e05870fc8dcd48e23fd（hf-mirror 与 ModelScope 一致）
cp com.darrenhoo.nex-embed.plist ~/Library/LaunchAgents/
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.darrenhoo.nex-embed.plist
curl -s http://127.0.0.1:8082/health
```

更新 `server.py` 后：`launchctl kickstart -k gui/$(id -u)/com.darrenhoo.nex-embed`。日志在 `logs/embed.log`。

## Core 配置

`~/nexbot/config/runtime-env.json`：`NEX_EMBEDDINGS_BASE_URL=http://127.0.0.1:8082/v1`、`NEX_EMBEDDINGS_MODEL=Qwen/Qwen3-Embedding-0.6B`、`NEX_EMBEDDINGS_DIMENSIONS=1024`，不设 Key。改动后要按部署流程重启 Core；换模型后旧向量不再参与召回，后台按新模型重建（2026-12-06 的 91 条在 30 秒内完成）。

## 限制

- Mac 合盖、断网或关机时 Core 也一起停，不存在“Core 在、向量服务不在”的情况；服务单独崩溃时 launchd 会重启，期间召回退回关键词加重排。
- 0.6B 比原来的 8B 小。在线上 38 个主题上，两两相似度的 p90（0.646 对 0.641）和证据与所属主题的中位相似度（0.962 对 0.961）基本一致，合并阈值 0.75 不用改。
