import SwiftUI
import NexClientKit
import NexMarkdown
#if os(macOS)
import AppKit
private typealias SourceColor = NSColor
private typealias SourceFont = NSFont
#else
import UIKit
private typealias SourceColor = UIColor
private typealias SourceFont = UIFont
#endif

@MainActor
private func styledSource(_ file: PreviewItem, mark: NSRange?) -> NSAttributedString {
    #if os(macOS)
    let foreground = SourceColor.labelColor, muted = SourceColor.secondaryLabelColor
    let pointSize: CGFloat = 13
    #else
    let foreground = SourceColor.label, muted = SourceColor.secondaryLabel
    let pointSize: CGFloat = 14
    #endif
    let colors: [String: SourceColor] = [
        "keyword": .systemPurple, "type": .systemTeal, "property": .systemBlue,
        "string": .systemGreen, "number": .systemOrange, "comment": muted,
        "heading": .systemIndigo, "added": .systemGreen, "removed": .systemRed,
    ]
    let source = NSMutableAttributedString(string: file.row.string("formatted") ?? file.content,
        attributes: [.font: SourceFont.monospacedSystemFont(ofSize: pointSize, weight: .regular), .foregroundColor: foreground])
    source.beginEditing()
    for item in file.row["highlights"]?.arrayValue ?? [] {
        guard let row = item.objectValue, let start = row.int("start"), let end = row.int("end"), start >= 0,
              end > start, end <= source.length, let kind = row.string("kind"), let color = colors[kind] else { continue }
        source.addAttribute(.foregroundColor, value: color, range: NSRange(location: start, length: end - start))
    }
    // Mark the lines without inserting gutter characters or changing the user's selection.
    if let mark, mark.length > 0 {
        source.addAttribute(.backgroundColor, value: SourceColor.systemYellow.withAlphaComponent(0.26), range: mark)
    }
    source.endEditing()
    return source
}

private struct FileNote: Codable, Identifiable, Sendable {
    let id: String
    let start: Int
    let end: Int
    let body: String
}

struct ChatFileReader: View {
    let workspace: WorkspaceStore
    let botID: String
    let target: ChatFileTarget
    var close: (() -> Void)? = nil
    @State private var history: [ChatFileTarget] = []

    var body: some View {
        let current = history.last ?? target
        ChatFilePage(workspace: workspace, botID: botID, target: current, back: history.isEmpty ? nil : { _ = history.popLast() }, close: close)
            .id(current)
            .chatFileLinks { next in
                var destination = next
                // Only real paths have folders. Never resolve a reference against an attachment label.
                if case .path(let base) = current, case .path(var ref) = next {
                    ref.path = CliFileRefs.resolve(base: CliFileRefs.folder(base.path), path: ref.path)
                    destination = .path(ref)
                }
                if destination != current { history.append(destination) }
            }
    }
}

private struct ChatFilePage: View {
    let workspace: WorkspaceStore
    let botID: String
    let target: ChatFileTarget
    let back: (() -> Void)?
    let close: (() -> Void)?
    @State private var file: PreviewItem?
    @State private var source: NSAttributedString?
    @State private var mark: NSRange?
    @State private var showSource = false
    @State private var original: FileOriginal?
    @State private var notes: [FileNote] = []
    @State private var selection = NSRange(location: 0, length: 0)
    @State private var draftRange: NSRange?
    @State private var draftID = UUID()
    @State private var comment = ""
    @State private var error = ""
    @State private var saving = false

    private var ref: CliFileRef? {
        if case .path(let ref) = target { return ref }
        return nil
    }

    private var name: String {
        if let file, !file.title.isEmpty { return file.title }
        switch target {
        case .path(let ref): return CliFileRefs.fileName(ref.path)
        case .attachment(let link): return link.name
        }
    }

    private var subtitle: String {
        var path = ref?.path
        if let line = ref?.line {
            path = (path ?? "") + ":\(line)" + (ref?.endLine.map { "-\($0)" } ?? "")
        }
        return [file?.row.string("format"), path].compactMap { $0 }.joined(separator: " · ")
    }

    private var renderable: Bool {
        guard let file, file.exists, !file.content.isEmpty else { return false }
        if file.fileKind == .markdown { return true }
        if file.fileKind == .image { return source != nil && file.canDownload }
        return file.fileKind == .html && file.row.bool("truncated") != true && file.content.utf16.count <= HTMLPreview.sourceLimit
    }

    private var header: some View {
        HStack(spacing: 8) {
            if let back { Button(action: back) { Image(systemName: "chevron.left") }.accessibilityLabel("返回") }
            VStack(alignment: .leading) {
                Text(name).font(.headline).lineLimit(1).truncationMode(.middle)
                if !subtitle.isEmpty {
                    Text(subtitle).font(.caption).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle)
                }
            }
            Spacer(minLength: 0)
            if renderable {
                Button(showSource ? "预览" : "源码") {
                    showSource.toggle()
                    selection = NSRange(location: 0, length: 0)
                }.fixedSize().disabled(draftRange != nil)
            }
            if let file, source != nil {
                Button {
                    #if os(macOS)
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(file.content, forType: .string)
                    #else
                    UIPasteboard.general.string = file.content
                    #endif
                } label: { Image(systemName: "doc.on.doc") }.accessibilityLabel("复制文件内容")
            }
            if let original { FileSaveButton(original: original).id(original.id) }
            if let close {
                Button(action: close) { Image(systemName: "xmark") }.accessibilityLabel("关闭文件预览")
            }
        }.buttonStyle(.plain).padding(12)
    }

    @ViewBuilder private func content(_ file: PreviewItem) -> some View {
        if !file.exists {
            Text(file.content).textSelection(.enabled).padding()
        } else if let source, showSource || !renderable {
            if source.length > 0 { SelectableFileSource(source: source, mark: mark, selection: $selection) }
            else { Text("文件为空").foregroundStyle(.secondary) }
        } else if file.fileKind == .html || file.fileKind == .markdown {
            ScrollView {
                if file.fileKind == .html {
                    HTMLPreviewMessage(source: file.content, complete: file.row.bool("truncated") != true)
                } else {
                    MarkdownText(source: file.content, pending: file.row.bool("truncated") == true).padding(12)
                }
            }
        } else if let original, file.canDownload {
            NativeFilePreview(kind: file.fileKind, original: original).id(original.id)
        } else {
            Text("无法预览此文件").foregroundStyle(.secondary)
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
            Divider()
            if !error.isEmpty { Text(error).foregroundStyle(Theme.danger).padding(8) }
            if let file, workspace.state != nil {
                let displayText = file.row.string("formatted") ?? file.content
                content(file).frame(maxWidth: .infinity, maxHeight: .infinity)
                if file.row.bool("truncated") == true, file.fileKind != .image || showSource || !renderable {
                    Text("仅显示部分文件内容").font(.caption).foregroundStyle(.secondary).padding(.horizontal)
                }
                if source != nil, file.row.string("revision") != nil, showSource || !renderable {
                    Divider()
                    VStack(alignment: .leading, spacing: 8) {
                        HStack {
                            Text("注释 · \(notes.count)").font(.subheadline.bold())
                            Spacer()
                            if draftRange == nil {
                                Button("添加注释") {
                                    let length = displayText.utf16.count
                                    draftRange = selection.location <= length && selection.length <= length - selection.location
                                        ? selection : NSRange(location: 0, length: 0)
                                    draftID = UUID()
                                    comment = ""
                                }
                            }
                        }
                        if let draftRange {
                            Text(excerpt(displayText, range: draftRange)).font(.caption).foregroundStyle(.secondary).lineLimit(2)
                            TextField("写下注释…", text: $comment, axis: .vertical).lineLimit(1...3).textFieldStyle(.roundedBorder)
                            HStack {
                                Spacer()
                                Button("取消") { self.draftRange = nil }
                                Button("保存") {
                                    let note = FileNote(id: draftID.uuidString, start: draftRange.location, end: NSMaxRange(draftRange), body: comment.trimmingCharacters(in: .whitespacesAndNewlines))
                                    Task { await change(note, remove: false) }
                                }.disabled(comment.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || comment.utf16.count > 2000)
                            }
                        }
                        if !notes.isEmpty {
                            ScrollView {
                                VStack(alignment: .leading, spacing: 8) {
                                    ForEach(notes) { note in
                                        HStack(alignment: .top) {
                                            VStack(alignment: .leading) {
                                                Text(excerpt(displayText, range: NSRange(location: note.start, length: note.end - note.start))).font(.caption).foregroundStyle(.secondary).lineLimit(2)
                                                Text(note.body).textSelection(.enabled)
                                            }
                                            Spacer()
                                            Button { Task { await change(note, remove: true) } } label: { Image(systemName: "trash") }.accessibilityLabel("删除文件注释")
                                        }
                                    }
                                }
                            }.frame(maxHeight: 120)
                        }
                    }.padding(12).disabled(saving)
                }
            } else if error.isEmpty {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .task(id: workspace.agentWorkspaceScope) { await load() }
    }

    private func load() async {
        file = nil; source = nil; original = nil; mark = nil; notes = []; error = ""; draftRange = nil
        selection = NSRange(location: 0, length: 0); showSource = ref?.line != nil
        guard workspace.state != nil else { return }
        do {
            let item: PreviewItem
            do {
                item = try await workspace.client.preview(botID: botID, target: target)
            } catch let failure as CoreError {
                try Task.checkCancellation()
                guard case .attachment(let link) = target else { throw failure }
                if failure.status == 413 { original = attachmentDownload(link, name: link.name) }
                // An authorization failure is also a 400. Fall back only for the old missing-path error.
                guard failure.status == 400, failure.message == "请输入有效内容（长度超出限制或为空）",
                      !botID.isEmpty, botID.utf16.count <= 100, link.id.utf16.count <= 100 else { throw failure }
                let download = try await workspace.client.downloadAttachment(id: link.id)
                try Task.checkCancellation()
                let title = download.filename == "attachment" ? link.name : download.filename
                original = FileOriginal(name: title) { download.data }
                item = .legacyAttachment(name: title, bytes: download.data)
            }
            try Task.checkCancellation()
            if item.exists, original == nil {
                if item.canDownload {
                    original = FileOriginal(name: item.title) { [workspace, botID, target] in
                        try await workspace.client.previewRaw(botID: botID, target: target)
                    }
                } else if case .attachment(let link) = target {
                    // The preview raw endpoint is bounded; larger attachments still have a save action.
                    original = attachmentDownload(link, name: item.title)
                }
            }
            if item.exists, CliFileRefs.canHaveSource(item.fileKind, name: item.title),
               item.fileKind != .image || !item.content.isEmpty || item.row.string("revision") != nil {
                let text = item.row.string("formatted") ?? item.content
                let length = text.utf16.count
                notes = (item.row["annotations"]?.arrayValue ?? []).compactMap { entry in
                    guard let row = entry.objectValue, let id = row.string("id"), let start = row.int("start"), let end = row.int("end"),
                          start >= 0, end >= start, end <= length, let body = row.string("body") else { return nil }
                    return FileNote(id: id, start: start, end: end, body: body)
                }
                mark = ref?.lineRange(in: text)
                source = styledSource(item, mark: mark)
            }
            file = item
        } catch { if !Task.isCancelled { self.error = message(of: error) } }
    }

    private func attachmentDownload(_ link: AttachmentLink, name: String) -> FileOriginal {
        FileOriginal(name: name) { [workspace] in try await workspace.downloadAttachment(id: link.id).data }
    }

    private func excerpt(_ text: String, range: NSRange) -> String {
        guard range.length > 0, NSMaxRange(range) <= text.utf16.count else { return "整个文件" }
        return (text as NSString).substring(with: range)
    }

    private func change(_ note: FileNote, remove: Bool) async {
        guard !saving, let revision = file?.row.string("revision") else { return }
        saving = true; error = ""
        defer { saving = false }
        let (key, value) = target.parameter
        let payload: Row = ["id": .string(note.id), "botId": .string(botID), key: .string(value), "revision": .string(revision),
                            "body": .string(note.body), "start": .number(Double(note.start)), "end": .number(Double(note.end))]
        struct Response: Decodable, Sendable { let annotations: [FileNote] }
        do {
            let result: Response = try await workspace.client.post(remove ? "/api/preview/annotations/delete" : "/api/preview/annotations", body: payload)
            guard file?.row.string("revision") == revision else { return }
            notes = result.annotations
            if !remove { draftRange = nil }
        } catch { self.error = message(of: error) }
    }
}

#if os(macOS)
private struct SelectableFileSource: NSViewRepresentable {
    let source: NSAttributedString
    let mark: NSRange?
    @Binding var selection: NSRange
    func makeCoordinator() -> Coordinator { Coordinator(selection: $selection) }
    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSTextView.scrollableTextView()
        let view = scroll.documentView as! NSTextView
        view.isEditable = false; view.isSelectable = true
        view.textContainerInset = NSSize(width: 10, height: 12)
        view.textStorage?.setAttributedString(source)
        context.coordinator.source = source
        view.delegate = context.coordinator
        if let mark {
            DispatchQueue.main.async { [weak view] in view?.scrollRangeToVisible(mark) }
        }
        return scroll
    }
    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard context.coordinator.source !== source, let view = scroll.documentView as? NSTextView else { return }
        context.coordinator.source = source
        view.textStorage?.setAttributedString(source)
    }
    class Coordinator: NSObject, NSTextViewDelegate {
        var source: NSAttributedString?
        let selection: Binding<NSRange>
        init(selection: Binding<NSRange>) { self.selection = selection }
        func textViewDidChangeSelection(_ notification: Notification) {
            if let view = notification.object as? NSTextView { selection.wrappedValue = view.selectedRange() }
        }
    }
}
#else
private struct SelectableFileSource: UIViewRepresentable {
    let source: NSAttributedString
    let mark: NSRange?
    @Binding var selection: NSRange
    func makeCoordinator() -> Coordinator { Coordinator(selection: $selection) }
    func makeUIView(context: Context) -> UITextView {
        let view = UITextView()
        view.isEditable = false; view.isSelectable = true
        view.textContainerInset = UIEdgeInsets(top: 12, left: 10, bottom: 12, right: 10)
        view.attributedText = source
        context.coordinator.source = source
        view.delegate = context.coordinator
        if let mark {
            DispatchQueue.main.async { [weak view] in view?.scrollRangeToVisible(mark) }
        }
        return view
    }
    func updateUIView(_ view: UITextView, context: Context) {
        guard context.coordinator.source !== source else { return }
        context.coordinator.source = source
        view.attributedText = source
    }
    class Coordinator: NSObject, UITextViewDelegate {
        var source: NSAttributedString?
        let selection: Binding<NSRange>
        init(selection: Binding<NSRange>) { self.selection = selection }
        func textViewDidChangeSelection(_ view: UITextView) { selection.wrappedValue = view.selectedRange }
    }
}
#endif
