import SwiftUI
import NexClientKit
#if os(macOS)
import AppKit
#else
import UIKit
import UniformTypeIdentifiers
#endif

// MARK: - Platform Sensitive Clipboard & Capture Protection

@MainActor
enum SecretPasteboard {
    private static var clearTask: Task<Void, Never>?

    static func copySensitive(_ value: String) {
        #if os(macOS)
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.setString(value, forType: .string)
        pb.setData(Data(), forType: NSPasteboard.PasteboardType("org.nspasteboard.ConcealedType"))
        let capturedChangeCount = pb.changeCount
        clearTask?.cancel()
        clearTask = Task { @MainActor in
            try? await Task.sleep(for: .seconds(30))
            guard !Task.isCancelled else { return }
            if NSPasteboard.general.changeCount == capturedChangeCount {
                NSPasteboard.general.clearContents()
            }
        }
        #else
        UIPasteboard.general.setItems(
            [[UTType.plainText.identifier: value]],
            options: [.localOnly: true, .expirationDate: Date().addingTimeInterval(30)]
        )
        #endif
    }
}

@MainActor
final class SecretRevealProtector {
    static let shared = SecretRevealProtector()
    private var activeCount = 0

    func acquire() {
        activeCount += 1
        #if os(macOS)
        if activeCount == 1 {
            for window in NSApp.windows {
                window.sharingType = .none
            }
        }
        #endif
    }

    func release() {
        guard activeCount > 0 else { return }
        activeCount -= 1
        #if os(macOS)
        if activeCount == 0 {
            for window in NSApp.windows {
                window.sharingType = .readOnly
            }
        }
        #endif
    }
}

// MARK: - Shared Helpers

private enum SecretFormatting {
    static func jsonString(fields: [SecretField], values: [String: String]) -> String {
        var dict: [String: String] = [:]
        for field in fields {
            dict[field.key] = values[field.key] ?? ""
        }
        for (key, value) in values where dict[key] == nil {
            dict[key] = value
        }
        guard let data = try? JSONSerialization.data(withJSONObject: dict, options: [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]),
              let text = String(data: data, encoding: .utf8)
        else { return "{}" }
        return text
    }

    static func countdown(_ seconds: Int) -> String {
        let clamped = max(0, seconds)
        return String(format: "%d:%02d", clamped / 60, clamped % 60)
    }

    static func shortClock(_ timestampMs: Int?) -> String {
        guard let timestampMs, timestampMs > 0 else { return "" }
        let date = Date(timeIntervalSince1970: Double(timestampMs) / 1000)
        let f = DateFormatter()
        f.dateFormat = "HH:mm"
        return f.string(from: date)
    }

    static func relative(_ timestampMs: Int?) -> String {
        guard let timestampMs, timestampMs > 0 else { return "尚未使用" }
        let diff = Int(Date().timeIntervalSince1970 * 1000) - timestampMs
        if diff < 60_000 { return "刚刚" }
        if diff < 3_600_000 { return "\(diff / 60_000) 分钟前" }
        if diff < 86_400_000 { return "\(diff / 3_600_000) 小时前" }
        let days = diff / 86_400_000
        if days < 30 { return "\(days) 天前" }
        let date = Date(timeIntervalSince1970: Double(timestampMs) / 1000)
        let f = DateFormatter()
        f.dateFormat = "yyyy/M/d"
        return f.string(from: date)
    }

    static func eventTime(_ timestampMs: Int) -> String {
        let date = Date(timeIntervalSince1970: Double(timestampMs) / 1000)
        let f = DateFormatter()
        f.dateFormat = "M/d HH:mm"
        return f.string(from: date)
    }

    static func actionLabel(_ action: String) -> String {
        switch action {
        case "create": "创建"
        case "update": "更新"
        case "rename": "改名"
        case "use": "使用"
        case "reveal": "查看"
        case "delete": "删除"
        case "restore": "恢复"
        case "purge": "彻底清理"
        default: action
        }
    }

    static func actorLabel(_ actor: String) -> String {
        if actor.hasPrefix("user:") { return "本人" }
        if actor.hasPrefix("bot:") { return "助手 \(actor.dropFirst(4).prefix(6))" }
        if actor.hasPrefix("cli-session:") { return "NexAgent" }
        return actor
    }

    static func validateFill(card: SecretCardView, values: [String: String]) -> [String: String] {
        var errors: [String: String] = [:]
        for field in card.form.fields {
            let trimmed = (values[field.key] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty {
                if field.required == true && !card.update {
                    errors[field.key] = "请填写「\(field.label)」"
                }
                continue
            }
            if field.type == .email {
                if !trimmed.contains("@") || trimmed.rangeOfCharacter(from: .whitespacesAndNewlines) != nil {
                    errors[field.key] = "「\(field.label)」不是有效的邮箱地址"
                }
            } else if field.type == .url {
                guard let url = URL(string: trimmed),
                      let scheme = url.scheme?.lowercased(),
                      scheme == "http" || scheme == "https",
                      url.host?.isEmpty == false
                else {
                    errors[field.key] = "「\(field.label)」须为 http 或 https 地址"
                    continue
                }
            }
        }
        return errors
    }
}

// MARK: - Unified Secret Card Panel (Chat + NexAgent + Settings)

struct SecretCardPanel: View {
    let card: SecretCardView
    let client: CoreClient
    var compact: Bool = false
    var autoReveal: Bool = false
    var inSheet: Bool = false
    var onChanged: (() -> Void)? = nil
    var onBurned: (() -> Void)? = nil
    var onOpenVault: ((String?) -> Void)? = nil
    var onInputFocusChange: ((Bool) -> Void)? = nil

    var body: some View {
        switch card.kind {
        case .fill:
            SecretFillCardView(
                card: card,
                client: client,
                compact: compact,
                onChanged: onChanged,
                onOpenVault: onOpenVault,
                onInputFocusChange: onInputFocusChange
            )
        case .reveal:
            SecretRevealCardView(
                card: card,
                client: client,
                compact: compact,
                autoReveal: autoReveal,
                inSheet: inSheet,
                onChanged: onChanged,
                onBurned: onBurned
            )
        }
    }
}

// MARK: - Fill Card

struct SecretFillCardView: View {
    let card: SecretCardView
    let client: CoreClient
    var compact: Bool = false
    var onChanged: (() -> Void)? = nil
    var onOpenVault: ((String?) -> Void)? = nil
    var onInputFocusChange: ((Bool) -> Void)? = nil

    @State private var status: SecretRequestStatus
    @State private var savedItemID: String?
    @State private var values: [String: String]
    @State private var visibleKeys: Set<String> = []
    @State private var fieldErrors: [String: String] = [:]
    @State private var errorMessage: String?
    @State private var submitting = false
    @FocusState private var focusedFieldKey: String?
    @State private var multilineFocused = false

    init(
        card: SecretCardView,
        client: CoreClient,
        compact: Bool = false,
        onChanged: (() -> Void)? = nil,
        onOpenVault: ((String?) -> Void)? = nil,
        onInputFocusChange: ((Bool) -> Void)? = nil
    ) {
        self.card = card
        self.client = client
        self.compact = compact
        self.onChanged = onChanged
        self.onOpenVault = onOpenVault
        self.onInputFocusChange = onInputFocusChange
        _status = State(initialValue: card.status)
        _savedItemID = State(initialValue: card.itemId)
        var initial: [String: String] = [:]
        for field in card.form.fields {
            initial[field.key] = card.update ? "" : (field.default ?? "")
        }
        _values = State(initialValue: initial)
    }

    private var hasInputFocus: Bool { focusedFieldKey != nil || multilineFocused }

    private var collapsedStatusText: String? {
        switch status {
        case .provided: "已保存"
        case .dismissed: "已取消"
        case .superseded: "已替换"
        case .expired: "已过期"
        case .pending, .revealed: nil
        }
    }

    var body: some View {
        Group {
            if let doneText = collapsedStatusText {
                if status == .provided, let onOpenVault {
                    Button { onOpenVault(savedItemID ?? card.itemId) } label: {
                        collapsedRow(doneText, showChevron: true)
                    }
                    .buttonStyle(.plain)
                } else {
                    collapsedRow(doneText, showChevron: false)
                }
            } else {
                formCard
            }
        }
        .onChange(of: card.status) { _, newStatus in
            status = newStatus
            if newStatus != .pending {
                focusedFieldKey = nil
                multilineFocused = false
                onInputFocusChange?(false)
                clearSensitiveState()
            }
        }
        .onChange(of: card.itemId) { _, newItemID in
            if let newItemID { savedItemID = newItemID }
        }
        .onChange(of: hasInputFocus) { _, focused in
            onInputFocusChange?(focused)
        }
        .onDisappear {
            onInputFocusChange?(false)
            clearSensitiveState()
        }
    }

    private func collapsedRow(_ label: String, showChevron: Bool) -> some View {
        HStack(spacing: 6) {
            Image(systemName: "key.fill")
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(Theme.brand)
            Text(card.scene)
                .font(Theme.font(12.5, weight: .semibold))
                .foregroundStyle(Theme.foreground)
                .lineLimit(1)
            Text("· \(label)")
                .font(Theme.font(12))
                .foregroundStyle(Theme.muted)
            if showChevron {
                Image(systemName: "chevron.right")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(Theme.muted)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.border))
        .contentShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    private var formCard: some View {
        VStack(alignment: .leading, spacing: compact ? 10 : 12) {
            HStack(spacing: 6) {
                Image(systemName: "key.fill")
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(Theme.brand)
                Text(card.scene)
                    .font(Theme.font(13.5, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
                if card.update {
                    Text("更新")
                        .font(Theme.font(10.5, weight: .medium))
                        .foregroundStyle(Theme.brandInk)
                        .padding(.horizontal, 7)
                        .padding(.vertical, 2)
                        .background(Theme.brandSoft, in: Capsule())
                }
                Spacer(minLength: 0)
            }

            VStack(alignment: .leading, spacing: 10) {
                ForEach(card.form.fields) { field in
                    fieldInput(field)
                }
            }

            if let errorMessage, !errorMessage.isEmpty {
                Text(errorMessage)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.danger)
            }

            HStack(spacing: 8) {
                Button(submitting ? "保存中…" : "保存") { submit() }
                    .buttonStyle(ConversationActionButtonStyle(tone: .dark, size: .compact))
                Button("取消") { dismiss() }
                    .buttonStyle(ConversationActionButtonStyle(tone: .light, size: .compact))
                if submitting {
                    ProgressView().controlSize(.small)
                }
            }
            .disabled(submitting)
        }
        .padding(compact ? 12 : 14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.borderStrong))
    }

    @ViewBuilder
    private func fieldInput(_ field: SecretField) -> some View {
        let placeholder = card.update ? "不修改" : (field.placeholder ?? "")
        let isShown = visibleKeys.contains(field.key)
        let binding = Binding<String>(
            get: { values[field.key] ?? "" },
            set: { newValue in
                values[field.key] = newValue
                fieldErrors.removeValue(forKey: field.key)
            }
        )

        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 3) {
                Text(field.label)
                    .font(Theme.font(12, weight: .medium))
                    .foregroundStyle(Theme.foreground)
                if field.required == true && !card.update {
                    Text("*").font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.danger)
                }
            }

            switch field.type {
            case .password:
                HStack(spacing: 6) {
                    Group {
                        if isShown {
                            TextField(placeholder, text: binding)
                                .focused($focusedFieldKey, equals: field.key)
                        } else {
                            SecureField(placeholder, text: binding)
                                .focused($focusedFieldKey, equals: field.key)
                        }
                    }
                    .textFieldStyle(.plain)
                    .font(.system(size: 13, design: .monospaced))
                    #if os(iOS)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    #endif
                    Button { toggleVisibility(field.key) } label: {
                        Image(systemName: isShown ? "eye.slash" : "eye")
                            .font(.system(size: 12))
                            .foregroundStyle(Theme.muted)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(isShown ? "隐藏\(field.label)" : "显示\(field.label)")
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 7)
                .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.border))

            case .multiline:
                SecretMultilineEditor(
                    text: binding,
                    placeholder: placeholder.isEmpty ? "多行密钥内容" : placeholder,
                    fieldLabel: field.label,
                    isShown: isShown,
                    onToggleShown: { toggleVisibility(field.key) },
                    onFocusChange: { multilineFocused = $0 }
                )

            case .text, .email, .url:
                TextField(placeholder, text: binding)
                    .focused($focusedFieldKey, equals: field.key)
                    .textFieldStyle(.plain)
                    .font(Theme.font(13))
                    #if os(iOS)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .keyboardType(field.type == .email ? .emailAddress : field.type == .url ? .URL : .default)
                    #endif
                    .padding(.horizontal, 10)
                    .padding(.vertical, 7)
                    .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.border))
            }

            if let fieldError = fieldErrors[field.key] {
                Text(fieldError)
                    .font(Theme.font(11))
                    .foregroundStyle(Theme.danger)
            }
        }
    }

    private func toggleVisibility(_ key: String) {
        if visibleKeys.contains(key) {
            visibleKeys.remove(key)
        } else {
            visibleKeys.insert(key)
        }
    }

    private func clearSensitiveState() {
        values.removeAll()
        visibleKeys.removeAll()
        fieldErrors.removeAll()
    }

    private func submit() {
        guard !submitting else { return }
        errorMessage = nil
        let errors = SecretFormatting.validateFill(card: card, values: values)
        fieldErrors = errors
        guard errors.isEmpty else { return }

        var payload: [String: String] = [:]
        for field in card.form.fields {
            let value = values[field.key] ?? ""
            if card.update && value.isEmpty { continue }
            payload[field.key] = value
        }

        submitting = true
        Task {
            do {
                let submitted = try await client.submitSecretRequest(requestId: card.requestId, values: payload)
                focusedFieldKey = nil
                multilineFocused = false
                onInputFocusChange?(false)
                clearSensitiveState()
                savedItemID = submitted.itemId
                status = .provided
                onChanged?()
            } catch {
                let err = CoreError.wrap(error)
                errorMessage = err.message
                if err.status == 409 && err.message.contains("过期") {
                    clearSensitiveState()
                    status = .expired
                }
            }
            submitting = false
        }
    }

    private func dismiss() {
        guard !submitting else { return }
        errorMessage = nil
        submitting = true
        Task {
            do {
                try await client.dismissSecretRequest(requestId: card.requestId)
                focusedFieldKey = nil
                multilineFocused = false
                onInputFocusChange?(false)
                clearSensitiveState()
                status = .dismissed
                onChanged?()
            } catch {
                let err = CoreError.wrap(error)
                errorMessage = err.message
                if err.status == 409 && err.message.contains("过期") {
                    clearSensitiveState()
                    status = .expired
                }
            }
            submitting = false
        }
    }
}

// MARK: - Reveal Card (30s Self-Destruct)

struct SecretRevealCardView: View {
    private struct RevealedState {
        var values: [String: String]
        var expiresAt: Date
        var revealedAtMs: Int
    }

    let card: SecretCardView
    let client: CoreClient
    var compact: Bool = false
    var autoReveal: Bool = false
    var inSheet: Bool = false
    var onChanged: (() -> Void)? = nil
    var onBurned: (() -> Void)? = nil

    @Environment(\.scenePhase) private var scenePhase
    @State private var status: SecretRequestStatus
    @State private var revealed: RevealedState?
    @State private var remainingSeconds = 30
    @State private var burnedAtMs: Int?
    @State private var otherDeviceNotice: String?
    @State private var copiedKey: String?
    @State private var loading = false
    @State private var errorMessage: String?
    @State private var holdingProtection = false
    @State private var countdownTask: Task<Void, Never>?
    @State private var copyFeedbackTask: Task<Void, Never>?
    @State private var autoTriggered = false
    @State private var revealGuard = SecretRevealGuard()
    @State private var isMounted = true

    private static let copyAllJSONKey = "__all_json__"

    init(
        card: SecretCardView,
        client: CoreClient,
        compact: Bool = false,
        autoReveal: Bool = false,
        inSheet: Bool = false,
        onChanged: (() -> Void)? = nil,
        onBurned: (() -> Void)? = nil
    ) {
        self.card = card
        self.client = client
        self.compact = compact
        self.autoReveal = autoReveal
        self.inSheet = inSheet
        self.onChanged = onChanged
        self.onBurned = onBurned
        _status = State(initialValue: card.status)
        _burnedAtMs = State(initialValue: card.decidedAt)
    }

    var body: some View {
        Group {
            if let revealed {
                openCard(revealed)
                    #if os(iOS)
                    .redacted(reason: scenePhase == .active ? [] : .placeholder)
                    #endif
            } else if status == .revealed {
                collapsedRow(revealedCollapsedText)
            } else if status != .pending {
                collapsedRow(nonPendingStatusText)
            } else {
                pendingCard
            }
        }
        .onChange(of: card.status) { _, newStatus in
            if revealed == nil && newStatus != .pending {
                status = newStatus
                if let decidedAt = card.decidedAt { burnedAtMs = decidedAt }
            }
        }
        #if os(iOS)
        .onChange(of: scenePhase) { _, phase in
            if phase != .active {
                invalidateAndBurn()
            }
        }
        #else
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didResignActiveNotification)) { _ in
            invalidateAndBurn()
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didHideNotification)) { _ in
            invalidateAndBurn()
        }
        .onReceive(NSWorkspace.shared.notificationCenter.publisher(for: NSWorkspace.screensDidSleepNotification)) { _ in
            invalidateAndBurn()
        }
        #endif
        .onAppear {
            isMounted = true
        }
        .task {
            if autoReveal && !autoTriggered && status == .pending && revealed == nil {
                autoTriggered = true
                await performReveal()
            }
        }
        .onDisappear {
            isMounted = false
            revealGuard.invalidate()
            countdownTask?.cancel()
            copyFeedbackTask?.cancel()
            if revealed != nil {
                revealed = nil
                copiedKey = nil
            }
            releaseProtectionIfNeeded()
        }
    }

    private var revealedCollapsedText: String {
        if let otherDeviceNotice { return otherDeviceNotice }
        if burnedAtMs == nil, let device = card.decidedDevice, !device.isEmpty {
            return "已在 \(device) 查看"
        }
        let clock = SecretFormatting.shortClock(burnedAtMs)
        return clock.isEmpty ? "已查看 · 已焚毁" : "已查看 \(clock) · 已焚毁"
    }

    private var nonPendingStatusText: String {
        switch status {
        case .expired: "已过期"
        case .dismissed: "已取消"
        case .superseded: "已替换"
        default: "已关闭"
        }
    }

    private func collapsedRow(_ label: String) -> some View {
        HStack(spacing: 6) {
            Image(systemName: "key.fill")
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(Theme.brand)
            Text(card.scene)
                .font(Theme.font(12.5, weight: .semibold))
                .foregroundStyle(Theme.foreground)
                .lineLimit(1)
            Text("· \(label)")
                .font(Theme.font(12))
                .foregroundStyle(Theme.muted)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.border))
    }

    private var pendingCard: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 6) {
                Image(systemName: "key.fill")
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(Theme.brand)
                Text(card.scene)
                    .font(Theme.font(13.5, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
                Spacer(minLength: 4)
            }

            let labels = card.form.fields.map(\.label).joined(separator: " · ")
            if !labels.isEmpty {
                Text(labels)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.muted)
            }

            if let errorMessage, !errorMessage.isEmpty {
                Text(errorMessage)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.danger)
            }

            HStack(spacing: 8) {
                Button(loading ? "读取中…" : "查看") {
                    Task { await performReveal() }
                }
                .buttonStyle(ConversationActionButtonStyle(tone: .dark, size: .compact))
                .disabled(loading)
                if inSheet {
                    Button("关闭") { burn() }
                        .buttonStyle(ConversationActionButtonStyle(tone: .light, size: .compact))
                }
                if loading { ProgressView().controlSize(.small) }
            }
        }
        .padding(inSheet ? 0 : (compact ? 12 : 14))
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(inSheet ? Color.clear : Theme.card, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay {
            if !inSheet {
                RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.borderStrong)
            }
        }
    }

    private func openCard(_ state: RevealedState) -> some View {
        let copiedAll = copiedKey == Self.copyAllJSONKey
        return VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 10) {
                Image(systemName: "key.fill")
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(Theme.muted)
                    .frame(width: 30, height: 30)
                    .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                Text(card.scene)
                    .font(Theme.font(inSheet ? 15.5 : 13.5, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
                    .lineLimit(2)
                Spacer(minLength: 4)
                Text(SecretFormatting.countdown(remainingSeconds))
                    .font(.system(size: 11.5, weight: .semibold, design: .monospaced))
                    .foregroundStyle(Theme.approval)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                    .background(Theme.approvalSoft, in: Capsule())
                if !inSheet {
                    Button("隐藏") { burn() }
                        .font(Theme.font(12, weight: .medium))
                        .foregroundStyle(Theme.muted)
                        .buttonStyle(.plain)
                }
            }

            VStack(alignment: .leading, spacing: 8) {
                ForEach(card.form.fields) { field in
                    let val = state.values[field.key] ?? ""
                    let showKey = !field.key.isEmpty && field.key != field.label
                    VStack(alignment: .leading, spacing: 5) {
                        HStack(spacing: 6) {
                            Text(field.label)
                                .font(Theme.font(12, weight: .medium))
                                .foregroundStyle(Theme.muted)
                            if showKey {
                                Text(field.key)
                                    .font(.system(size: 11, design: .monospaced))
                                    .foregroundStyle(Theme.muted.opacity(0.75))
                                    .lineLimit(1)
                            }
                            Spacer(minLength: 4)
                            if !val.isEmpty {
                                Button { copy(key: field.key, value: val) } label: {
                                    HStack(spacing: 3) {
                                        Image(systemName: copiedKey == field.key ? "checkmark" : "doc.on.doc")
                                            .font(.system(size: 10.5))
                                        Text(copiedKey == field.key ? "已复制" : "复制")
                                            .font(Theme.font(11.5, weight: .medium))
                                    }
                                    .foregroundStyle(copiedKey == field.key ? Theme.success : Theme.foreground)
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 4)
                                    .background(Theme.card, in: Capsule())
                                }
                                .buttonStyle(.plain)
                            }
                        }
                        Text(val.isEmpty ? "（空）" : val)
                            .font(.system(size: 12.5, design: .monospaced))
                            .foregroundStyle(Theme.foreground)
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 10)
                    .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                }
            }

            HStack(spacing: 8) {
                Button {
                    let json = SecretFormatting.jsonString(fields: card.form.fields, values: state.values)
                    copy(key: Self.copyAllJSONKey, value: json)
                } label: {
                    HStack(spacing: 5) {
                        Image(systemName: copiedAll ? "checkmark" : "doc.on.doc")
                            .font(.system(size: 12, weight: .medium))
                        Text(copiedAll ? "已复制 JSON" : "复制 JSON")
                            .font(Theme.font(13, weight: .medium))
                    }
                    .foregroundStyle(copiedAll ? Theme.onSuccess : Theme.primaryForeground)
                    .frame(maxWidth: .infinity, minHeight: 38)
                    .background(copiedAll ? Theme.success : Theme.primary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                }
                .buttonStyle(.plain)

                if inSheet {
                    Button { burn() } label: {
                        Text("关闭")
                            .font(Theme.font(13, weight: .medium))
                            .foregroundStyle(Theme.foreground)
                            .padding(.horizontal, 18)
                            .frame(minHeight: 38)
                            .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                            .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                    }
                    .buttonStyle(.plain)
                }
            }
        }
        .padding(inSheet ? 0 : (compact ? 12 : 14))
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(inSheet ? Color.clear : Theme.card, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay {
            if !inSheet {
                RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.approval.opacity(0.6))
            }
        }
    }

    private var isAppForeground: Bool {
        #if os(iOS)
        return scenePhase == .active
        #else
        return NSApplication.shared.isActive && !NSApplication.shared.isHidden
        #endif
    }

    private func invalidateAndBurn() {
        revealGuard.invalidate()
        if revealed != nil {
            burn()
        }
    }

    private func performReveal() async {
        guard !loading, revealed == nil else { return }
        guard let token = revealGuard.begin(isForeground: isAppForeground) else { return }
        errorMessage = nil
        loading = true
        defer { loading = false }

        do {
            let result = try await client.revealSecretRequest(requestId: card.requestId)
            guard isMounted && revealGuard.canDisplay(token: token, isForeground: isAppForeground) else {
                burnedAtMs = result.revealedAt
                status = .revealed
                revealed = nil
                copiedKey = nil
                onChanged?()
                onBurned?()
                return
            }
            let ttlMs = result.ttlMs > 0 ? result.ttlMs : 30_000
            let expiresAt = Date().addingTimeInterval(Double(ttlMs) / 1000)
            remainingSeconds = Int(ceil(Double(ttlMs) / 1000))
            revealed = RevealedState(values: result.values, expiresAt: expiresAt, revealedAtMs: result.revealedAt)
            acquireProtectionIfNeeded()
            startCountdown(until: expiresAt)
            onChanged?()
        } catch {
            guard isMounted else { return }
            let err = CoreError.wrap(error)
            if err.status == 409 {
                if err.message.contains("过期") {
                    status = .expired
                } else {
                    otherDeviceNotice = err.message
                    status = .revealed
                }
                onChanged?()
            } else {
                errorMessage = err.message
            }
        }
    }

    private func startCountdown(until expiresAt: Date) {
        countdownTask?.cancel()
        countdownTask = Task { @MainActor in
            while !Task.isCancelled {
                let left = expiresAt.timeIntervalSinceNow
                if left <= 0 {
                    burn()
                    return
                }
                remainingSeconds = max(1, Int(ceil(left)))
                try? await Task.sleep(for: .milliseconds(250))
            }
        }
    }

    private func burn() {
        countdownTask?.cancel()
        countdownTask = nil
        if let current = revealed {
            burnedAtMs = current.revealedAtMs
            status = .revealed
            revealed = nil
        }
        copiedKey = nil
        releaseProtectionIfNeeded()
        onBurned?()
    }

    private func acquireProtectionIfNeeded() {
        guard !holdingProtection else { return }
        holdingProtection = true
        SecretRevealProtector.shared.acquire()
    }

    private func releaseProtectionIfNeeded() {
        guard holdingProtection else { return }
        holdingProtection = false
        SecretRevealProtector.shared.release()
    }

    private func copy(key: String, value: String) {
        SecretPasteboard.copySensitive(value)
        copiedKey = key
        copyFeedbackTask?.cancel()
        copyFeedbackTask = Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(1800))
            if !Task.isCancelled && copiedKey == key {
                copiedKey = nil
            }
        }
    }
}

// MARK: - Settings › 密钥 Management View (Shared macOS & iOS)

struct SecretsManagementView: View {
    let workspace: WorkspaceStore
    var active: Bool = true
    var focusItemID: String? = nil
    var focusNonce: Int = 0

    @State private var query = ""
    @State private var items: [SecretItemSummary] = []
    @State private var deleted: [SecretItemSummary] = []
    @State private var loading = false
    @State private var errorMessage: String?
    @State private var showDeleted = false
    @State private var expandedID: String?
    @State private var handledFocusNonce = 0
    private enum EventState {
        case loading
        case failed(String)
        case loaded([SecretEventView])
    }
    @State private var eventsByID: [String: EventState] = [:]
    @State private var revealedCard: SecretCardView?
    @State private var revealingID: String?
    @State private var copyingID: String?
    @State private var copiedID: String?
    @State private var copyFeedbackTask: Task<Void, Never>?
    @State private var editingItem: SecretItemSummary?
    @State private var pendingDelete: SecretItemSummary?
    @State private var searchTask: Task<Void, Never>?

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            #if os(macOS)
            VStack(alignment: .leading, spacing: 8) {
                Text("密钥").font(Theme.font(20, weight: .semibold))
                Rectangle().fill(Theme.border).frame(height: 1).padding(.top, 8)
            }
            #endif

            HStack(spacing: 10) {
                HStack(spacing: 6) {
                    Image(systemName: "magnifyingglass")
                        .font(.system(size: 12.5))
                        .foregroundStyle(Theme.muted)
                    TextField("搜索场景或字段", text: $query)
                        .textFieldStyle(.plain)
                        .font(Theme.font(13))
                        #if os(iOS)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        #endif
                    if !query.isEmpty {
                        Button { query = "" } label: {
                            Image(systemName: "xmark.circle.fill")
                                .font(.system(size: 12))
                                .foregroundStyle(Theme.muted)
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
                .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.border))

                Text("\(items.count) 条")
                    .font(Theme.font(12))
                    .foregroundStyle(Theme.muted)
            }

            if let errorMessage, !errorMessage.isEmpty {
                Text(errorMessage)
                    .font(Theme.font(12))
                    .foregroundStyle(Theme.danger)
            }

            if loading && items.isEmpty {
                ProgressView().controlSize(.small)
            } else if items.isEmpty {
                Text(query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "暂无密钥" : "无匹配结果")
                    .font(Theme.font(13))
                    .foregroundStyle(Theme.muted)
                    .padding(.vertical, 8)
            } else {
                VStack(spacing: 0) {
                    ForEach(Array(items.enumerated()), id: \.element.id) { index, item in
                        if index > 0 {
                            Divider().overlay(Theme.hairline).padding(.horizontal, 14)
                        }
                        secretItemRow(item)
                    }
                }
                .background(Theme.card, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(Theme.borderStrong, lineWidth: 0.5))
            }

            if !deleted.isEmpty {
                VStack(alignment: .leading, spacing: 8) {
                    Button { withAnimation(.easeOut(duration: 0.15)) { showDeleted.toggle() } } label: {
                        HStack(spacing: 6) {
                            Image(systemName: showDeleted ? "chevron.down" : "chevron.right")
                                .font(.system(size: 10, weight: .semibold))
                            Text("最近删除（\(deleted.count)）")
                                .font(Theme.font(12.5, weight: .medium))
                        }
                        .foregroundStyle(Theme.muted)
                    }
                    .buttonStyle(.plain)

                    if showDeleted {
                        VStack(spacing: 8) {
                            ForEach(deleted) { item in
                                HStack(spacing: 10) {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(item.scene)
                                            .font(Theme.font(13, weight: .medium))
                                            .foregroundStyle(Theme.foreground)
                                        Text(item.form.fields.map(\.label).joined(separator: " · "))
                                            .font(Theme.font(11.5))
                                            .foregroundStyle(Theme.muted)
                                    }
                                    Spacer(minLength: 8)
                                    Button("恢复") { restore(item) }
                                        .font(Theme.font(12, weight: .medium))
                                        .foregroundStyle(Theme.brandInk)
                                        .padding(.horizontal, 10)
                                        .padding(.vertical, 5)
                                        .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                        .buttonStyle(.plain)
                                }
                                .padding(12)
                                .background(Theme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.border))
                            }
                        }
                    }
                }
                .padding(.top, 4)
            }
        }
        .onChange(of: active, initial: true) { _, isActive in
            if isActive {
                let targetQuery = (focusNonce > 0 && focusNonce != handledFocusNonce && focusItemID != nil) ? "" : query
                if query != targetQuery { query = targetQuery }
                Task { await load(targetQuery) }
            } else {
                revealedCard = nil
            }
        }
        .onChange(of: focusNonce) { _, nextNonce in
            guard active, nextNonce > 0, nextNonce != handledFocusNonce, focusItemID != nil else { return }
            if !query.isEmpty { query = "" }
            Task { await load("") }
        }
        .onDisappear {
            copyFeedbackTask?.cancel()
            revealedCard = nil
        }
        .onChange(of: query) { _, newValue in
            guard active else { return }
            searchTask?.cancel()
            searchTask = Task { @MainActor in
                try? await Task.sleep(for: .milliseconds(150))
                guard !Task.isCancelled else { return }
                await load(newValue)
            }
        }
        .sheet(item: $revealedCard) { card in
            ScrollView {
                SecretRevealCardView(
                    card: card,
                    client: workspace.client,
                    compact: false,
                    autoReveal: true,
                    inSheet: true,
                    onBurned: { revealedCard = nil }
                )
                .padding(20)
            }
            .background(Theme.card)
            #if os(iOS)
            .presentationDetents([.medium, .large])
            .presentationDragIndicator(.visible)
            #else
            .frame(minWidth: 420, idealWidth: 460, minHeight: 280)
            #endif
        }
        .sheet(item: $editingItem) { item in
            SecretEditSheet(item: item, workspace: workspace) {
                editingItem = nil
                Task { await load(query) }
            } onCancel: {
                editingItem = nil
            }
        }
        .confirmationDialog(
            "删除密钥？",
            isPresented: Binding(get: { pendingDelete != nil }, set: { if !$0 { pendingDelete = nil } }),
            titleVisibility: .visible,
            presenting: pendingDelete
        ) { item in
            Button("删除「\(item.scene)」", role: .destructive) {
                pendingDelete = nil
                delete(item)
            }
            Button("取消", role: .cancel) { pendingDelete = nil }
        } message: { item in
            Text("「\(item.scene)」将移入最近删除，30 天内可恢复。")
        }
    }

    private func secretItemRow(_ item: SecretItemSummary) -> some View {
        let isExpanded = expandedID == item.id
        let isCopied = copiedID == item.id
        let timeLabel = item.lastUsedAt != nil
            ? "最近使用 \(SecretFormatting.relative(item.lastUsedAt))"
            : "更新于 \(SecretFormatting.relative(item.updatedAt))"
        return VStack(alignment: .leading, spacing: 10) {
            Button { toggleDetail(item) } label: {
                HStack(spacing: 12) {
                    Image(systemName: "key")
                        .font(.system(size: 15, weight: .medium))
                        .foregroundStyle(Theme.muted)
                        .frame(width: 36, height: 36)
                        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    VStack(alignment: .leading, spacing: 2) {
                        Text(item.scene)
                            .font(Theme.font(14.5, weight: .semibold))
                            .foregroundStyle(Theme.foreground)
                            .lineLimit(2)
                        Text(timeLabel)
                            .font(Theme.font(12).monospacedDigit())
                            .foregroundStyle(Theme.muted)
                            .lineLimit(1)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    Image(systemName: "chevron.right")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(Theme.muted.opacity(0.65))
                        .rotationEffect(.degrees(isExpanded ? 90 : 0))
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            HStack(spacing: 6) {
                smallActionButton(revealingID == item.id ? "读取中…" : "查看", symbol: "eye") {
                    reveal(item)
                }
                .disabled(revealingID == item.id)
                smallActionButton(
                    isCopied ? "已复制" : (copyingID == item.id ? "复制中…" : "复制"),
                    symbol: isCopied ? "checkmark" : "doc.on.doc",
                    success: isCopied
                ) {
                    copyAllJSON(item)
                }
                .disabled(copyingID == item.id)
                smallActionButton("编辑", symbol: "pencil") { editingItem = item }
                Spacer(minLength: 4)
                smallActionButton("删除", symbol: "trash", danger: true) { pendingDelete = item }
            }

            if isExpanded {
                VStack(alignment: .leading, spacing: 6) {
                    switch eventsByID[item.id] ?? .loading {
                    case .loading:
                        ProgressView().controlSize(.small)
                    case .failed(let message):
                        HStack(spacing: 8) {
                            Text(message).foregroundStyle(Theme.danger)
                            Button { loadEvents(item.id) } label: {
                                Text("重试").foregroundStyle(Theme.brand).chatHitTarget()
                            }.buttonStyle(.plain)
                        }.font(Theme.font(12))
                    case .loaded(let events) where events.isEmpty:
                        Text("暂无使用记录").font(Theme.font(12)).foregroundStyle(Theme.muted)
                    case .loaded(let events):
                        ForEach(events) { ev in
                            HStack(spacing: 8) {
                                Text(SecretFormatting.eventTime(ev.createdAt))
                                    .font(.system(size: 12, design: .monospaced))
                                    .foregroundStyle(Theme.muted)
                                Text(SecretFormatting.actionLabel(ev.action))
                                    .font(Theme.font(12, weight: .medium))
                                    .foregroundStyle(Theme.foreground)
                                Text(SecretFormatting.actorLabel(ev.actor))
                                    .font(Theme.font(12))
                                    .foregroundStyle(Theme.muted)
                                if let sink = ev.sink, !sink.isEmpty {
                                    Text(sink)
                                        .font(.system(size: 12, design: .monospaced))
                                        .foregroundStyle(Theme.muted)
                                }
                                Spacer(minLength: 0)
                            }
                        }
                    }
                }
                .padding(.top, 4)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 12)
    }

    private func smallActionButton(_ title: String, symbol: String, danger: Bool = false, success: Bool = false, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 4) {
                Image(systemName: symbol).font(.system(size: 11))
                Text(title).font(Theme.font(12, weight: .medium))
            }
            .foregroundStyle(danger ? Theme.danger : (success ? Theme.success : Theme.foreground))
            .padding(.horizontal, 11)
            .frame(minHeight: 30)
            .background(danger ? Theme.danger.opacity(0.10) : Theme.secondary, in: Capsule())
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
    }

    private func load(_ search: String) async {
        loading = true
        errorMessage = nil
        do {
            let result = try await workspace.listSecrets(query: search)
            items = result.items
            deleted = result.deleted
            if focusNonce > 0, focusNonce != handledFocusNonce, let targetID = focusItemID,
               let target = result.items.first(where: { $0.id == targetID }) {
                handledFocusNonce = focusNonce
                expandedID = target.id
                loadEvents(target.id)
            }
        } catch {
            errorMessage = CoreError.wrap(error).message
        }
        loading = false
    }

    private func reveal(_ item: SecretItemSummary) {
        guard revealingID == nil else { return }
        errorMessage = nil
        revealingID = item.id
        Task {
            defer { revealingID = nil }
            do {
                let ticket = try await workspace.createRevealTicket(id: item.id)
                revealedCard = ticket.card
            } catch {
                errorMessage = CoreError.wrap(error).message
            }
        }
    }

    private func copyAllJSON(_ item: SecretItemSummary) {
        guard copyingID == nil else { return }
        errorMessage = nil
        copyingID = item.id
        Task {
            defer { copyingID = nil }
            do {
                let ticket = try await workspace.createRevealTicket(id: item.id)
                let result = try await workspace.client.revealSecretRequest(requestId: ticket.requestId)
                let json = SecretFormatting.jsonString(fields: result.form.fields, values: result.values)
                SecretPasteboard.copySensitive(json)
                copiedID = item.id
                copyFeedbackTask?.cancel()
                copyFeedbackTask = Task { @MainActor in
                    try? await Task.sleep(for: .milliseconds(1800))
                    if !Task.isCancelled && copiedID == item.id {
                        copiedID = nil
                    }
                }
            } catch {
                errorMessage = CoreError.wrap(error).message
            }
        }
    }

    private func toggleDetail(_ item: SecretItemSummary) {
        if expandedID == item.id {
            expandedID = nil
            return
        }
        expandedID = item.id
        loadEvents(item.id)
    }

    private func loadEvents(_ id: String) {
        if case .loading? = eventsByID[id] { return }
        eventsByID[id] = .loading
        Task {
            do {
                let detail = try await workspace.getSecret(id: id)
                eventsByID[id] = .loaded(detail.events)
            } catch {
                eventsByID[id] = .failed(CoreError.wrap(error).message)
            }
        }
    }

    private func delete(_ item: SecretItemSummary) {
        errorMessage = nil
        Task {
            do {
                _ = try await workspace.deleteSecret(id: item.id, expectedVersion: item.version)
                if revealedCard?.itemId == item.id { revealedCard = nil }
                if expandedID == item.id { expandedID = nil }
                await load(query)
            } catch {
                errorMessage = CoreError.wrap(error).message
            }
        }
    }

    private func restore(_ item: SecretItemSummary) {
        errorMessage = nil
        Task {
            do {
                _ = try await workspace.restoreSecret(id: item.id, expectedVersion: item.version)
                await load(query)
            } catch {
                errorMessage = CoreError.wrap(error).message
            }
        }
    }
}

// MARK: - Edit Sheet

private struct SecretEditSheet: View {
    let item: SecretItemSummary
    let workspace: WorkspaceStore
    let onSaved: () -> Void
    let onCancel: () -> Void

    @State private var scene: String
    @State private var fields: [SecretField]
    @State private var values: [String: String] = [:]
    @State private var visibleKeys: Set<String> = []
    @State private var saving = false
    @State private var errorMessage: String?

    init(item: SecretItemSummary, workspace: WorkspaceStore, onSaved: @escaping () -> Void, onCancel: @escaping () -> Void) {
        self.item = item
        self.workspace = workspace
        self.onSaved = onSaved
        self.onCancel = onCancel
        _scene = State(initialValue: item.scene)
        _fields = State(initialValue: item.form.fields)
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    VStack(alignment: .leading, spacing: 5) {
                        Text("场景").font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.muted)
                        TextField("场景名称", text: $scene)
                            .textFieldStyle(.plain)
                            .font(Theme.font(13.5))
                            .padding(.horizontal, 10)
                            .padding(.vertical, 8)
                            .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }

                    HStack {
                        Text("字段").font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.muted)
                        Spacer()
                        Button { addField() } label: {
                            Label("添加字段", systemImage: "plus")
                                .font(Theme.font(12, weight: .medium))
                        }
                        .disabled(saving || fields.count >= SecretForm.maxFields)
                    }

                    ForEach(Array(fields.enumerated()), id: \.offset) { index, field in
                        VStack(alignment: .leading, spacing: 8) {
                            HStack(spacing: 8) {
                                TextField("字段名", text: Binding(
                                    get: { fields[index].label },
                                    set: { fields[index].label = $0 }
                                ))
                                .textFieldStyle(.plain)
                                .font(Theme.font(13))
                                .padding(.horizontal, 8)
                                .padding(.vertical, 6)
                                .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 7, style: .continuous))

                                Picker("", selection: Binding(
                                    get: { fields[index].type },
                                    set: { fields[index].type = $0 }
                                )) {
                                    ForEach(SecretFieldType.allCases, id: \.self) { type in
                                        Text(type.title).tag(type)
                                    }
                                }
                                .labelsHidden()
                                .frame(width: 112)

                                if fields.count > 1 {
                                    Button {
                                        let removed = fields.remove(at: index)
                                        values.removeValue(forKey: removed.key)
                                    } label: {
                                        Image(systemName: "trash").foregroundStyle(Theme.danger)
                                    }
                                    .buttonStyle(.plain)
                                }
                            }

                            HStack(alignment: field.type == .multiline ? .top : .center, spacing: 8) {
                                TextField("标识", text: Binding(
                                    get: { fields[index].key },
                                    set: { nextKey in
                                        let oldKey = fields[index].key
                                        fields[index].key = nextKey
                                        if let existing = values.removeValue(forKey: oldKey) {
                                            values[nextKey] = existing
                                        }
                                        if visibleKeys.remove(oldKey) != nil {
                                            visibleKeys.insert(nextKey)
                                        }
                                    }
                                ))
                                .textFieldStyle(.plain)
                                .font(.system(size: 12, design: .monospaced))
                                #if os(iOS)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                                #endif
                                .padding(.horizontal, 8)
                                .padding(.vertical, 6)
                                .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                                .frame(maxWidth: 130)

                                if field.type == .multiline {
                                    SecretMultilineEditor(
                                        text: Binding(
                                            get: { values[field.key] ?? "" },
                                            set: { values[field.key] = $0 }
                                        ),
                                        placeholder: "留空不修改",
                                        fieldLabel: field.label,
                                        isShown: visibleKeys.contains(field.key),
                                        onToggleShown: {
                                            if visibleKeys.contains(field.key) {
                                                visibleKeys.remove(field.key)
                                            } else {
                                                visibleKeys.insert(field.key)
                                            }
                                        }
                                    )
                                } else {
                                    Group {
                                        if field.type == .password {
                                            SecureField("留空不修改", text: Binding(
                                                get: { values[field.key] ?? "" },
                                                set: { values[field.key] = $0 }
                                            ))
                                        } else {
                                            TextField("留空不修改", text: Binding(
                                                get: { values[field.key] ?? "" },
                                                set: { values[field.key] = $0 }
                                            ))
                                        }
                                    }
                                    .textFieldStyle(.plain)
                                    .font(.system(size: 12.5, design: .monospaced))
                                    #if os(iOS)
                                    .textInputAutocapitalization(.never)
                                    .autocorrectionDisabled()
                                    #endif
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 6)
                                    .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                                }
                            }
                        }
                        .padding(10)
                        .background(Theme.card, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.border))
                    }

                    if let errorMessage, !errorMessage.isEmpty {
                        Text(errorMessage)
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.danger)
                    }
                }
                .padding(16)
            }
            .navigationTitle("编辑密钥")
            #if os(iOS)
            .navigationBarTitleDisplayMode(.inline)
            #endif
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消") { values.removeAll(); visibleKeys.removeAll(); onCancel() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(saving ? "保存中…" : "保存") { save() }
                        .disabled(saving || scene.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
        }
        #if os(macOS)
        .frame(minWidth: 480, minHeight: 380)
        #endif
        .onDisappear { values.removeAll(); visibleKeys.removeAll() }
    }

    private func addField() {
        guard fields.count < SecretForm.maxFields else { return }
        var index = fields.count + 1
        while fields.contains(where: { $0.key == "field_\(index)" }) { index += 1 }
        fields.append(SecretField(key: "field_\(index)", label: "字段 \(index)", type: .password, required: false))
    }

    private func save() {
        guard !saving else { return }
        errorMessage = nil
        var cleaned: [String: String] = [:]
        for field in fields {
            if let v = values[field.key], !v.isEmpty {
                cleaned[field.key] = v
            }
        }
        saving = true
        Task {
            do {
                _ = try await workspace.patchSecret(
                    id: item.id,
                    expectedVersion: item.version,
                    scene: scene.trimmingCharacters(in: .whitespacesAndNewlines),
                    form: SecretForm(fields: fields),
                    values: cleaned.isEmpty ? nil : cleaned
                )
                values.removeAll()
                onSaved()
            } catch {
                errorMessage = CoreError.wrap(error).message
            }
            saving = false
        }
    }
}

/// Shared masked multiline editor used by both fill cards and settings edit sheet.
/// Keeps a real `TextEditor` active underneath an opaque masked overlay so pasting
/// multiline private keys always preserves newlines without exposing plaintext.
private struct SecretMultilineEditor: View {
    @Binding var text: String
    let placeholder: String
    let fieldLabel: String
    let isShown: Bool
    let onToggleShown: () -> Void
    var onFocusChange: ((Bool) -> Void)? = nil
    @FocusState private var isFocused: Bool

    var body: some View {
        ZStack(alignment: .topTrailing) {
            ZStack(alignment: .topLeading) {
                TextEditor(text: $text)
                    .focused($isFocused)
                    .onChange(of: isFocused) { _, focused in onFocusChange?(focused) }
                    .onDisappear { onFocusChange?(false) }
                    .font(.system(size: 12.5, design: .monospaced))
                    .scrollContentBackground(.hidden)
                    #if os(iOS)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    #endif
                    .padding(.trailing, 26)
                    .padding(6)

                if !isShown {
                    ScrollView {
                        Text(text.isEmpty ? placeholder : SecretMultilineMask.mask(text))
                            .font(.system(size: 12.5, design: .monospaced))
                            .foregroundStyle(text.isEmpty ? Theme.muted : Theme.foreground)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.trailing, 26)
                            .padding(10)
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                    .background(Theme.secondary)
                    .allowsHitTesting(false)
                } else if text.isEmpty {
                    Text(placeholder)
                        .font(.system(size: 12.5, design: .monospaced))
                        .foregroundStyle(Theme.muted)
                        .padding(.trailing, 26)
                        .padding(10)
                        .allowsHitTesting(false)
                }
            }
            .frame(minHeight: 72, maxHeight: 132)
            .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.border))

            Button(action: onToggleShown) {
                Image(systemName: isShown ? "eye.slash" : "eye")
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.muted)
                    .frame(width: 26, height: 26)
                    .contentShape(Rectangle()).hitSlop()
            }
            .buttonStyle(.plain)
            .padding(4)
            .accessibilityLabel(isShown ? "隐藏\(fieldLabel)" : "显示\(fieldLabel)")
        }
    }
}
