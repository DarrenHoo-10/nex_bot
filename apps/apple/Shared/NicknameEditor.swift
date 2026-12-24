import SwiftUI
import NexClientKit

@MainActor
func resolvedNickname(_ workspace: WorkspaceStore?) -> String {
    if let profile = workspace?.state?.userProfile, !profile.nickname.isEmpty {
        return profile.nickname
    }
    if let name = workspace?.account?.displayName, !name.isEmpty {
        return name
    }
    return "NexorAI 用户"
}

@MainActor
func resolvedNicknameQuota(_ workspace: WorkspaceStore?) -> UserNicknameQuota? {
    workspace?.state?.userProfile?.quota ?? workspace?.account?.nicknameQuota
}

func formatNicknameQuotaText(_ quota: UserNicknameQuota?) -> String? {
    guard let quota else { return nil }
    if quota.remaining > 0 {
        return "本月还可修改 \(quota.remaining) 次"
    }
    if let resetAt = quota.resetAt, resetAt > 0 {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "zh_CN")
        formatter.dateFormat = "M月d日"
        let dateText = formatter.string(from: Date(timeIntervalSince1970: resetAt / 1000))
        return "本月修改次数已用完（\(dateText) 后可再改）"
    }
    return "本月修改次数已用完"
}

struct EditableNicknameView: View {
    let workspace: WorkspaceStore
    var font: Font = .body.weight(.semibold)
    var showQuotaWhenIdle: Bool = false
    var compact: Bool = false
    var tapCount: Int = 2
    var dismissEditing: Bool = false
    var onStartEditing: (() -> Void)? = nil

    @State private var editing = false
    @State private var draft = ""
    @State private var saving = false
    @State private var error: String?
    @State private var hovering = false
    @FocusState private var focused: Bool

    private var currentName: String { resolvedNickname(workspace) }
    private var quota: UserNicknameQuota? { resolvedNicknameQuota(workspace) }
    private var quotaText: String? { formatNicknameQuotaText(quota) }
    private var editPrompt: String { tapCount == 1 ? "点击修改昵称" : "双击修改昵称" }

    var body: some View {
        Group {
            if editing {
                editor
            } else {
                VStack(alignment: .leading, spacing: 2) {
                    Group {
                        if tapCount == 1 {
                            Button(action: beginEdit) {
                                nameLabel
                            }
                            .buttonStyle(.plain)
                        } else {
                            nameLabel
                                .onTapGesture(count: tapCount) { beginEdit() }
                        }
                    }
                    .onHover { hovering = $0 }
                    #if os(macOS)
                    .help(quotaText.map { "\(editPrompt) · \($0)" } ?? editPrompt)
                    #endif
                    if showQuotaWhenIdle, let quotaText {
                        Text(quotaText)
                            .font(.caption)
                            .foregroundStyle(quota?.remaining == 0 ? Theme.danger : Theme.muted)
                            .lineLimit(1)
                    }
                }
            }
        }
        .onChange(of: dismissEditing) { _, shouldDismiss in
            if shouldDismiss && editing && !saving { cancel() }
        }
    }

    private var nameLabel: some View {
        Text(currentName)
            .font(font)
            .foregroundStyle(Theme.foreground)
            .lineLimit(1)
            .padding(.horizontal, tapCount == 1 ? 4 : 0)
            .padding(.vertical, tapCount == 1 ? 2 : 0)
            .background(hovering ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            .contentShape(Rectangle())
    }

    private var editor: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 4) {
                TextField("昵称", text: $draft)
                    .textFieldStyle(.plain)
                    .font(compact ? .subheadline.weight(.medium) : .body)
                    .foregroundStyle(Theme.foreground)
                    .padding(.horizontal, 8)
                    .padding(.vertical, compact ? 4 : 6)
                    .background(Theme.card, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).stroke(Theme.brand, lineWidth: 1))
                    .focused($focused)
                    .disabled(saving)
                    .onSubmit { submit() }
                    #if os(macOS)
                    .onKeyPress(.escape) {
                        cancel()
                        return .handled
                    }
                    #endif
                Button { submit() } label: {
                    Image(systemName: "checkmark")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(Theme.primaryForeground)
                        .frame(width: 24, height: 24).hitSlop()
                        .background(Theme.primary, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                .buttonStyle(.plain)
                .disabled(saving)
                .accessibilityLabel("保存昵称")

                Button { cancel() } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(Theme.foreground)
                        .frame(width: 24, height: 24).hitSlop()
                        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                .buttonStyle(.plain)
                .disabled(saving)
                .accessibilityLabel("取消修改昵称")
            }
            if let error {
                Text(error)
                    .font(.caption)
                    .foregroundStyle(Theme.danger)
                    .lineLimit(2)
            } else if let quotaText {
                Text(quotaText)
                    .font(.caption)
                    .foregroundStyle(quota?.remaining == 0 ? Theme.danger : Theme.muted)
                    .lineLimit(1)
            }
        }
        .onAppear { focused = true }
    }

    private func beginEdit() {
        onStartEditing?()
        draft = currentName
        error = nil
        editing = true
    }

    private func cancel() {
        guard !saving else { return }
        error = nil
        editing = false
    }

    private func submit() {
        guard !saving else { return }
        let trimmed = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            error = "昵称不能为空"
            return
        }
        guard trimmed.count <= 32 else {
            error = "昵称不能超过 32 个字符"
            return
        }
        if trimmed == currentName {
            error = nil
            editing = false
            return
        }
        saving = true
        error = nil
        Task {
            defer { saving = false }
            do {
                _ = try await workspace.updateUserNickname(trimmed)
                editing = false
            } catch {
                self.error = CoreError.wrap(error).message
            }
        }
    }
}
