import SwiftUI
import NexClientKit

private struct LifecyclePreviewRequest: Encodable, Sendable {
    let botId, action, locale: String
    let includeCounts = false
}

private struct LifecyclePreview: Decodable, Sendable {
    let previewId, name: String
    let blocked: Bool
    let blockers: [String]?
    let stoppable: Bool?
}
private struct LifecycleResult: Decodable, Sendable { let status: String }

struct AssistantActionsMenu: View {
    let workspace: WorkspaceStore
    let bot: Bot
    @Environment(\.locale) private var locale
    @State private var preview: LifecyclePreview?
    @State private var deleting = false
    @State private var busy = false
    @State private var confirming = false
    @State private var notice: String?
    @State private var requestID = UUID().uuidString

    private var english: Bool { locale.language.languageCode == "en" }
    private var removeLabel: String { english ? "Delete assistant" : "删除助手" }
    private var resetLabel: String { english ? "Reset memory" : "重置记忆" }
    private var title: String {
        let name = preview?.name ?? bot.name
        if english { return deleting ? "Permanently delete “\(name)”?" : "Reset memory for “\(name)”?" }
        return deleting ? "永久删除『\(name)』？" : "重置『\(name)』的记忆？"
    }
    private var consequence: String {
        if english {
            return deleting
                ? "This deletes the assistant, its conversations and scheduled rules, and unassigns its to-dos. This cannot be undone."
                : "This clears chat history and private memories. Shared memories are kept."
        }
        return deleting
            ? "将删除该助手及其会话和定时规则，解除待办指派。此操作无法撤销。"
            : "将清空聊天记录和私有记忆，共享记忆保留。"
    }

    var body: some View {
        Menu {
            Button(resetLabel) { load(false) }
            Button(removeLabel, role: .destructive) { load(true) }
        } label: {
            Image(systemName: "ellipsis").frame(width: 30, height: 24).contentShape(Rectangle())
        }
        .menuStyle(.borderlessButton)
        #if os(macOS)
        .menuIndicator(.hidden)
        #endif
        .fixedSize().disabled(busy)
        .accessibilityLabel(english ? "Actions for \(bot.name)" : "\(bot.name)的操作")
        .alert(title, isPresented: $confirming, presenting: preview) { ticket in
            Button(english ? "Cancel" : "取消", role: .cancel) {}
            if !ticket.blocked {
                Button(deleting ? removeLabel : resetLabel, role: .destructive) { execute(ticket) }
            } else if ticket.stoppable == true {
                Button(english ? "Stop unfinished work" : "停止未结束工作") { load(deleting, stopFirst: true) }
            }
        } message: { ticket in
            if ticket.blocked {
                let details = (ticket.blockers ?? []).filter { !$0.isEmpty }.joined(separator: english ? " · " : "；")
                let fallback = english ? "Review this assistant’s unfinished work first." : "请先核对该助手的未结束工作。"
                Text(consequence + "\n\n" + (details.isEmpty ? fallback : details))
            } else {
                Text(consequence)
            }
        }
        .alert(english ? "Assistant actions" : "助手操作", isPresented: Binding(get: { notice != nil }, set: { if !$0 { notice = nil } })) {
            Button(english ? "Close" : "关闭") { notice = nil }
        } message: { Text(notice ?? "") }
    }

    private func fetchPreview() async throws -> LifecyclePreview {
        let request = LifecyclePreviewRequest(botId: bot.id, action: deleting ? "delete" : "reset_memory", locale: english ? "en" : "zh")
        return try await workspace.client.post("/api/bots/lifecycle/preview", body: request)
    }

    private func present(_ ticket: LifecyclePreview) {
        preview = ticket
        requestID = UUID().uuidString
        confirming = true
    }

    private func load(_ remove: Bool, stopFirst: Bool = false) {
        guard !busy else { return }
        deleting = remove
        busy = true
        Task {
            defer { busy = false }
            do {
                if stopFirst { try await workspace.stopAll(botID: bot.id) }
                var ticket = try await fetchPreview()
                if stopFirst {
                    for _ in 1..<8 {
                        guard ticket.blocked else { break }
                        try await Task.sleep(for: .milliseconds(250))
                        ticket = try await fetchPreview()
                    }
                }
                present(ticket)
            } catch { notice = error.localizedDescription }
        }
    }

    private func execute(_ ticket: LifecyclePreview) {
        guard !busy, !ticket.blocked else { return }
        busy = true
        Task {
            defer { busy = false }
            do {
                let _: LifecycleResult = try await workspace.client.post("/api/bots/lifecycle/execute", body: ["requestId": requestID, "previewId": ticket.previewId])
                await workspace.refresh()
            } catch let failure as CoreError where failure.kind == .http && failure.status == 409 {
                if let latest = try? await fetchPreview(), latest.blocked { present(latest) }
                else { notice = failure.localizedDescription }
            } catch { notice = error.localizedDescription }
        }
    }
}
