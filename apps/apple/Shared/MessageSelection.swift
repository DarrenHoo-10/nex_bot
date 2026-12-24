import SwiftUI
import CoreText
import UniformTypeIdentifiers
import NexClientKit

/// Whole-message replies use a preview. Explicit selections quote every line.
struct QuoteDraft: Equatable {
    let author: String
    let text: String
    var isSelection = false

    var prefix: String {
        let body = isSelection
            ? text.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline).joined(separator: "\n> ")
            : String(text.split(whereSeparator: \.isWhitespace).joined(separator: " ").prefix(140))
        return "> \(author)：\(body)\n\n"
    }
}

@MainActor func senderLabel(_ message: AgentMessage, bot: Bot?, workspace: WorkspaceStore) -> String {
    switch message.role {
    case "user": return "我"
    case "system": return "系统"
    case "peer": return (message.a2aPeerID ?? message.senderBotID).flatMap { workspace.bot($0)?.name } ?? "同伴 Agent"
    default: return bot?.name ?? "助手"
    }
}

extension CliNote {
    static func formatForSend(_ notes: [CliNote], body: String) -> String {
        var parts: [String] = []
        if !body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            parts.append(body)
        }
        for note in notes {
            parts.append("引用「\(note.quote)」\n注释：\(note.body)")
        }
        return parts.joined(separator: "\n\n")
    }
}

/// One coordinate space and one selection menu per transcript. Only message
/// Markdown carrying an agentAnnotationMessageID opts into native selection.
struct ChatTextSelection: ViewModifier {
    let scope: String
    let selectingMessages: Bool
    var canAnnotate = true
    @Binding var notes: [CliNote]
    var onNotesMutated: (() -> Void)? = nil
    @State private var coordinator = AgentSelectionCoordinator()

    func body(content: Content) -> some View {
        content
            .environment(\.agentSelectionCoordinator, coordinator)
            .background(AgentCoordinateHostBridge(coordinator: coordinator))
            .overlay {
                AgentSelectionFloatingOverlay(
                    coordinator: coordinator,
                    notes: notes,
                    onCopy: { copyAgentText($0) },
                    onSaveNote: canAnnotate ? { saved, blockID, context in
                        if let blockID, let start = saved.start, let end = saved.end, let context {
                            AgentNoteAnchorCache.shared.record(
                                AgentNoteAnchorRecord(blockID: blockID, start: start, end: end, context: context),
                                for: saved.id
                            )
                        }
                        if let idx = notes.firstIndex(where: { $0.id == saved.id }) {
                            notes[idx] = saved
                        } else {
                            notes.append(saved)
                        }
                        AgentNoteAnchorCache.shared.prune(keeping: Set(notes.map(\.id)))
                        onNotesMutated?()
                    } : nil,
                    onDeleteNote: canAnnotate ? { noteID in
                        notes.removeAll { $0.id == noteID }
                        AgentNoteAnchorCache.shared.remove(noteID)
                        onNotesMutated?()
                    } : nil
                )
            }
            .onAppear { coordinator.syncNotes(notes) }
            .onChange(of: notes) { _, next in coordinator.syncNotes(next) }
            .onChange(of: scope) { coordinator.dismissAll() }
            .onChange(of: selectingMessages) { coordinator.dismissAll() }
            .onDisappear { coordinator.dismissAll() }
    }
}

struct ChatComposerNotesChip: View {
    @Binding var notes: [CliNote]
    var disabled = false
    var onFocusComposer: (() -> Void)? = nil
    @State private var showingPopover = false
    @State private var editingNoteID: String?
    @State private var editingNoteBody = ""

    var body: some View {
        HStack(spacing: 3) {
            Button {
                editingNoteID = nil
                showingPopover.toggle()
            } label: {
                Label("\(notes.count) 条注释", systemImage: "text.bubble")
                    .font(Theme.font(12.5, weight: .medium))
            }
            .disabled(disabled)
            .popover(isPresented: $showingPopover, arrowEdge: .bottom) { notesPopover }

            Button {
                clearNotes()
            } label: {
                Image(systemName: "xmark.circle.fill")
                    .frame(width: 26, height: 26).hitSlop()
            }
            .disabled(disabled)
            .accessibilityLabel("清除待发送注释")
            .help("清除待发送注释")
        }
        .chatPress()
        .padding(.leading, 10).padding(.trailing, 2)
        .background(Theme.card, in: Capsule())
        .overlay(Capsule().strokeBorder(Theme.borderStrong).allowsHitTesting(false))
        .onChange(of: notes.isEmpty) { _, empty in
            if empty {
                showingPopover = false
                editingNoteID = nil
            }
        }
    }

    private var notesPopover: some View {
        let rows = VStack(alignment: .leading, spacing: 0) {
            Button("清除待发送注释") { clearNotes() }
                .padding(.horizontal, 16).padding(.top, 10)
            ForEach(Array(notes.enumerated()), id: \.element.id) { index, note in
                if index > 0 {
                    Divider().overlay(Theme.border)
                }
                HStack(alignment: .top, spacing: 10) {
                    Text("\(index + 1).")
                        .font(Theme.font(13, weight: .medium).monospacedDigit())
                        .foregroundStyle(Theme.muted)
                        .frame(minWidth: 18, alignment: .leading)
                    VStack(alignment: .leading, spacing: 2) {
                        Text("所选文本:")
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.muted)
                        Text(note.quote)
                            .font(Theme.font(13.5))
                            .foregroundStyle(Theme.foreground)
                            .lineLimit(4)
                        Text("用户评论:")
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.muted)
                            .padding(.top, 8)
                        if editingNoteID == note.id {
                            HStack(spacing: 6) {
                                TextField("编辑注释", text: $editingNoteBody)
                                    .textFieldStyle(.plain)
                                    .font(Theme.font(13))
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 5)
                                    .background(Theme.wash, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.borderStrong))
                                    .onSubmit { saveEditedNote(note) }
                                Button {
                                    saveEditedNote(note)
                                } label: {
                                    Image(systemName: "checkmark")
                                        .font(.system(size: 11, weight: .bold))
                                        .foregroundStyle(Theme.primaryForeground)
                                        .frame(width: 24, height: 24).hitSlop()
                                        .background(Theme.primary, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                                }
                                .buttonStyle(.plain)
                                .disabled(editingNoteBody.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                                .accessibilityLabel("保存注释")
                                Button {
                                    editingNoteID = nil
                                } label: {
                                    Image(systemName: "xmark")
                                        .font(.system(size: 11, weight: .medium))
                                        .foregroundStyle(Theme.muted)
                                        .frame(width: 24, height: 24).hitSlop()
                                }
                                .buttonStyle(.plain)
                                .accessibilityLabel("取消编辑")
                            }
                            .padding(.top, 2)
                        } else {
                            Text(note.body)
                                .font(Theme.font(13.5))
                                .foregroundStyle(Theme.foreground)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    HStack(spacing: 4) {
                        Button {
                            if editingNoteID == note.id {
                                editingNoteID = nil
                            } else {
                                editingNoteID = note.id
                                editingNoteBody = note.body
                            }
                        } label: {
                            Image(systemName: "pencil")
                                .font(.system(size: 13))
                                .foregroundStyle(Theme.muted)
                                .frame(width: 26, height: 26)
                        }
                        .buttonStyle(.plain)
                        .help("编辑")
                        .accessibilityLabel("编辑注释 \(index + 1)")
                        Button {
                            deleteNote(note)
                        } label: {
                            Image(systemName: "trash")
                                .font(.system(size: 13))
                                .foregroundStyle(Theme.muted)
                                .frame(width: 26, height: 26).hitSlop()
                        }
                        .buttonStyle(.plain)
                        .help("删除")
                        .accessibilityLabel("删除注释 \(index + 1)")
                    }
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 14)
            }
        }
        return ViewThatFits(in: .vertical) {
            rows.fixedSize(horizontal: false, vertical: true)
            ScrollView { rows }
        }
        .frame(minWidth: 308, idealWidth: 360, maxWidth: 392)
        .frame(maxHeight: 360)
        .background(Theme.card)
        .presentationCompactAdaptation(.popover)
    }

    private func saveEditedNote(_ note: CliNote) {
        let trimmed = editingNoteBody.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        if let idx = notes.firstIndex(where: { $0.id == note.id }) {
            notes[idx].body = trimmed
        }
        editingNoteID = nil
        showingPopover = false
        onFocusComposer?()
    }

    private func clearNotes() {
        for note in notes {
            AgentNoteAnchorCache.shared.remove(note.id)
        }
        notes = []
        showingPopover = false
        editingNoteID = nil
        onFocusComposer?()
    }

    private func deleteNote(_ note: CliNote) {
        notes.removeAll { $0.id == note.id }
        AgentNoteAnchorCache.shared.remove(note.id)
        if editingNoteID == note.id { editingNoteID = nil }
        if notes.isEmpty { showingPopover = false }
    }
}

private struct MessageSelectionRow<Actions: View>: ViewModifier {
    @Environment(\.agentSelectionCoordinator) private var textSelection
    let id: String
    @Binding var selection: Set<String>?
    let actions: (() -> Actions)?

    func body(content: Content) -> some View {
        if let selected = selection {
            HStack(spacing: 10) {
                Image(systemName: selected.contains(id) ? "checkmark.square.fill" : "square")
                    .foregroundStyle(selected.contains(id) ? Color.accentColor : Color.secondary)
                content.allowsHitTesting(false)
            }
            .contentShape(Rectangle())
            .onTapGesture {
                var next = selected
                if !next.insert(id).inserted { next.remove(id) }
                selection = next
            }
            .accessibilityAddTraits(.isButton)
            .accessibilityValue(selected.contains(id) ? "已选择" : "未选择")
        } else if textSelection != nil {
            // The row must not recognize a long press on the native text view
            // before its selection handles appear. Keep whole-message actions
            // on the surrounding space instead.
            content.background { longPressTarget(Color.clear) }
                .accessibilityActions { actions?() }
                .accessibilityAction(named: "选择消息") { selection = [id] }
        } else {
            longPressTarget(content)
                .accessibilityAction(named: "选择消息") { selection = [id] }
        }
    }

    @ViewBuilder private func longPressTarget(_ target: some View) -> some View {
        if let actions {
            target.contentShape(Rectangle())
                .contextMenu {
                    actions()
                }
        } else {
            #if os(macOS)
            target.contentShape(Rectangle())
                .contextMenu {
                    Button("选择消息", systemImage: "checkmark.circle") { selection = [id] }
                }
            #else
            target
            #endif
        }
    }
}

extension View {
    func chatActionTrigger(_ id: String, active: Binding<String?>) -> some View {
        let toggle = { active.wrappedValue = active.wrappedValue == id ? nil : id }
        return contentShape(Rectangle())
            .onTapGesture(perform: toggle)
            .accessibilityAction(named: "切换消息操作") { toggle() }
    }

    func chatSelectable(_ id: String, selection: Binding<Set<String>?>) -> some View {
        modifier(MessageSelectionRow<EmptyView>(id: id, selection: selection, actions: nil))
    }

    #if os(iOS)
    func chatSelectable<Actions: View>(_ id: String, selection: Binding<Set<String>?>,
                                       @ViewBuilder actions: @escaping () -> Actions) -> some View {
        modifier(MessageSelectionRow(id: id, selection: selection, actions: actions))
    }
    #endif
}

struct OptionalChatSelectable: ViewModifier {
    let enabled: Bool
    let id: String
    @Binding var selection: Set<String>?

    func body(content: Content) -> some View {
        if enabled {
            content.chatSelectable(id, selection: $selection)
        } else {
            content
        }
    }
}

private struct TranscriptPDF: FileDocument {
    static var readableContentTypes: [UTType] { [.pdf] }
    let data: Data
    init(configuration: ReadConfiguration) throws {
        guard let bytes = configuration.file.regularFileContents else { throw CocoaError(.fileReadCorruptFile) }
        data = bytes
    }
    init(text: String) throws {
        let buffer = NSMutableData()
        var page = CGRect(x: 0, y: 0, width: 595, height: 842)
        guard let sink = CGDataConsumer(data: buffer as CFMutableData),
              let pdf = CGContext(consumer: sink, mediaBox: &page, nil) else { throw CocoaError(.fileWriteUnknown) }
        let font = CTFontCreateWithName("Helvetica" as CFString, 12, nil)
        let body = NSAttributedString(string: text, attributes: [NSAttributedString.Key(kCTFontAttributeName as String): font])
        let frames = CTFramesetterCreateWithAttributedString(body as CFAttributedString)
        let path = CGPath(rect: page.insetBy(dx: 40, dy: 40), transform: nil)
        var position = 0
        while position < body.length {
            let frame = CTFramesetterCreateFrame(frames, CFRange(location: position, length: 0), path, nil)
            let length = CTFrameGetVisibleStringRange(frame).length
            guard length > 0 else { throw CocoaError(.fileWriteUnknown) }
            pdf.beginPDFPage(nil)
            CTFrameDraw(frame, pdf)
            pdf.endPDFPage()
            position += length
        }
        pdf.closePDF()
        data = buffer as Data
    }
    func fileWrapper(configuration: WriteConfiguration) throws -> FileWrapper { FileWrapper(regularFileWithContents: data) }
}

struct ChatSelectionBar: View {
    let workspace: WorkspaceStore
    var botID: String? = nil
    var groupID: String? = nil
    @Binding var selection: Set<String>?
    var onDelete: (Set<String>) -> Void = { _ in }
    private struct Request: Encodable {
        let botId: String?
        let groupId: String?
        let messageIds: [String]
        var mode: String?
        var targetBotId: String?
        var targetGroupId: String?
        var targetConversationId: String?
        var clientId: String?
    }
    private struct Destination: Decodable, Hashable, Sendable {
        let botId: String?
        let groupId: String?
        let name: String
        let conversationId: String?
    }
    private struct Targets: Decodable, Sendable { let destinations: [Destination] }
    private struct Transcript: Decodable, Sendable { let text: String }
    @State private var destinations: [Destination] = []
    @State private var mode: String?
    @State private var requestID = UUID()
    @State private var confirming = false
    @State private var document: TranscriptPDF?
    @State private var exporting = false
    @State private var busy = false
    @State private var errorText: String?
    private var request: Request { Request(botId: botID, groupId: groupID, messageIds: (selection ?? []).sorted()) }

    var body: some View {
        VStack(spacing: 6) {
            HStack {
                Text("已选 \(selection?.count ?? 0) 条")
                Spacer()
                Button("取消") { selection = nil }.disabled(busy)
            }
            HStack {
                Button("删除", role: .destructive) { confirming = true }
                Button("导出 PDF") { run {
                    let result: Transcript = try await workspace.client.post("/api/agents/messages/export", body: request)
                    document = try TranscriptPDF(text: result.text)
                    exporting = true
                } }
                Button((selection?.count ?? 0) > 1 ? "逐条转发" : "单条转发") { choose("individual") }
                Button("合并转发") { choose("merged") }
            }
            .disabled(busy || selection?.isEmpty != false)
            if let errorText { Text(errorText).font(.caption).foregroundStyle(.red) }
        }
        .padding(10)
        .confirmationDialog("删除所选聊天记录？", isPresented: $confirming, titleVisibility: .visible) {
            Button("删除", role: .destructive) { run {
                let batch = request
                try await workspace.client.post("/api/agents/messages/delete", body: batch)
                onDelete(Set(batch.messageIds))
                selection = nil
                await workspace.refresh()
            } }
        }
        .sheet(isPresented: Binding(get: { mode != nil }, set: { if !$0 { mode = nil } })) {
            VStack {
                Text("选择目标会话").font(.headline).padding()
                List(destinations, id: \.self) { target in
                    Button(target.name) { forward(target) }
                }
                .disabled(busy)
                if let errorText { Text(errorText).foregroundStyle(.red) }
                Button("取消") { mode = nil }.padding()
            }
            .frame(minWidth: 280, minHeight: 260)
        }
        .fileExporter(isPresented: $exporting, document: document, contentType: .pdf, defaultFilename: "聊天记录.pdf") {
            if case .failure(let error) = $0 { errorText = error.localizedDescription }
            document = nil
        }
    }
    private func choose(_ kind: String) {
        run {
            let result: Targets = try await workspace.client.get("/api/agents/messages/destinations")
            destinations = result.destinations
            mode = kind
            requestID = UUID()
        }
    }
    private func forward(_ target: Destination) {
        var body = request
        body.mode = mode
        body.targetBotId = target.botId
        body.targetGroupId = target.groupId
        body.targetConversationId = target.conversationId
        body.clientId = "\(requestID.uuidString):\(target.conversationId ?? target.groupId ?? target.botId ?? "")"
        run {
            try await workspace.client.post("/api/agents/messages/forward", body: body)
            mode = nil
            selection = nil
            await workspace.refresh()
        }
    }
    private func run(_ action: @escaping @MainActor () async throws -> Void) {
        guard !busy else { return }
        busy = true
        errorText = nil
        Task { @MainActor in
            defer { busy = false }
            do { try await action() } catch { errorText = error.localizedDescription }
        }
    }
}
