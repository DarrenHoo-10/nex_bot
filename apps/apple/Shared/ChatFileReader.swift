import SwiftUI
import NexClientKit
#if os(macOS)
import AppKit
#else
import UIKit
#endif

private struct FileNote: Codable, Identifiable, Sendable {
    let id: String
    let start: Int
    let end: Int
    let body: String
}

struct ChatFileReader: View {
    let workspace: WorkspaceStore
    let botID: String
    let path: String
    var close: (() -> Void)? = nil
    @State private var file: PreviewItem?
    @State private var notes: [FileNote] = []
    @State private var selection = NSRange(location: 0, length: 0)
    @State private var draftRange: NSRange?
    @State private var draftID = UUID()
    @State private var comment = ""
    @State private var error = ""
    @State private var saving = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                VStack(alignment: .leading) {
                    Text(file?.title ?? (path as NSString).lastPathComponent).font(.headline)
                    Text(path).font(.caption).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle)
                }
                Spacer()
                if let file, file.exists {
                    Button {
                        #if os(macOS)
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(file.content, forType: .string)
                        #else
                        UIPasteboard.general.string = file.content
                        #endif
                    } label: { Image(systemName: "doc.on.doc") }.accessibilityLabel("复制文件内容")
                }
                if let close {
                    Button(action: close) { Image(systemName: "xmark") }.accessibilityLabel("关闭文件预览")
                }
            }.buttonStyle(.plain).padding()
            Divider()
            if !error.isEmpty { Text(error).foregroundStyle(Theme.danger).padding(8) }
            if let file, workspace.state != nil {
                let displayText = file.row.string("formatted") ?? file.content
                if file.exists && !file.content.isEmpty {
                    SelectableFileSource(text: displayText, selection: $selection)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                } else {
                    Text(file.exists ? "文件为空" : file.content).textSelection(.enabled).padding()
                    Spacer()
                }
                if file.row["truncated"]?.boolValue == true {
                    Text("仅显示部分文件内容").font(.caption).foregroundStyle(.secondary).padding(.horizontal)
                }
                if file.exists, file.row.string("revision") != nil {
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
        .task(id: workspace.contentCacheScope) {
            file = nil; notes = []; error = ""; draftRange = nil; selection = NSRange(location: 0, length: 0)
            guard workspace.state != nil else { return }
            do {
                let item: PreviewItem = try await workspace.client.get("/api/preview", query: [("bot", botID), ("path", path)])
                try Task.checkCancellation()
                notes = (item.row["annotations"]?.arrayValue ?? []).compactMap { entry in
                    guard let row = entry.objectValue, let id = row.string("id"), let start = row.int("start"), let end = row.int("end"),
                          start >= 0, end >= start, end <= (item.row.string("formatted") ?? item.content).utf16.count, let body = row.string("body") else { return nil }
                    return FileNote(id: id, start: start, end: end, body: body)
                }
                file = item
            } catch { if !Task.isCancelled { self.error = message(of: error) } }
        }
    }

    private func excerpt(_ text: String, range: NSRange) -> String {
        guard range.length > 0, NSMaxRange(range) <= text.utf16.count else { return "整个文件" }
        return (text as NSString).substring(with: range)
    }

    private func change(_ note: FileNote, remove: Bool) async {
        guard !saving, let revision = file?.row.string("revision") else { return }
        saving = true; error = ""
        defer { saving = false }
        let payload: Row = ["id": .string(note.id), "botId": .string(botID), "path": .string(path), "revision": .string(revision),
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
    let text: String
    @Binding var selection: NSRange
    func makeCoordinator() -> Coordinator { Coordinator(selection: $selection) }
    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSTextView.scrollableTextView()
        let view = scroll.documentView as! NSTextView
        view.isEditable = false; view.isSelectable = true; view.isRichText = false
        view.font = .monospacedSystemFont(ofSize: 13, weight: .regular)
        view.textContainerInset = NSSize(width: 10, height: 12)
        view.string = text; view.delegate = context.coordinator
        return scroll
    }
    func updateNSView(_ scroll: NSScrollView, context: Context) {
        if let view = scroll.documentView as? NSTextView, view.string != text { view.string = text }
    }
    class Coordinator: NSObject, NSTextViewDelegate {
        let selection: Binding<NSRange>
        init(selection: Binding<NSRange>) { self.selection = selection }
        func textViewDidChangeSelection(_ notification: Notification) {
            if let view = notification.object as? NSTextView { selection.wrappedValue = view.selectedRange() }
        }
    }
}
#else
private struct SelectableFileSource: UIViewRepresentable {
    let text: String
    @Binding var selection: NSRange
    func makeCoordinator() -> Coordinator { Coordinator(selection: $selection) }
    func makeUIView(context: Context) -> UITextView {
        let view = UITextView()
        view.isEditable = false; view.isSelectable = true
        view.font = .monospacedSystemFont(ofSize: 14, weight: .regular)
        view.textContainerInset = UIEdgeInsets(top: 12, left: 10, bottom: 12, right: 10)
        view.text = text; view.delegate = context.coordinator
        return view
    }
    func updateUIView(_ view: UITextView, context: Context) {
        if view.text != text { view.text = text }
    }
    class Coordinator: NSObject, UITextViewDelegate {
        let selection: Binding<NSRange>
        init(selection: Binding<NSRange>) { self.selection = selection }
        func textViewDidChangeSelection(_ view: UITextView) { selection.wrappedValue = view.selectedRange }
    }
}
#endif
