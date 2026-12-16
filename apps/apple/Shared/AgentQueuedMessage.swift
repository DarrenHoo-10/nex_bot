import SwiftUI
import NexClientKit

/// A local submission and its outbox snapshot share one SwiftUI identity.
struct AgentQueuedMessage: Identifiable {
    let id: String
    let at: Int
    let text: String
    let entry: CliQueuedEntry?
    var localImages: [CliImageUpload] = []
    var uploading = false
    var isPending: Bool { entry == nil || entry?.status == "pending" }

    init(_ entry: CliQueuedEntry) {
        id = "outbox:" + (entry.clientMessageId ?? entry.id)
        at = entry.createdAt ?? Int.max
        text = entry.text
        self.entry = entry
    }

    init(_ local: AgentPendingSend) {
        id = "outbox:" + local.id.uuidString
        at = local.at
        text = local.text
        entry = nil
        localImages = local.localImages
        uploading = local.uploading
    }

    /// Single-line readable summary for the docked queue tray row.
    static func previewText(_ raw: String) -> String {
        let unwrapped = CliTranscript.unwrapPastedContent(raw)
        var cleaned = unwrapped.replacingOccurrences(
            of: #"!\[[^\]]*\]\([^)]+\)"#,
            with: "[图片]",
            options: .regularExpression
        )
        cleaned = cleaned.replacingOccurrences(
            of: #"(?:https?://[^\s]+)?/api/cli-agents/images/[0-9a-fA-F-]{36}(?:\?[^\s]+)?"#,
            with: "[图片]",
            options: .regularExpression
        )
        let compact = cleaned.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        return compact.isEmpty ? raw.trimmingCharacters(in: .whitespacesAndNewlines) : compact
    }
}

/// Delivered handoff bubble rendered inside the transcript until the CLI's own user record arrives.
struct AgentQueuedBubble: View {
    let message: AgentQueuedMessage
    let model: CliAgentsModel

    var body: some View {
        HStack(spacing: 0) {
            Spacer(minLength: 40)
            AgentImageMessage(
                text: message.text,
                messageID: "queue:\(message.id)",
                localImages: message.localImages,
                load: model.downloadImage,
                loadOriginal: model.downloadOriginalImage,
                loadVideo: model.downloadVideo
            )
        }
    }
}

/// Docked queue tray tucked directly above the NexAgent composer.
struct AgentQueueTray: View {
    let messages: [AgentQueuedMessage]
    let queue: CliSessionQueue?
    let pausedNotice: Bool
    let online: Bool
    let codex: Bool
    let sending: Bool
    let revisionActive: Bool
    @Binding var editing: CliQueuedEntry?
    @Binding var editedText: String
    @Binding var queueError: String
    let steerLabel: String?
    let onSteer: (CliQueuedEntry) -> Void
    let onSaveEdit: () -> Void
    let onWithdraw: (CliQueuedEntry) -> Void
    let onOpenInSide: ((CliQueuedEntry) -> Void)?
    let onResume: () -> Void

    @FocusState private var editFocused: Bool

    private var pauseLabel: String {
        switch queue?.pauseReason {
        case "stopped": "队列已暂停（已停止）"
        case "uncertain": "队列已暂停（结果待确认）"
        case "failed": "队列已暂停（有失败条目）"
        case "device_offline": "队列已暂停（电脑离线）"
        default: "队列已暂停"
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            if pausedNotice {
                HStack(spacing: 8) {
                    Text(pauseLabel)
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.approval)
                    Spacer(minLength: 4)
                    Button("继续队列", action: onResume)
                        .font(.system(size: 12, weight: .medium))
                        .buttonStyle(.plain)
                        .foregroundStyle(Theme.nexAgentAccent)
                        .disabled(sending || revisionActive || !online)
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 3)
                Divider().overlay(Theme.nexAgentBorder.opacity(0.65))
            }

            if !queueError.isEmpty {
                HStack(spacing: 8) {
                    Text(queueError)
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.danger)
                        .lineLimit(2)
                    Spacer(minLength: 4)
                    Button("关闭") { queueError = "" }
                        .font(.system(size: 12, weight: .medium))
                        .buttonStyle(.plain)
                        .foregroundStyle(Theme.nexAgentAccent)
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 2)
            }

            if !messages.isEmpty {
                ScrollView {
                    VStack(alignment: .leading, spacing: 2) {
                        ForEach(messages) { message in
                            trayRow(message)
                        }
                    }
                }
                .frame(maxHeight: 156)
            }
        }
        .padding(.horizontal, 8)
        .padding(.top, 6)
        .padding(.bottom, 18)
        .background(
            UnevenRoundedRectangle(
                topLeadingRadius: 16,
                bottomLeadingRadius: 0,
                bottomTrailingRadius: 0,
                topTrailingRadius: 16,
                style: .continuous
            )
            .fill(Theme.nexAgentInset.opacity(0.55))
            .background(
                UnevenRoundedRectangle(
                    topLeadingRadius: 16,
                    bottomLeadingRadius: 0,
                    bottomTrailingRadius: 0,
                    topTrailingRadius: 16,
                    style: .continuous
                )
                .fill(Theme.nexAgentSurface)
            )
        )
        .overlay(
            UnevenRoundedRectangle(
                topLeadingRadius: 16,
                bottomLeadingRadius: 0,
                bottomTrailingRadius: 0,
                topTrailingRadius: 16,
                style: .continuous
            )
            .strokeBorder(Theme.nexAgentBorder, lineWidth: 1)
        )
    }

    @ViewBuilder
    private func trayRow(_ message: AgentQueuedMessage) -> some View {
        let entry = message.entry
        let current = entry.flatMap { row in queue?.entries.first { $0.id == row.id } }
        let editingThis = entry != nil && editing?.id == entry?.id
        let writable = current.map { ["pending", "failed"].contains($0.status) && (!editingThis || editing?.version == $0.version) } ?? false
        let status = current?.status ?? (entry == nil ? "pending" : entry?.status)

        if editingThis {
            VStack(alignment: .leading, spacing: 6) {
                Group {
                    if writable && !revisionActive {
                        TextField("编辑排队消息", text: $editedText, axis: .vertical)
                            .lineLimit(1...5)
                            .textFieldStyle(.plain)
                            .focused($editFocused)
                            .accessibilityLabel("编辑排队消息")
                            .onAppear { editFocused = true }
                            .onSubmit { onSaveEdit() }
                    } else {
                        Text(editedText).textSelection(.enabled)
                    }
                }
                .font(.system(size: 13.5))
                .foregroundStyle(Theme.nexAgentInk)
                .padding(.horizontal, 10)
                .padding(.vertical, 7)
                .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder))

                if !writable {
                    Text(status == "sent" || status == "confirmed" ? "已投递，草稿仍可复制" : "状态已更新，草稿仍可复制")
                        .font(.caption2)
                        .foregroundStyle(Theme.nexAgentMuted)
                }

                HStack(spacing: 4) {
                    if writable, let current {
                        editorIcon("撤销排队", "trash") { onWithdraw(current) }
                    }
                    Spacer()
                    editorIcon(writable ? "取消修改" : "关闭", "xmark") {
                        editing = nil
                        queueError = ""
                    }
                    .keyboardShortcut(.cancelAction)
                    if writable {
                        editorIcon("保存修改", "checkmark", action: onSaveEdit)
                            .foregroundStyle(Theme.nexAgentAccent)
                            .disabled(sending || editedText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                }
            }
            .padding(4)
        } else {
            HStack(spacing: 8) {
                Image(systemName: "text.insert")
                    .font(.system(size: 13, weight: .regular))
                    .foregroundStyle(Theme.nexAgentMuted)

                Text(AgentQueuedMessage.previewText(message.text))
                    .font(.system(size: 13.5))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                    .truncationMode(.tail)
                    .frame(maxWidth: .infinity, alignment: .leading)

                if let badge = statusBadge(status: status, entry: current ?? entry) {
                    Text(badge.text)
                        .font(.system(size: 11))
                        .foregroundStyle(badge.warning ? Theme.approval : Theme.nexAgentMuted)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(
                            Capsule().fill(badge.warning ? Theme.approval.opacity(0.14) : Theme.nexAgentInset)
                        )
                        .lineLimit(1)
                }

                if writable && !revisionActive, let current {
                    HStack(spacing: 2) {
                        if current.status == "pending", let steerLabel {
                            Button {
                                onSteer(current)
                            } label: {
                                HStack(spacing: 4) {
                                    Image(systemName: "arrow.turn.down.right")
                                        .font(.system(size: 11.5, weight: .medium))
                                    Text(steerLabel)
                                        .font(.system(size: 12.5, weight: .medium))
                                }
                                .foregroundStyle(Theme.nexAgentMuted)
                                .padding(.horizontal, 8)
                                .padding(.vertical, 5)
                                .contentShape(RoundedRectangle(cornerRadius: 8))
                            }
                            .buttonStyle(.plain)
                            .disabled(sending)
                            .help(steerLabel)
                        }

                        Button {
                            onWithdraw(current)
                        } label: {
                            Image(systemName: "trash")
                                .font(.system(size: 13, weight: .medium))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .frame(width: 28, height: 28)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .disabled(sending)
                        .accessibilityLabel("撤销排队")
                        .help("撤销排队")

                        Menu {
                            Button {
                                editing = current
                                editedText = message.text
                                queueError = ""
                            } label: {
                                Label("编辑消息", systemImage: "pencil")
                            }
                            if let onOpenInSide {
                                Button {
                                    onOpenInSide(current)
                                } label: {
                                    Label("在侧边聊天中打开", systemImage: "plus.bubble")
                                }
                            }
                            Button(role: .destructive) {
                                onWithdraw(current)
                            } label: {
                                Label("关闭排队", systemImage: "text.insert")
                            }
                        } label: {
                            Image(systemName: "ellipsis")
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .frame(width: 28, height: 28)
                                .background(Theme.nexAgentInset.opacity(0.85), in: Circle())
                        }
                        .menuStyle(.borderlessButton)
                        .menuIndicator(.hidden)
                        .fixedSize()
                        .disabled(sending)
                        .accessibilityLabel("更多操作")
                        .help("更多操作")
                    }
                }
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
        }
    }

    private func statusBadge(status: String?, entry: CliQueuedEntry?) -> (text: String, warning: Bool)? {
        switch status {
        case "claimed":
            return ("投递中", false)
        case "uncertain":
            return (codex ? "Codex 投递待确认" : "待确认", true)
        case "failed":
            if codex && entry?.errorCode == "read_only" {
                return (entry?.errorMessage ?? "Codex 未就绪", true)
            }
            return ("发送失败", true)
        default:
            return nil
        }
    }

    private func editorIcon(_ label: String, _ symbol: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 13.5, weight: .medium))
                .frame(width: 28, height: 28)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .foregroundStyle(Theme.nexAgentMuted)
        .accessibilityLabel(label)
        .help(label)
    }
}
