import SwiftUI
import AVFoundation
import AVKit
import WebKit
import ImageIO
import PDFKit
import UniformTypeIdentifiers
import NexClientKit
#if os(macOS)
import AppKit
import Quartz
#else
import UIKit
import QuickLook
#endif

// The NexAgent file viewer (web: src/personal/cli-agents/FileTab.tsx). Files an agent names in a reply,
// a tool row or the Git changes open read-only from the session's computer: text with line numbers and
// the referenced lines marked, Markdown and HTML rendered (HTML in a sandboxed page with its folder's
// assets), images and video directly.

/// A file named in a NexAgent session, opened in the viewer.
struct AgentFileTarget: Identifiable {
    let id = UUID()
    let key: CliSessionKey
    let ref: CliFileRef
}

/// Opens a file of the enclosing session in the viewer (tool rows, page cards, Git changes).
struct AgentOpenFileAction {
    let model: CliAgentsModel
    let key: CliSessionKey
    let open: @MainActor (CliFileRef) -> Void
}

private struct AgentOpenFileKey: EnvironmentKey {
    static var defaultValue: AgentOpenFileAction? { nil }
}

extension EnvironmentValues {
    var agentOpenFile: AgentOpenFileAction? {
        get { self[AgentOpenFileKey.self] }
        set { self[AgentOpenFileKey.self] = newValue }
    }
}

/// Where a session lays out its right-hand panel (macOS, iPad): files open there, beside the chat, as on Web.
struct AgentFilePresenter {
    let open: @MainActor (AgentFileTarget) -> Void
}

private struct AgentFilePresenterKey: EnvironmentKey {
    static var defaultValue: AgentFilePresenter? { nil }
}

extension EnvironmentValues {
    var agentFilePresenter: AgentFilePresenter? {
        get { self[AgentFilePresenterKey.self] }
        set { self[AgentFilePresenterKey.self] = newValue }
    }
}

/// Files named inside the content open in the viewer of session `key`: reply links and code spans
/// through `openURL`, tool rows through `agentOpenFile`. Other links keep the system action.
/// With a side panel around (`agentFilePresenter`) the file opens there; otherwise in a sheet (iPhone).
struct AgentFileLinks: ViewModifier {
    let model: CliAgentsModel
    let key: CliSessionKey
    @State private var target: AgentFileTarget?
    @Environment(\.agentFilePresenter) private var presenter

    func body(content: Content) -> some View {
        let sessionKey = key
        let sessionItems = model.transcript(sessionKey).items
        let presenter = presenter
        let show: @MainActor (AgentFileTarget) -> Void = { next in
            if let presenter { presenter.open(next) } else { target = next }
        }
        content
            .environment(\.chatLocalFileLinks, true)
            .environment(\.agentOpenFile, AgentOpenFileAction(model: model, key: sessionKey) { ref in show(AgentFileTarget(key: sessionKey, ref: ref)) })
            .environment(\.openURL, OpenURLAction { url in
                guard let ref = ChatLinks.fileRef(from: url) else { return Markdown.isOpenable(url) ? .systemAction : .discarded }
                let resolved = CliFileRefs.resolvingBareName(ref, in: sessionItems)
                show(AgentFileTarget(key: sessionKey, ref: resolved))
                return .handled
            })
            .sheet(item: $target) { target in
                AgentFileViewer(model: model, target: target)
                    #if os(macOS)
                    .frame(minWidth: 640, idealWidth: 860, minHeight: 480, idealHeight: 680)
                    #endif
            }
    }
}

extension View {
    func agentFileLinks(model: CliAgentsModel, key: CliSessionKey) -> some View {
        modifier(AgentFileLinks(model: model, key: key))
    }
}

/// Which tool rows name a file, following the web's tool categories (TranscriptView.tsx `toolCategory`).
enum AgentFileTools {
    private static let read = ["read", "view", "cat", "ls", "list", "glob", "file_read", "read_file"]
    private static let edit = ["edit", "write", "multiedit", "patch", "replace", "create", "edit_file", "write_file", "notebookedit", "apply_patch"]

    /// The file a read or edit tool works on: the first line of its input.
    static func file(tool name: String, input: String) -> CliFileRef? {
        let lower = name.lowercased()
        guard (read + edit).contains(where: { lower.hasPrefix($0) }),
              let line = input.trimmingCharacters(in: .whitespacesAndNewlines).split(whereSeparator: \.isNewline).first,
              !line.contains("*") else { return nil }
        return CliFileRefs.parse(String(line), loose: true)
    }

    static func isEdit(_ name: String) -> Bool {
        let lower = name.lowercased()
        return edit.contains { lower.hasPrefix($0) }
    }

    /// Delivered pages are part of the conversation, even if there is no textual final reply.
    /// Never open the process log to discover them. Only classic Cores need local extraction.
    static func pages(for turn: CliConversationTurn) -> [String] {
        guard let details = turn.localDetails else { return turn.info.pages ?? [] }
        var pages: [String] = []
        for item in details where item.kind == .tool && item.status == .ok && isEdit(item.name) {
            for line in item.input.split(whereSeparator: \.isNewline) {
                guard let ref = CliFileRefs.parse(String(line), loose: true) else { continue }
                let lower = ref.path.lowercased()
                guard lower.hasSuffix(".html") || lower.hasSuffix(".htm") else { continue }
                pages.removeAll { $0.lowercased() == lower }
                pages.append(ref.path)
            }
        }
        return Array(pages.reversed().prefix(20))
    }

    /// Every path of a multi-file edit (a Codex patch lists one per line), nil unless each line is one.
    static func files(tool name: String, input: String) -> [CliFileRef]? {
        let lower = name.lowercased()
        let text = input.trimmingCharacters(in: .whitespacesAndNewlines)
        guard edit.contains(where: { lower.hasPrefix($0) }), text.contains(where: \.isNewline) else { return nil }
        var refs: [CliFileRef] = []
        for line in text.split(whereSeparator: \.isNewline) {
            guard let ref = CliFileRefs.parse(String(line), loose: true) else { return nil }
            refs.append(ref)
        }
        return refs.isEmpty ? nil : refs
    }
}

/// Page titles and descriptions, read once per session and path for a short while so cards and the viewer agree.
@MainActor
enum AgentPageMetas {
    private static var cache: [String: (at: Date, task: Task<CliPageMeta?, Never>)] = [:]

    private static func cacheID(_ key: CliSessionKey, _ path: String) -> String {
        key + "|" + path.replacingOccurrences(of: "\\", with: "/").lowercased()
    }

    /// The page's name and description, nil when the file cannot be read or is not HTML.
    static func load(_ model: CliAgentsModel, key: CliSessionKey, path: String) async -> CliPageMeta? {
        let entry = cacheID(key, path)
        if let hit = cache[entry], Date().timeIntervalSince(hit.at) < 30 { return await hit.task.value }
        let task = Task<CliPageMeta?, Never> {
            guard let file = try? await model.file(key, path: path), file.kind == .html, let content = file.content else { return nil }
            return await Task.detached { CliPageMeta.parse(content) }.value
        }
        cache[entry] = (Date(), task)
        if cache.count > 200, let oldest = cache.min(by: { $0.value.at < $1.value.at })?.key { cache.removeValue(forKey: oldest) }
        return await task.value
    }

    /// The viewer read the file anyway: remember what it found.
    static func remember(_ meta: CliPageMeta, key: CliSessionKey, paths: [String]) {
        for path in paths { cache[cacheID(key, path)] = (Date(), Task<CliPageMeta?, Never> { meta }) }
    }
}

/// A card under a turn's final reply for each HTML page the agent wrote or changed in that turn:
/// the page's title and one line of description. A tap opens it in the viewer.
struct AgentPageCards: View {
    static let limit = 3
    let paths: [String]
    @Environment(\.agentOpenFile) private var openFile

    var body: some View {
        if let openFile, !paths.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                ForEach(Array(paths.prefix(Self.limit)), id: \.self) { path in
                    AgentPageCard(path: path, action: openFile)
                }
            }
            .frame(maxWidth: 520, alignment: .leading)
            .padding(.top, 8).padding(.bottom, 2)
        }
    }
}

private struct AgentPageCard: View {
    let path: String
    let action: AgentOpenFileAction
    @State private var meta: CliPageMeta?

    var body: some View {
        let name = CliFileRefs.fileName(path)
        let title = meta?.title ?? ""
        let description = meta?.description ?? ""
        let shape = RoundedRectangle(cornerRadius: 12, style: .continuous)
        Button {
            if let ref = CliFileRefs.parse(path, loose: true) { action.open(ref) }
        } label: {
            HStack(spacing: 12) {
                Image(systemName: "chevron.left.forwardslash.chevron.right")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentAccent)
                    .frame(width: 34, height: 34).hitSlop()
                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                VStack(alignment: .leading, spacing: 1) {
                    Text(title.isEmpty ? name : title)
                        .font(Theme.font(14, weight: .semibold)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                    Text(!description.isEmpty ? description : !title.isEmpty ? name : "HTML 页面")
                        .font(Theme.font(12)).foregroundStyle(Theme.nexAgentMuted).lineLimit(1)
                }
                Spacer(minLength: 0)
            }
            .padding(.leading, 10).padding(.trailing, 14).padding(.vertical, 9)
            .frame(maxWidth: .infinity, minHeight: 56, alignment: .leading)
            .background(Theme.nexAgentSurface, in: shape)
            .overlay(shape.strokeBorder(Theme.nexAgentBorder))
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .help(path)
        .accessibilityLabel(title.isEmpty ? name : title)
        .task(id: "\(action.key)|\(path)") {
            meta = await AgentPageMetas.load(action.model, key: action.key, path: path)
        }
    }
}

struct AgentFileViewer: View {
    let model: CliAgentsModel
    let target: AgentFileTarget
    /// Set when the viewer sits in a side panel; `dismiss` there would pop the whole session page.
    var onClose: (() -> Void)? = nil
    @Environment(\.dismiss) private var dismiss
    @State private var ref: CliFileRef
    /// files opened from links inside a Markdown file, for the back button
    @State private var history: [CliFileRef] = []
    @State private var view: CliFileView?
    /// an HTML page's own title and description
    @State private var meta: CliPageMeta?
    @State private var lines: AgentSourceLines?
    @State private var error = ""
    @State private var reload = 0
    @State private var mode: Mode = .preview
    @State private var page: URL?
    @State private var pageError = ""
    @State private var original: FileOriginal?
    @State private var notice = ""

    private enum Mode: Hashable { case preview, source }

    init(model: CliAgentsModel, target: AgentFileTarget, onClose: (() -> Void)? = nil) {
        self.model = model
        self.target = target
        self.onClose = onClose
        _ref = State(initialValue: target.ref)
    }

    private var session: CliSession? { model.sessions.first { $0.key == target.key } }

    private var name: String { view?.name ?? CliFileRefs.fileName(ref.path) }

    /// The resolved path once read; before that the reference against the session folder.
    private var absolutePath: String {
        if let view { return view.path }
        let cwd = session?.cwd ?? ""
        return CliFileRefs.resolve(base: cwd.isEmpty ? nil : cwd, path: ref.path)
    }

    private var shownFolder: String {
        let folder = CliFileRefs.folder(absolutePath)
        if let cwd = session?.cwd, let relative = CliFileRefs.relativeInside(folder: cwd, path: folder), !relative.isEmpty { return relative }
        return folder
    }

    private var pageKey: String {
        guard let view, view.kind == .html, mode == .preview else { return "" }
        return "\(view.path)|\(reload)"
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider().overlay(Theme.nexAgentBorder)
            content
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            if let view {
                Divider().overlay(Theme.nexAgentBorder)
                Text(footer(view))
                    .font(.caption).foregroundStyle(Theme.nexAgentMuted)
                    .lineLimit(1)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 14).padding(.vertical, 6)
            }
        }
        .background(Theme.nexAgentCanvas)
        .overlay(alignment: .bottom) {
            if !notice.isEmpty {
                Text(notice)
                    .font(.footnote).foregroundStyle(.white)
                    .padding(.horizontal, 14).padding(.vertical, 8)
                    .background(.black.opacity(0.72), in: Capsule())
                    .padding(.bottom, 40)
            }
        }
        .task(id: "\(ref.path)|\(reload)") { await load() }
        .onChange(of: ref, initial: true) { _, next in mode = next.line == nil ? .preview : .source }
        .task(id: pageKey) { await loadPage() }
        .task(id: notice) {
            guard !notice.isEmpty else { return }
            try? await Task.sleep(for: .seconds(1.8))
            if !Task.isCancelled { notice = "" }
        }
    }

    // MARK: Header

    private var header: some View {
        HStack(spacing: 8) {
            if !history.isEmpty {
                iconButton("chevron.left", label: "返回") { ref = history.removeLast() }
            }
            // an HTML page goes by its <title>; the file name then moves to the small line
            let title = meta?.title ?? ""
            let subtitle = title.isEmpty ? shownFolder : [shownFolder, name].filter { !$0.isEmpty }.joined(separator: " · ")
            VStack(alignment: .leading, spacing: 2) {
                Text(title.isEmpty ? name : title).font(.headline).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                if !subtitle.isEmpty {
                    Text(subtitle).font(.caption).foregroundStyle(Theme.nexAgentMuted).lineLimit(1).truncationMode(.middle)
                }
            }
            .help(absolutePath)
            Spacer(minLength: 8)
            if view?.kind == .html || view?.kind == .markdown || (view?.kind == .image && lines != nil && original != nil) {
                Picker("显示方式", selection: $mode) {
                    Text("预览").tag(Mode.preview)
                    Text("源码").tag(Mode.source)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .fixedSize()
            }
            if let original { FileSaveButton(original: original).id(original.id) }
            iconButton("arrow.clockwise", label: "重新读取") { reload += 1 }
            Menu {
                #if os(macOS)
                if local {
                    if let view, view.kind != .binary, view.kind != .pdf {
                        Button(view.kind == .html ? "在浏览器中打开" : "用默认应用打开") { openLocally(reveal: false) }
                    }
                    Button("在访达中显示") { openLocally(reveal: true) }
                }
                #endif
                Button("复制路径") { copyPath() }
            } label: {
                Image(systemName: "ellipsis.circle").font(.system(size: 14, weight: .medium))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .frame(width: 28, height: 28)
                    .contentShape(Rectangle())
            }
            #if os(macOS)
            .menuStyle(.borderlessButton)
            .menuIndicator(.hidden)
            .fixedSize()
            #endif
            .accessibilityLabel("更多")
            iconButton("xmark", label: "关闭") { if let onClose { onClose() } else { dismiss() } }
                .keyboardShortcut(.cancelAction)
        }
        .padding(.horizontal, 14).padding(.vertical, 10)
        .background(Theme.nexAgentSurface)
    }

    private func iconButton(_ symbol: String, label: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol).font(.system(size: 13, weight: .medium))
                .foregroundStyle(Theme.nexAgentMuted)
                .frame(width: 28, height: 28)
                .contentShape(Rectangle()).hitSlop()
        }
        .buttonStyle(.plain)
        .help(label)
        .accessibilityLabel(label)
    }

    // MARK: Body

    @ViewBuilder private var content: some View {
        if !error.isEmpty {
            state {
                Text(error).foregroundStyle(Theme.danger).multilineTextAlignment(.center)
                Button("重新读取") { reload += 1 }.buttonStyle(.bordered)
            }
        } else if let view {
            switch view.kind {
            case .html where mode == .preview:
                if let page {
                    AgentFilePage(url: page).id(page)
                } else if !pageError.isEmpty {
                    state { Text(pageError).foregroundStyle(Theme.danger).multilineTextAlignment(.center) }
                } else {
                    state { Text("正在打开页面…").foregroundStyle(Theme.nexAgentMuted) }
                }
            case .markdown where mode == .preview:
                ScrollView {
                    MarkdownText(source: view.content ?? "", fontSize: 14)
                        .padding(16)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                // a link inside a Markdown file resolves against that file's folder
                .environment(\.chatLocalFileLinks, true)
                .environment(\.openURL, OpenURLAction { url in
                    guard let next = ChatLinks.fileRef(from: url) else { return Markdown.isOpenable(url) ? .systemAction : .discarded }
                    follow(next, from: view.path)
                    return .handled
                })
            case .image, .video, .audio, .pdf, .binary:
                if let lines, mode == .source || original == nil {
                    AgentFileSource(lines: lines, line: ref.line, endLine: ref.endLine)
                } else if let localURL = localMediaURL(for: view) {
                    NativeFilePreview(
                        kind: view.kind,
                        original: original ?? FileOriginal(name: view.name) { try Data(contentsOf: localURL) },
                        localMediaURL: localURL
                    ).id(localURL)
                } else if let original {
                    NativeFilePreview(kind: view.kind, original: original).id(original.id)
                } else {
                    state { Text("文件超过 8 MB，请在电脑上打开").foregroundStyle(Theme.nexAgentMuted) }
                }
            default:
                if let lines {
                    AgentFileSource(lines: lines, line: ref.line, endLine: ref.endLine)
                } else {
                    state { Text("正在读取…").foregroundStyle(Theme.nexAgentMuted) }
                }
            }
        } else {
            state { Text("正在读取…").foregroundStyle(Theme.nexAgentMuted) }
        }
    }

    private func state<Content: View>(@ViewBuilder _ content: () -> Content) -> some View {
        VStack(spacing: 10) { content() }
            .font(.callout)
            .padding(24)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func footer(_ view: CliFileView) -> String {
        let device = session.flatMap { session in model.devices.first { $0.id == session.deviceId }?.name }
        let partial = view.truncated && (view.kind != .image || mode == .source || original == nil)
        let parts: [String?] = [device, view.updatedAt > 0 ? Self.ago(view.updatedAt) : nil, Self.size(view.size), partial ? "只显示开头部分" : nil]
        return parts.compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
    }

    // MARK: Loading

    private func load() async {
        view = nil; meta = nil; lines = nil; error = ""; page = nil; pageError = ""; original = nil
        do {
            let file = try await model.file(target.key, path: ref.path)
            try Task.checkCancellation()
            if let content = file.content, CliFileRefs.canHaveSource(file.kind, name: file.name) {
                let spans = file.highlights
                let laidOut = await Task.detached { agentSourceLines(content, highlights: spans) }.value
                try Task.checkCancellation()
                lines = laidOut
                if file.kind == .html {
                    let parsed = await Task.detached { CliPageMeta.parse(content) }.value
                    try Task.checkCancellation()
                    meta = parsed
                    AgentPageMetas.remember(parsed, key: target.key, paths: [ref.path, file.path])
                }
            }
            if file.size <= CliFileView.rawLimit {
                original = FileOriginal(name: file.name) { [model, key = target.key, path = file.path] in
                    try await model.fileBytes(key, path: path)
                }
            }
            view = file
        } catch {
            if !Task.isCancelled { self.error = CliErrorText.text(for: error, fallback: "读取文件失败") }
        }
    }

    private func loadPage() async {
        page = nil; pageError = ""
        guard let view, view.kind == .html, mode == .preview else { return }
        do {
            let url = try await model.filePage(target.key, path: view.path)
            if !Task.isCancelled { page = url }
        } catch {
            if !Task.isCancelled { pageError = CliErrorText.text(for: error, fallback: "无法预览这个页面") }
        }
    }

    private func follow(_ next: CliFileRef, from file: String) {
        var resolved = next
        resolved.path = CliFileRefs.resolve(base: CliFileRefs.folder(file), path: next.path)
        history.append(ref)
        ref = resolved
    }

    // MARK: Actions

    private func copyPath() {
        #if os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(absolutePath, forType: .string)
        #else
        UIPasteboard.general.string = absolutePath
        #endif
        notice = "已复制路径"
    }

    private func localMediaURL(for view: CliFileView) -> URL? {
        #if os(macOS)
        guard local, view.kind == .video || view.kind == .audio else { return nil }
        let expanded = (view.path as NSString).expandingTildeInPath
        guard expanded.hasPrefix("/") else { return nil }
        var isDir: ObjCBool = false
        guard FileManager.default.fileExists(atPath: expanded, isDirectory: &isDir), !isDir.boolValue else { return nil }
        return URL(fileURLWithPath: expanded)
        #else
        return nil
        #endif
    }

    #if os(macOS)
    /// This Mac runs the session, so the file is on this disk.
    private var local: Bool {
        let id = LocalDeviceController.shared.state.deviceID
        return !id.isEmpty && session?.deviceId == id
    }

    /// Opening these would run them instead of showing them (same list as the Windows client's macOS set).
    private static let runnable: Set<String> = ["app", "command", "tool", "sh", "bash", "zsh", "csh", "pkg", "mpkg", "terminal", "workflow", "scpt", "scptd", "applescript", "action", "jar"]

    private func openLocally(reveal: Bool) {
        let path = (absolutePath as NSString).expandingTildeInPath
        guard path.hasPrefix("/"), FileManager.default.fileExists(atPath: path) else { notice = "文件不存在"; return }
        let url = URL(fileURLWithPath: path)
        if reveal { NSWorkspace.shared.activateFileViewerSelecting([url]); return }
        if Self.runnable.contains(url.pathExtension.lowercased()) || FileManager.default.isExecutableFile(atPath: path) && url.pathExtension.isEmpty {
            notice = "这类文件可能会被直接运行，请在访达中打开"
            return
        }
        if !NSWorkspace.shared.open(url) { notice = "无法打开" }
    }
    #endif

    private static func size(_ bytes: Int) -> String {
        if bytes < 1024 { return "\(bytes) B" }
        if bytes < 1024 * 1024 { return String(format: "%.1f KB", Double(bytes) / 1024) }
        return String(format: "%.1f MB", Double(bytes) / 1024 / 1024)
    }

    private static func ago(_ ms: Int) -> String {
        let minutes = Int(((Date().timeIntervalSince1970 * 1000 - Double(ms)) / 60_000).rounded())
        if minutes < 1 { return "刚刚修改" }
        if minutes < 60 { return "\(minutes) 分钟前修改" }
        let hours = Int((Double(minutes) / 60).rounded())
        if hours < 24 { return "\(hours) 小时前修改" }
        let day = Calendar.current.dateComponents([.month, .day], from: Date(timeIntervalSince1970: Double(ms) / 1000))
        return "\(day.month ?? 0)/\(day.day ?? 0) 修改"
    }
}

// MARK: - Originals shared by the assistant reader and NexAgent

/// Only lives as long as this preview. Save the original bytes, not a rendered or truncated copy.
@MainActor final class FileOriginal: Identifiable {
    let name: String
    private let fetch: @MainActor () async throws -> Data
    private var cached: Data?

    init(name: String, fetch: @escaping @MainActor () async throws -> Data) {
        let basename = CliFileRefs.fileName(name)
        self.name = ["", ".", ".."].contains(basename) ? "附件" : basename
        self.fetch = fetch
    }

    func read() async throws -> Data {
        if let cached { return cached }
        let bytes = try await fetch()
        try Task.checkCancellation()
        if bytes.count <= CliFileView.rawLimit { cached = bytes }
        return bytes
    }
}

struct FileSaveButton: View {
    let original: FileOriginal
    @State private var loading = false
    @State private var exporting = false
    @State private var data: Data?
    @State private var failure: String?

    var body: some View {
        Button { loading = true } label: {
            Group {
                if loading { ProgressView().controlSize(.small) }
                else { Image(systemName: "square.and.arrow.down") }
            }.frame(width: 28, height: 28).contentShape(Rectangle()).hitSlop()
        }
        .buttonStyle(.plain).disabled(loading).help("下载原文件").accessibilityLabel("下载原文件")
        .task(id: loading) {
            guard loading else { return }
            defer { loading = false }
            do {
                data = try await original.read()
                exporting = true
            } catch { if !Task.isCancelled { failure = message(of: error) } }
        }
        .fileExporter(isPresented: $exporting, item: data, contentTypes: [.data], defaultFilename: original.name, onCompletion: { result in
            if case .failure(let error) = result { failure = message(of: error) }
            data = nil
        }, onCancellation: { data = nil })
        .alert("下载失败", isPresented: Binding(get: { failure != nil }, set: { if !$0 { failure = nil } })) {
            Button("好", role: .cancel) {}
        } message: { Text(failure ?? "") }
    }
}

/// Native, read-only renderers. Unknown binaries never reach Quick Look, a web view or another app.
struct NativeFilePreview: View {
    let kind: CliFileKind
    let original: FileOriginal
    var localMediaURL: URL? = nil
    @State private var image: CGImage?
    @State private var vector: Image?
    @State private var player: AVPlayer?
    @State private var pdf: PDFDocument?
    @State private var temporary: URL?
    @State private var office: URL?
    @State private var error = ""

    var body: some View {
        ZStack {
            if !error.isEmpty {
                Text(error).font(.callout).foregroundStyle(.secondary).multilineTextAlignment(.center).padding()
            } else if let image {
                Image(image, scale: 1, label: Text(original.name)).resizable().scaledToFit()
                    .frame(maxWidth: CGFloat(image.width), maxHeight: CGFloat(image.height)).padding(16)
            } else if let vector {
                vector.resizable().scaledToFit().padding(16).accessibilityLabel(original.name)
            } else if let player {
                VideoPlayer(player: player)
            } else if let pdf {
                NativePDF(document: pdf)
            } else if let office {
                OfficePreview(url: office)
            } else { ProgressView() }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .task { await load() }
        .onDisappear {
            player?.pause(); player = nil; office = nil
            if let temporary { try? FileManager.default.removeItem(at: temporary) }
            temporary = nil
        }
    }

    private func load() async {
        error = ""
        guard kind != .binary || CliFileRefs.isOfficeFile(original.name) else { error = "无法预览这种文件"; return }
        if (kind == .video || kind == .audio), let localMediaURL {
            guard CliFileRefs.kindByName(original.name) == kind else { error = "无法播放此文件"; return }
            let asset = AVURLAsset(url: localMediaURL, options: [AVURLAssetReferenceRestrictionsKey: AVAssetReferenceRestrictions.forbidAll.rawValue])
            let playable = (try? await asset.load(.isPlayable)) ?? false
            guard !Task.isCancelled else { return }
            guard playable else { error = "无法播放此文件"; return }
            player = AVPlayer(playerItem: AVPlayerItem(asset: asset))
            return
        }
        do {
            let data = try await original.read()
            try Task.checkCancellation()
            switch kind {
            case .image:
                let decoded = await Task.detached { agentFileImage(data) }.value
                try Task.checkCancellation()
                if let decoded { image = decoded; return }
                // Some OS versions expose SVG through the platform image decoder but not ImageIO.
                // Never load XML as a web page; the reader still offers the source if decoding fails.
                if CliFileRefs.fileExtension(original.name) == "svg" {
                    #if os(macOS)
                    if let native = NSImage(data: data) { vector = Image(nsImage: native); return }
                    #else
                    if let native = UIImage(data: data) { vector = Image(uiImage: native); return }
                    #endif
                }
                error = "无法显示这张图片"
            case .pdf:
                guard let document = PDFDocument(data: data), !document.isLocked, document.pageCount > 0 else {
                    error = "无法预览此 PDF"; return
                }
                pdf = document
            case .binary, .video, .audio:
                let ext = CliFileRefs.fileExtension(original.name)
                if kind == .binary {
                    // Only genuine OOXML/OLE containers, never e.g. HTML renamed to .xls.
                    let modern = ["docx", "xlsx", "pptx"].contains(ext)
                    let signature: [UInt8] = modern ? [0x50, 0x4b, 0x03, 0x04] : [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1]
                    guard data.starts(with: signature) else { error = "无法预览此文档"; return }
                } else if CliFileRefs.kindByName(original.name) != kind || data.starts(with: "#EXTM3U".utf8) {
                    error = "无法播放此文件"; return
                }
                let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString).appendingPathExtension(ext)
                try data.write(to: url, options: .atomic)
                temporary = url
                if kind == .binary {
                    #if os(iOS)
                    guard QLPreviewController.canPreview(url as NSURL) else { error = "无法预览此文档"; return }
                    #endif
                    office = url
                } else {
                    // Even a local movie can contain references to other files or remote resources.
                    let asset = AVURLAsset(url: url, options: [AVURLAssetReferenceRestrictionsKey: AVAssetReferenceRestrictions.forbidAll.rawValue])
                    let playable = (try? await asset.load(.isPlayable)) ?? false
                    try Task.checkCancellation()
                    guard playable else { error = "无法播放此文件"; return }
                    player = AVPlayer(playerItem: AVPlayerItem(asset: asset))
                }
            default: error = "无法预览这种文件"
            }
        } catch { if !Task.isCancelled { self.error = message(of: error) } }
    }
}

@MainActor private struct NativePDF {
    let document: PDFDocument
    final class Coordinator: NSObject, PDFViewDelegate {
        // PDFKit otherwise hands links in the document to the system.
        func pdfViewWillClick(onLink sender: PDFView, with url: URL) {}
    }
    func makeCoordinator() -> Coordinator { Coordinator() }
    func makeView(_ delegate: Coordinator) -> PDFView {
        let view = PDFView()
        view.delegate = delegate
        view.document = document
        view.autoScales = true
        return view
    }
}

#if os(macOS)
extension NativePDF: NSViewRepresentable {
    func makeNSView(context: Context) -> PDFView { makeView(context.coordinator) }
    func updateNSView(_ view: PDFView, context: Context) {}
}

private struct OfficePreview: NSViewRepresentable {
    let url: URL
    func makeNSView(context: Context) -> NSView {
        let view: QLPreviewView? = QLPreviewView(frame: .zero, style: .normal)
        guard let view else { return NSTextField(labelWithString: "无法预览此文档") }
        view.autostarts = false
        view.previewItem = url as NSURL
        return view
    }
    func updateNSView(_ view: NSView, context: Context) {}
    static func dismantleNSView(_ view: NSView, coordinator: ()) { (view as? QLPreviewView)?.close() }
}
#else
extension NativePDF: UIViewRepresentable {
    func makeUIView(context: Context) -> PDFView { makeView(context.coordinator) }
    func updateUIView(_ view: PDFView, context: Context) {}
}
#endif

// MARK: - Source

/// A text file split into lines, each a run of plain and syntax-coloured pieces.
private struct AgentSourceLines: Sendable {
    struct Segment: Sendable {
        let text: String
        let kind: String?
    }
    let lines: [[Segment]]
}

/// Lines of `content` (a trailing `\r` dropped) with the highlight spans (UTF-16 offsets) cut at line ends.
private func agentSourceLines(_ content: String, highlights: [CliFileSpan]) -> AgentSourceLines {
    let units = Array(content.utf16)
    var bounds: [(start: Int, end: Int)] = []
    var start = 0
    for index in units.indices where units[index] == 10 {
        bounds.append((start, index > start && units[index - 1] == 13 ? index - 1 : index))
        start = index + 1
    }
    bounds.append((start, units.count))
    var spans: [CliFileSpan] = []
    var reached = 0
    for span in highlights.sorted(by: { $0.start < $1.start }) where span.start >= reached && span.end > span.start && span.end <= units.count {
        spans.append(span)
        reached = span.end
    }
    func text(_ from: Int, _ to: Int) -> String { String(decoding: units[from..<to], as: UTF16.self) }
    var lines: [[AgentSourceLines.Segment]] = []
    lines.reserveCapacity(bounds.count)
    var first = 0
    for (lineStart, lineEnd) in bounds {
        while first < spans.count && spans[first].end <= lineStart { first += 1 }
        var segments: [AgentSourceLines.Segment] = []
        var offset = lineStart
        var index = first
        while index < spans.count && spans[index].start < lineEnd {
            let from = max(spans[index].start, offset), to = min(spans[index].end, lineEnd)
            if from > offset { segments.append(AgentSourceLines.Segment(text: text(offset, from), kind: nil)) }
            if to > from {
                segments.append(AgentSourceLines.Segment(text: text(from, to), kind: spans[index].kind))
                offset = to
            }
            index += 1
        }
        if lineEnd > offset { segments.append(AgentSourceLines.Segment(text: text(offset, lineEnd), kind: nil)) }
        lines.append(segments)
    }
    return AgentSourceLines(lines: lines)
}

private func agentFileImage(_ data: Data) -> CGImage? {
    guard let source = CGImageSourceCreateWithData(data as CFData, [kCGImageSourceShouldCache: false] as CFDictionary) else { return nil }
    return CGImageSourceCreateThumbnailAtIndex(source, 0, [
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceCreateThumbnailWithTransform: true,
        kCGImageSourceThumbnailMaxPixelSize: 4096,
    ] as CFDictionary)
}

/// Monospaced source with a line gutter, scrolling both ways; the referenced lines are marked and scrolled to.
private struct AgentFileSource: View {
    let lines: AgentSourceLines
    let line: Int?
    let endLine: Int?

    #if os(macOS)
    private static let fontSize: CGFloat = 12
    #else
    private static let fontSize: CGFloat = 12.5
    #endif

    var body: some View {
        let count = lines.lines.count
        let target = line.flatMap { $0 <= count ? $0 : nil }
        let marked: ClosedRange<Int>? = target.map { $0...min(max(endLine ?? $0, $0), count) }
        let gutter = CGFloat(String(count).count) * 7.5 + 6
        GeometryReader { geo in
            ScrollViewReader { proxy in
                ScrollView([.horizontal, .vertical]) {
                    LazyVStack(alignment: .leading, spacing: 0) {
                        ForEach(0..<count, id: \.self) { index in
                            row(index, gutter: gutter, marked: marked?.contains(index + 1) == true)
                                .frame(minWidth: geo.size.width, alignment: .leading)
                                .id(index + 1)
                        }
                    }
                    .padding(.vertical, 8)
                }
                .task(id: target) {
                    guard let target else { return }
                    try? await Task.sleep(for: .milliseconds(60))
                    proxy.scrollTo(target, anchor: UnitPoint(x: 0, y: 0.3))
                }
            }
        }
    }

    private func row(_ index: Int, gutter: CGFloat, marked: Bool) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 12) {
            Text(String(index + 1))
                .font(.system(size: Self.fontSize - 1, design: .monospaced))
                .foregroundStyle(Theme.nexAgentMuted.opacity(0.7))
                .frame(width: gutter, alignment: .trailing)
            Text(attributed(lines.lines[index]))
                .font(.system(size: Self.fontSize, design: .monospaced))
                .foregroundStyle(Theme.nexAgentInk)
                .fixedSize(horizontal: true, vertical: false)
                .textSelection(.enabled)
        }
        .padding(.leading, 6).padding(.trailing, 16).padding(.vertical, 1)
        .background(marked ? Theme.nexAgentAccent.opacity(0.14) : Color.clear)
    }

    private func attributed(_ segments: [AgentSourceLines.Segment]) -> AttributedString {
        guard !segments.isEmpty else { return AttributedString(" ") }
        var result = AttributedString()
        for segment in segments {
            var part = AttributedString(segment.text)
            if let kind = segment.kind, let color = Self.color(kind) { part.foregroundColor = color }
            result.append(part)
        }
        return result
    }

    private static func color(_ kind: String) -> Color? {
        switch kind {
        case "keyword": return Color.purple
        case "type": return Color.teal
        case "property": return Color.blue
        case "string", "added": return Color.green
        case "number": return Color.orange
        case "comment": return Theme.nexAgentMuted
        case "heading": return Color.indigo
        case "removed": return Color.red
        default: return nil
        }
    }
}

// MARK: - Page

/// An HTML file run as a page. Core serves it and its folder under a capability path with a CSP
/// sandbox (an opaque origin), so no cookie, storage or script bridge is shared; CDN resources load.
/// Navigation stays inside the page's site; other web links open in the browser.
@MainActor private struct AgentFilePage {
    let url: URL

    func makeCoordinator() -> AgentFilePageCoordinator { AgentFilePageCoordinator() }

    func makeWebView(_ coordinator: AgentFilePageCoordinator) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        configuration.preferences.javaScriptCanOpenWindowsAutomatically = false
        let view = WKWebView(frame: .zero, configuration: configuration)
        view.navigationDelegate = coordinator
        coordinator.site = AgentFilePageCoordinator.sitePrefix(of: url)
        view.load(URLRequest(url: url))
        return view
    }
}

#if os(macOS)
extension AgentFilePage: NSViewRepresentable {
    func makeNSView(context: Context) -> WKWebView { makeWebView(context.coordinator) }
    func updateNSView(_ view: WKWebView, context: Context) {}
    static func dismantleNSView(_ view: WKWebView, coordinator: AgentFilePageCoordinator) {
        view.stopLoading()
        view.navigationDelegate = nil
    }
}
#else
extension AgentFilePage: UIViewRepresentable {
    func makeUIView(context: Context) -> WKWebView { makeWebView(context.coordinator) }
    func updateUIView(_ view: WKWebView, context: Context) {}
    static func dismantleUIView(_ view: WKWebView, coordinator: AgentFilePageCoordinator) {
        view.stopLoading()
        view.navigationDelegate = nil
    }
}
#endif

@MainActor private final class AgentFilePageCoordinator: NSObject, WKNavigationDelegate {
    /// `https://core/api/cli-agents/site/<token>/`: the previewed page and its folder.
    var site = ""

    static func sitePrefix(of url: URL) -> String {
        let text = url.absoluteString
        guard let marker = text.range(of: "/api/cli-agents/site/") else { return text }
        let rest = text[marker.upperBound...]
        guard let slash = rest.firstIndex(of: "/") else { return text }
        return String(text[..<text.index(after: slash)])
    }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction, decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        // frames inside the page load what its CSP allows
        if let frame = action.targetFrame, !frame.isMainFrame { decisionHandler(.allow); return }
        if action.targetFrame != nil, !site.isEmpty, let url = action.request.url, url.absoluteString.hasPrefix(site) {
            decisionHandler(.allow); return
        }
        if let url = action.request.url, Markdown.isOpenable(url), action.navigationType == .linkActivated || action.targetFrame == nil {
            #if os(macOS)
            NSWorkspace.shared.open(url)
            #else
            UIApplication.shared.open(url)
            #endif
        }
        decisionHandler(.cancel)
    }
}
