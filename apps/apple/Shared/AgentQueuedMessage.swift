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
}

struct AgentQueuedBubble: View {
    let message: AgentQueuedMessage
    let model: CliAgentsModel
    let status: String?
    let codex: Bool
    let editing: Bool
    let writable: Bool
    @Binding var text: String
    let steerLabel: String?
    let steer: () -> Void
    let edit: () -> Void
    let save: () -> Void
    let cancel: () -> Void
    let withdraw: () -> Void
    @FocusState private var focused: Bool

    private var caption: String {
        if message.uploading { return "" }
        switch status {
        case "claimed": return "投递中"
        case "uncertain": return codex ? "Codex 投递待确认，请勿重复发送" : "待确认"
        case "failed":
            guard codex && message.entry?.errorCode == "read_only" else { return "发送失败" }
            return message.entry?.errorMessage ?? "Codex 未就绪，请检查终端"
        case "pending": return "排队中"
        default: return ""
        }
    }

    var body: some View {
        HStack(spacing: 0) {
            Spacer(minLength: 40)
            VStack(alignment: .trailing, spacing: 2) {
                if editing {
                    VStack(alignment: .trailing, spacing: 2) {
                        Group {
                            if writable {
                                // The sizing copy keeps short edits bubble-sized and caps long ones at six lines.
                                Text(text.isEmpty ? " " : text + "\u{200B}")
                                    .lineLimit(1...6).hidden()
                                    .frame(minWidth: 96, alignment: .leading)
                                    .overlay {
                                        TextField("编辑排队消息", text: $text, axis: .vertical)
                                            .lineLimit(1...6).textFieldStyle(.plain).focused($focused)
                                            .accessibilityLabel("编辑排队消息")
                                            .onAppear { focused = true }
                                    }
                            } else {
                                Text(text).textSelection(.enabled)
                            }
                        }
                        .font(.system(size: 15)).foregroundStyle(Theme.nexAgentInk)
                        .padding(.horizontal, 15).padding(.vertical, 10)
                        .background(Theme.nexAgentUserBubble, in: Bubble.user)
                        .overlay(Bubble.user.strokeBorder(Theme.nexAgentUserBubbleBorder, lineWidth: 1))
                        if !writable {
                            Text(status == "sent" || status == "confirmed" ? "已投递，草稿仍可复制" : "状态已更新，草稿仍可复制")
                                .font(.caption2).foregroundStyle(Theme.nexAgentMuted)
                        }
                    }
                    HStack(spacing: 0) {
                        if writable { icon("撤销排队", "trash", withdraw) }
                        icon(writable ? "取消修改" : "关闭", "xmark", cancel)
                            .keyboardShortcut(.cancelAction)
                        if writable {
                            icon("保存修改", "checkmark", save)
                                .foregroundStyle(Theme.nexAgentAccent)
                                .disabled(text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                        }
                    }
                } else {
                    AgentImageMessage(text: message.text, messageID: "queue:\(message.id)", localImages: message.localImages, load: model.downloadImage,
                                      loadOriginal: model.downloadOriginalImage, loadVideo: model.downloadVideo)
                    if !caption.isEmpty {
                        HStack(spacing: 0) {
                            Text(caption).font(.caption2)
                                .foregroundStyle(status == "failed" ? Theme.danger : status == "uncertain" ? Theme.approval : Theme.nexAgentMuted)
                                .padding(.trailing, 3)
                            if let steerLabel { icon(steerLabel, "arrow.turn.up.right", steer) }
                            if writable { icon("编辑排队消息", "pencil", edit) }
                        }
                    }
                }
            }
            .foregroundStyle(Theme.nexAgentMuted)
        }
    }

    private func icon(_ label: String, _ symbol: String, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol).font(.system(size: 14, weight: .medium))
                #if os(iOS)
                .frame(width: 30, height: 40)
                #else
                .frame(width: 28, height: 30)
                #endif
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityLabel(label).help(label)
    }
}
