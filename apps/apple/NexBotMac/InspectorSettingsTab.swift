import SwiftUI
import NexClientKit

/// Inspector 设置 tab: about (bot身份信息), usage, export and archive.
struct InspectorSettingsTab: View {
    let workspace: WorkspaceStore
    let botID: String
    @State private var exported = false
    @State private var confirmArchive = false
    @State private var error: String?

    var body: some View {
        let usage = workspace.state?.usage(botID: botID)
        VStack(alignment: .leading, spacing: 20) {
            Text("助手设置").font(.system(size: 12, weight: .bold))

            group("名称") {
                NameField(workspace: workspace, botID: botID)
            }

            group("关于") {
                IdentityField(workspace: workspace, botID: botID)
            }

            group("主 Bot") {
                MainBotField(workspace: workspace, botID: botID)
            }

            group("用量") {
                HStack {
                    stat("累计调用", "\(usage?.calls ?? 0) 次")
                    stat("输入 Token", usage?.compactInputTokens ?? "0")
                    stat("输出 Token", usage?.compactOutputTokens ?? "0")
                }
                .fieldCard(padding: 14)
            }

            if let error { Text(error).font(.system(size: 11)).foregroundStyle(Theme.danger).textSelection(.enabled) }

            Hairline()
            HStack {
                if !workspace.conversation(for: botID).messages.isEmpty {
                    Button(action: export) {
                        Text(exported ? "已复制记录" : "导出记录").font(.system(size: 11)).foregroundStyle(Theme.muted).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
                Spacer()
                Button { confirmArchive = true } label: {
                    Text("归档 Agent").font(.system(size: 11)).foregroundStyle(Theme.danger).contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
        .alert("归档这个 Agent？", isPresented: $confirmArchive) {
            Button("取消", role: .cancel) {}.keyboardShortcut(.cancelAction)
            Button("确认", role: .destructive) { archive() }
        } message: { Text("保留消息与记忆，停用例行任务。") }
    }

    private func group<C: View>(_ title: String, @ViewBuilder content: () -> C) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(title).font(.system(size: 12, weight: .semibold))
            content()
        }
    }

    private func stat(_ label: String, _ value: String) -> some View {
        VStack(spacing: 6) {
            Text(label).font(.system(size: 10)).foregroundStyle(Theme.muted)
            Text(value).font(.system(size: 13, weight: .semibold))
        }
        .frame(maxWidth: .infinity)
    }

    private func export() {
        guard let text = workspace.exportTranscript(botID: botID) else { return }
        AgentUI.shared.copyToPasteboard(text)
        exported = true
        Task { try? await Task.sleep(for: .seconds(1.8)); exported = false }
    }

    private func archive() {
        error = nil
        Task {
            do { try await workspace.archiveAgent(botID: botID) } catch { self.error = message(of: error) }
        }
    }
}

fileprivate extension String {
    var nilIfEmpty: String? { isEmpty ? nil : self }
}

/// Inline bot name (web `BotName`): click to rename in place. Return saves, Esc cancels.
private struct NameField: View {
    let workspace: WorkspaceStore
    let botID: String
    @State private var editing = false
    @State private var draft = ""
    @State private var pending = false
    @State private var error: String?
    @FocusState private var focused: Bool

    private var bot: Bot? { workspace.bot(botID) }
    private var currentName: String { bot?.name ?? "" }
    private var trimmed: String { draft.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        Group { if editing { editor } else { display } }
    }

    private var display: some View {
        Button { draft = currentName; error = nil; editing = true } label: {
            Text(currentName)
                .font(.system(size: 12.5, weight: .medium)).foregroundStyle(Theme.foreground)
                .frame(maxWidth: .infinity, alignment: .leading).contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("修改助手名称")
        .fieldCard()
    }

    private var editor: some View {
        VStack(alignment: .leading, spacing: 10) {
            TextField("输入助手名称", text: $draft)
                .textFieldStyle(.plain)
                .font(.system(size: 12.5))
                .focused($focused).disabled(pending)
                .padding(.horizontal, 10).padding(.vertical, 7)
                .background(Theme.background, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.border))
                .accessibilityLabel("助手名称")
                .onSubmit { save() }
                .onKeyPress(.escape) { if !pending { editing = false }; return .handled }
            if let error { Text(error).font(.system(size: 11)).foregroundStyle(Theme.danger).textSelection(.enabled) }
            HStack(spacing: 8) {
                MBButton(title: pending ? "保存中…" : "保存", kind: .primary, busy: pending, enabled: !trimmed.isEmpty, action: save)
                MBButton(title: "取消", enabled: !pending) { editing = false }
            }
        }
        .onAppear { focused = true }
    }

    private func save() {
        guard !pending, !trimmed.isEmpty, let bot else { return }
        pending = true; error = nil
        let nextName = String(trimmed.prefix(80))
        Task {
            defer { pending = false }
            do { try await workspace.updateIdentity(botID: botID, name: nextName, instructions: bot.instructions); editing = false }
            catch { self.error = message(of: error) }
        }
    }
}

/// Inline bot identity (web `BotIdentity`): shows the instructions, click to edit in place. ⌘↩ saves, Esc cancels.
private struct IdentityField: View {
    let workspace: WorkspaceStore
    let botID: String
    @State private var editing = false
    @State private var draft = ""
    @State private var pending = false
    @State private var error: String?
    @FocusState private var focused: Bool

    private var bot: Bot? { workspace.bot(botID) }
    private var text: String { bot?.instructions ?? "" }

    var body: some View {
        Group { if editing { editor } else { display } }
        #if DEBUG
        .task { MBDebug.start() }
        .onReceive(NotificationCenter.default.publisher(for: .mbDebug)) { note in
            guard let cmd = note.mbCommand, cmd.prefix == "id" else { return }
            switch cmd.verb {
            case "edit": draft = text; error = nil; editing = true
            case "fill": draft = cmd.arg
            case "save": save()
            case "cancel": editing = false
            default: break
            }
        }
        #endif
    }

    private var display: some View {
        Button { draft = text; error = nil; editing = true } label: {
            Text(text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "bot身份信息" : text)
                .font(.system(size: 12)).foregroundStyle(Theme.muted).lineSpacing(3)
                .frame(maxWidth: .infinity, alignment: .leading).contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("编辑 bot身份信息")
        .fieldCard()
    }

    private var editor: some View {
        VStack(alignment: .leading, spacing: 10) {
            TextEditor(text: $draft)
                .font(.system(size: 12)).lineSpacing(3).scrollContentBackground(.hidden)
                .focused($focused).disabled(pending)
                .frame(minHeight: 110, maxHeight: 220)
                .padding(.horizontal, 8).padding(.vertical, 6)
                .background(Theme.background, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(alignment: .topLeading) {
                    if draft.isEmpty {
                        Text("填写身份、职责与沟通方式").font(.system(size: 12)).foregroundStyle(Theme.muted.opacity(0.7))
                            .padding(.horizontal, 13).padding(.vertical, 7).allowsHitTesting(false)
                    }
                }
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.border))
                .accessibilityLabel("bot身份信息")
                .onKeyPress(.escape) { if !pending { editing = false }; return .handled }
                .onKeyPress(.return, phases: .down) { press in
                    guard press.modifiers.contains(.command) else { return .ignored }
                    save(); return .handled
                }
            if let error { Text(error).font(.system(size: 11)).foregroundStyle(Theme.danger).textSelection(.enabled) }
            HStack(spacing: 8) {
                MBButton(title: pending ? "保存中…" : "保存", kind: .primary, busy: pending, action: save)
                MBButton(title: "取消", enabled: !pending) { editing = false }
            }
        }
        .onAppear { focused = true }
    }

    private func save() {
        guard !pending, let bot else { return }
        pending = true; error = nil
        Task {
            defer { pending = false }
            do { try await workspace.updateIdentity(botID: botID, name: bot.name, instructions: draft); editing = false }
            catch { self.error = message(of: error) }
        }
    }
}

/// Main Bot toggle in 设置 tab (web `MainAgentField`).
private struct MainBotField: View {
    let workspace: WorkspaceStore
    let botID: String
    @State private var pending = false
    @State private var error: String?

    private var isMain: Bool { workspace.bot(botID)?.isMain == true }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if isMain {
                Text("当前为主 Bot")
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.muted)
            } else {
                MBButton(title: pending ? "设置中…" : "设为主 Bot", busy: pending, enabled: !pending) {
                    promote()
                }
            }
            if let error {
                Text(error)
                    .font(.system(size: 11))
                    .foregroundStyle(Theme.danger)
                    .textSelection(.enabled)
            }
        }
        .fieldCard()
        .onChange(of: botID) { _, _ in
            error = nil
        }
    }

    private func promote() {
        guard !pending else { return }
        pending = true
        error = nil
        Task {
            defer { pending = false }
            do {
                try await workspace.setMainBot(botID: botID)
            } catch {
                self.error = message(of: error)
            }
        }
    }
}
