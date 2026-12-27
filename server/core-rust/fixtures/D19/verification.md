# 飞书工作区兼容性验证

在 server/core-rust 下运行 `node fixtures/D19/generate-markdown.mjs` 可重新生成样本。生成器从 Git 读取已固定版本的 chat-content.ts，执行原始 chatFormat、markdownParts 和 chatPayload。样本保存输入构造步骤、格式、分片数和所有 post 内容组成的 JSON 数组的 UTF-8 摘要。这样长输入仍可人工检查，任何分片边界或转义变化都会改变摘要。

| 范围 | 可复现用例 |
|---|---|
| Markdown 判定及按 UTF-16 边界切分 | legacy_markdown_byte_vectors、utf16_fragment_limit_and_legacy_jev |
| 引用、消息正文与原图、五分钟窗口 | quote_nested_post_and_jev_image、image_gate_uses_reference_and_excludes_internal_flags、private_window_expires_and_quoted_images_bind_once |
| 聊天附件和用户明确指示的表情包转换 | chat_sticker_and_download_are_scoped_and_receipted |
| 头像、资料、全量成员分页 | scoped_resources_and_avatar_publication、custom_profile_bytes_and_stale_generation、all_member_pages_or_no_cache |
| 私聊进度卡和最终回复 | progress_edits_are_coalesced_and_final_wins、signed_receiver_ack_retry_and_topic_cursor |
| 发送、回应、静默、贴纸、群与贴纸管理、订阅 | management_receipts_variants_and_all_destinations、names_markup_and_sticker_ranking、group_scope_delivery_tools_and_late_gateway_receipt |
| 本地和共享分片的人工裁定 | only_confirmed_non_delivery_rotates_uuid、shared_rotation_requires_gateway_proof_and_rejects_stale_lookup |
| 绑定代次、停放探测和陌生人私聊隔离 | signed_receiver_ack_retry_and_topic_cursor、parked_private_inbound_probes_twice_and_excludes_strangers |
| 已删群话题、Jev 名称和头像版本 | deleted_inline_topic_jev_names_and_avatar_digest |
| 超窗投递与换绑后的关闭 | expired_pending_is_immediately_reconcilable、owner_close_unblocks_only_the_affected_reply |
| 刷新中断与并发等待 | interrupted_refresh_keeps_grant_and_retries_after_backoff、token_outage_is_not_a_login_rejection |
| 工具密钥遮罩、共享订阅、后台任务及审批 | outbound_masks_decoded_leaves_and_rejects_encoded_parameters、shared_report_identity_and_disabled_private_destination、job_reports_follow_origin_and_masked_delegated_approval_is_app_only |
| 删除应用与历史清理 | deletion_revokes_immediately_and_drains_bounded_history |
| 本地绝对路径和贴纸导入 | private_projection_and_history_order |

## 恢复行为

- 同一应用的刷新由一个请求发起。其他调用在事务外等待同一尝试的结果，最长 15 秒。临时故障或结果不明时保留原凭据，退避 5 秒后由下一次使用触发刷新。只有明确的 invalid_grant 才清除原授权。发送结果不明的消息仍须查回执或人工核实。
- 删除应用时在同一事务撤销凭据、删除连接器并登记清理。后台每次最多删除 64 条历史记录，未清理完成前不复用该应用 ID。其他应用继续运行。

## 接入点

- D14 提供 Files 服务，包括加密密钥、对象存储及共享配额。W 在事务外取回图片并准备加密内容，事务内创建附件和聊天消息并绑定。聊天附件转贴纸的调用方在读取内容后再次验证任务与工具授权。
- D17 使用 Feishu::feishu_call 传入 ToolCall、固定调用编号和 Files。feishu_read 的消息图片资源路径会建聊天附件。普通读写仍由 feishu_object 处理。发送工具返回 sourceKey 和 part，实际外发结果从投递记录读取。sticker.save 由 D08 调用 Feishu::save_chat_sticker。
- 运行时收到主人任务的阶段文本时调用 PgWrite::feishu_progress。仅更新已经送达的私聊占位卡。发布最终消息后调用 feishu_published 唤醒游标处理器。
- Channels::profile 提供显示名。自定义头像从工作区加密记录读取，内置头像由 Channels::profile_asset 返回对应的 PNG 字节。Jev 适配器调用 Channels::judge 时使用 state.current_message.image 指向 assets.current_image，图像数据为 data_base64。该字段只用于本次判定，不能写入判定历史。
- G 接收签名的 Read 请求。resource.kind 可以是 quote、image、sticker 和 members。只有 G 能依据原始事件选择父消息。一次成员请求只返回成员 ID、名字与下页令牌，W 收齐全部页后再更新缓存。
