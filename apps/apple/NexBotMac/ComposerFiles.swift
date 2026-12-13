import SwiftUI
import AppKit
import UniformTypeIdentifiers
import NexClientKit

/// Native file handling of the composer: picking, dropping, saving and the attachment views.
enum FilePanels {
    /// 添加文件: the system multi-select picker. Calls `done` with the chosen URLs (empty when cancelled).
    @MainActor static func pickFiles(done: @escaping ([URL]) -> Void) {
        let panel = NSOpenPanel()
        panel.allowsMultipleSelection = true
        panel.canChooseDirectories = false
        panel.canChooseFiles = true
        panel.message = "最多添加 5 个附件，图片和普通文件 5 MB，视频 25 MB，压缩包 100 MB"
        let finish: (NSApplication.ModalResponse) -> Void = { done($0 == .OK ? panel.urls : []) }
        if let window = NSApp.keyWindow { panel.beginSheetModal(for: window, completionHandler: finish) } else { panel.begin(completionHandler: finish) }
    }

    /// Asks where to save `data` under the suggested `filename`. Returns the written URL, nil when cancelled.
    @MainActor static func save(_ data: Data, suggested filename: String) throws -> URL? {
        let panel = NSSavePanel()
        panel.nameFieldStringValue = filename
        panel.canCreateDirectories = true
        guard panel.runModal() == .OK, let url = panel.url else { return nil }
        try data.write(to: url, options: .atomic)
        return url
    }
}

extension ConversationStore {
    /// Uploads files from disk one after another. Folders are skipped; reads at most maxBytes + 1 so an
    /// oversized file is rejected by the kit without loading the full payload.
    func addFiles(_ urls: [URL]) async {
        for url in urls {
            let name = url.lastPathComponent
            let maxRead = ChatAttachment.maxBytes(forFileName: name) + 1
            let data: Data? = await Task.detached {
                if (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true { return nil }
                guard let handle = try? FileHandle(forReadingFrom: url) else { return nil }
                defer { try? handle.close() }
                return (try? handle.read(upToCount: maxRead)) ?? Data()
            }.value
            guard let data else { continue }
            await addAttachment(name: name, data: data)
        }
    }
}

/// Lays children out left to right, wrapping to new rows.
struct FlowLayout: Layout {
    var spacing: CGFloat = 8
    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let rows = arrange(width: proposal.width ?? .infinity, subviews: subviews)
        return CGSize(width: rows.map(\.width).max() ?? 0, height: rows.last.map { $0.y + $0.height } ?? 0)
    }
    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        for row in arrange(width: bounds.width, subviews: subviews) {
            for item in row.items { subviews[item.index].place(at: CGPoint(x: bounds.minX + item.x, y: bounds.minY + row.y), proposal: .unspecified) }
        }
    }
    private struct Row { var items: [(index: Int, x: CGFloat)] = []; var y: CGFloat = 0, width: CGFloat = 0, height: CGFloat = 0 }
    private func arrange(width: CGFloat, subviews: Subviews) -> [Row] {
        var rows: [Row] = [Row()]
        for index in subviews.indices {
            let size = subviews[index].sizeThatFits(.unspecified)
            if !rows[rows.count - 1].items.isEmpty, rows[rows.count - 1].width + spacing + size.width > width {
                let previous = rows[rows.count - 1]
                rows.append(Row(y: previous.y + previous.height + spacing))
            }
            var row = rows[rows.count - 1]
            let x = row.items.isEmpty ? 0 : row.width + spacing
            row.items.append((index, x)); row.width = x + size.width; row.height = max(row.height, size.height)
            rows[rows.count - 1] = row
        }
        return rows
    }
}

/// Files waiting in the composer, with direct removal on every picture and video.
struct AttachmentChips: View {
    let conversation: ConversationStore
    let onOpenImage: (ChatImagePreview) -> Void
    let onOpenVideo: (ChatVideoPreview) -> Void

    var body: some View {
        FlowLayout(spacing: 8) {
            ForEach(conversation.attachments) { file in
                if file.isVideo {
                    MacComposerVideoTile(file: file, conversation: conversation, onOpenVideo: onOpenVideo)
                } else if file.preview != nil {
                    picture(file)
                } else {
                    chip(file)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityLabel("待发送的附件")
    }

    private func picture(_ file: PendingAttachment) -> some View {
        ZStack(alignment: .topTrailing) {
            if let preview = file.preview, let image = NSImage(data: preview) {
                Button {
                    if file.canRetry {
                        Task { await conversation.retryAttachment(file) }
                    } else {
                        let imageDrafts = conversation.attachments.filter { !$0.isVideo && $0.preview != nil }
                        let items: [ChatImagePreviewItem] = imageDrafts.compactMap { draft in
                            guard let bytes = draft.preview, let nsImage = NSImage(data: bytes) else { return nil }
                            return ChatImagePreviewItem(
                                id: draft.id,
                                initialImage: nsImage,
                                initialAnimationData: bytes,
                                copyData: { bytes },
                                delete: { conversation.removeAttachment(draft) }
                            )
                        }
                        let idx = items.firstIndex { $0.id == file.id } ?? 0
                        if !items.isEmpty {
                            onOpenImage(ChatImagePreview(items: items, initialIndex: idx))
                        } else {
                            onOpenImage(ChatImagePreview(image: image, animationData: preview, delete: { conversation.removeAttachment(file) }))
                        }
                    }
                } label: {
                    ChatAnimatedImage(still: Image(nsImage: image), data: preview, contentMode: .fit, maxPixels: 192)
                        .frame(width: 96, height: 96).background(Theme.secondary)
                        .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(file.errorMessage != nil ? Theme.danger.opacity(0.6) : Theme.border))
                        .overlay {
                            if file.isUploading { ProgressView().controlSize(.small) }
                            else if file.errorMessage != nil {
                                VStack(spacing: 3) {
                                    Image(systemName: file.canRetry ? "arrow.clockwise.circle.fill" : "exclamationmark.circle.fill")
                                        .font(.system(size: 18)).foregroundStyle(.white)
                                    if file.canRetry { Text("重试").font(.system(size: 10, weight: .semibold)).foregroundStyle(.white) }
                                }
                                .padding(8)
                                .background(Theme.danger.opacity(0.85), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                            }
                        }
                }
                .buttonStyle(.plain)
                .help(file.canRetry ? "上传失败，点击重试：\(file.errorMessage ?? "")" : (file.errorMessage ?? file.name))
                .accessibilityLabel(file.canRetry ? "重试上传 \(file.name)" : "查看图片 \(file.name)")
            } else { ComposerImagePlaceholder(uploading: file.isUploading) }
            Button { conversation.removeAttachment(file) } label: {
                Image(systemName: "xmark").font(.system(size: 10, weight: .bold))
                    .foregroundStyle(.white).frame(width: 26, height: 26)
                    .background(Color(white: 0.13), in: Circle())
                    .overlay(Circle().strokeBorder(Theme.card, lineWidth: 2))
            }
            .buttonStyle(.plain).disabled(conversation.isSending).offset(x: 5, y: -5)
            .help("移除 \(file.name)").accessibilityLabel("移除 \(file.name)")
        }.padding(5)
    }

    private func chip(_ file: PendingAttachment) -> some View {
        HStack(spacing: 8) {
            if file.isUploading { ProgressView().controlSize(.small).scaleEffect(0.6).frame(width: 16, height: 16) }
            else if file.errorMessage != nil { Image(systemName: "exclamationmark.triangle.fill").font(.system(size: 13)).foregroundStyle(Theme.danger) }
            else { Image(systemName: "doc.text").font(.system(size: 14)).foregroundStyle(Theme.foreground) }
            VStack(alignment: .leading, spacing: 1) {
                Text(file.name).font(.system(size: 12)).lineLimit(1).truncationMode(.middle)
                if file.isUploading { Text("正在上传…").font(.system(size: 10)).foregroundStyle(Theme.muted) }
                if let message = file.errorMessage {
                    if file.canRetry {
                        Button { Task { await conversation.retryAttachment(file) } } label: {
                            HStack(spacing: 3) {
                                Image(systemName: "arrow.clockwise").font(.system(size: 9))
                                Text("点击重试 · \(message)").lineLimit(1)
                            }
                            .font(.system(size: 10)).foregroundStyle(Theme.danger)
                        }
                        .buttonStyle(.plain)
                    } else {
                        Text(message).font(.system(size: 10)).foregroundStyle(Theme.danger).lineLimit(2)
                    }
                }
            }
            Button { conversation.removeAttachment(file) } label: {
                Image(systemName: "xmark").font(.system(size: 10, weight: .medium)).foregroundStyle(Theme.muted)
                    .frame(width: 20, height: 20).contentShape(Rectangle())
            }
            .buttonStyle(.plain).disabled(conversation.isSending)
            .help("移除 \(file.name)").accessibilityLabel("移除 \(file.name)")
        }
        .padding(.horizontal, 10).padding(.vertical, 7).frame(maxWidth: 260, alignment: .leading)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(file.errorMessage != nil ? Theme.danger.opacity(0.5) : Theme.border))
    }
}

private struct MacComposerVideoTile: View {
    let file: PendingAttachment
    let conversation: ConversationStore
    let onOpenVideo: (ChatVideoPreview) -> Void
    @State private var info: VideoPreviewInfo?

    var body: some View {
        ZStack(alignment: .topTrailing) {
            Button {
                if file.canRetry {
                    Task { await conversation.retryAttachment(file) }
                } else if let data = file.preview, let url = try? VideoPreviewInfo.writeTempVideo(data: data, name: file.name) {
                    onOpenVideo(ChatVideoPreview(url: url, name: file.name, cleanupURL: true, delete: {
                        conversation.removeAttachment(file)
                    }))
                }
            } label: {
                ZStack {
                    if let cgImage = info?.thumbnail {
                        Image(cgImage, scale: 1, label: Text(file.name))
                            .resizable()
                            .scaledToFill()
                    } else {
                        Color.black.opacity(0.85)
                            .overlay { Image(systemName: "film").font(.system(size: 18)).foregroundStyle(.white.opacity(0.7)) }
                    }
                    if !file.isUploading && file.errorMessage == nil {
                        VideoThumbnailBadge(compact: true)
                    }
                }
                .frame(width: 96, height: 96)
                .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(file.errorMessage != nil ? Theme.danger.opacity(0.6) : Theme.border))
                .overlay {
                    if file.isUploading {
                        ProgressView().controlSize(.small)
                    } else if file.errorMessage != nil {
                        VStack(spacing: 3) {
                            Image(systemName: file.canRetry ? "arrow.clockwise.circle.fill" : "exclamationmark.circle.fill")
                                .font(.system(size: 18)).foregroundStyle(.white)
                            if file.canRetry { Text("重试").font(.system(size: 10, weight: .semibold)).foregroundStyle(.white) }
                        }
                        .padding(8)
                        .background(Theme.danger.opacity(0.85), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                }
            }
            .buttonStyle(.plain)
            .help(file.canRetry ? "上传失败，点击重试：\(file.errorMessage ?? "")" : (file.errorMessage ?? file.name))
            .accessibilityLabel(file.canRetry ? "重试上传 \(file.name)" : "预览视频 \(file.name)")

            Button { conversation.removeAttachment(file) } label: {
                Image(systemName: "xmark").font(.system(size: 10, weight: .bold))
                    .foregroundStyle(.white).frame(width: 26, height: 26)
                    .background(Color(white: 0.13), in: Circle())
                    .overlay(Circle().strokeBorder(Theme.card, lineWidth: 2))
            }
            .buttonStyle(.plain).disabled(conversation.isSending).offset(x: 5, y: -5)
            .help("移除 \(file.name)").accessibilityLabel("移除 \(file.name)")
        }
        .padding(5)
        .task(id: file.id) {
            guard let bytes = file.preview else { return }
            let result = await VideoPreviewInfo.load(data: bytes, name: file.name, maxDimension: 240)
            if !Task.isCancelled { info = result }
        }
    }
}

private struct ComposerImagePlaceholder: View {
    let uploading: Bool
    @State private var pulse = false

    var body: some View {
        RoundedRectangle(cornerRadius: 12, style: .continuous)
            .fill(Theme.secondary)
            .frame(width: 96, height: 96)
            .overlay {
                if uploading { ProgressView().controlSize(.small) }
                else { Image(systemName: "photo").font(.system(size: 16)).foregroundStyle(Theme.muted) }
            }
            .opacity(uploading && pulse ? 0.45 : 1)
            .animation(uploading ? .easeInOut(duration: 1.05).repeatForever(autoreverses: true) : nil, value: pulse)
            .onAppear { if uploading { pulse = true } }
    }
}

/// A sent file inside a message: icon, name and download (saved through the system save panel).
struct AttachmentCard: View {
    let link: AttachmentLink
    let conversation: ConversationStore
    @State private var downloading = false
    @State private var error: String?
    @State private var hover = false

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 4) {
                Button { AgentUI.shared.reader = (conversation.botID, .attachment(link)) } label: {
                    HStack(spacing: 8) {
                        Image(systemName: "doc.text").font(.system(size: 13)).foregroundStyle(Theme.muted)
                        Text(link.name).font(.system(size: 13)).foregroundStyle(Theme.foreground).lineLimit(1).truncationMode(.middle).frame(maxWidth: 280, alignment: .leading)
                    }
                    .padding(.leading, 12).padding(.vertical, 8).contentShape(Rectangle())
                }
                .help("预览 \(link.name)").accessibilityLabel("预览 \(link.name)")
                Button(action: download) {
                    Group {
                        if downloading { ProgressView().controlSize(.small).scaleEffect(0.6) }
                        else { Image(systemName: "arrow.down.to.line").font(.system(size: 11)).foregroundStyle(Theme.muted) }
                    }.frame(width: 34, height: 30).contentShape(Rectangle())
                }
                .disabled(downloading).help("下载 \(link.name)").accessibilityLabel("下载 \(link.name)")
            }
            .buttonStyle(.plain).onHover { hover = $0 }
            .background(hover ? Theme.secondary : Theme.card, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.border))
            if let error { Text(error).font(.system(size: 11)).foregroundStyle(Theme.danger).textSelection(.enabled) }
        }
    }

    private func download() {
        guard !downloading else { return }
        downloading = true; error = nil
        Task {
            defer { downloading = false }
            do {
                let file = try await conversation.download(link)
                _ = try FilePanels.save(file.data, suggested: file.filename == "attachment" ? CliFileRefs.fileName(link.name) : file.filename)
            } catch { self.error = message(of: error) }
        }
    }

    #if DEBUG
    /// DEBUG: download without a save panel; returns the file name Core suggested.
    static func debugDownload(_ link: AttachmentLink, conversation: ConversationStore, to path: String) async throws -> String {
        let file = try await conversation.download(link)
        try file.data.write(to: URL(fileURLWithPath: path))
        return file.filename
    }
    #endif
}

/// A sent or generated picture, loaded through Core.
/// Falls back to the file card when the bytes are not an image.
struct AttachmentThumbnail: View {
    let link: AttachmentLink
    let conversation: ConversationStore
    let messageID: String
    let onOpen: (ChatImagePreview) -> Void
    var onOpenGallery: ((AttachmentLink, NSImage, Data?) -> Void)? = nil
    @State private var image: NSImage?
    @State private var data: Data?
    @State private var failed = false

    var body: some View {
        Group {
            if let image {
                let size = chatImageSize(image.size)
                ChatAnimatedImage(still: Image(nsImage: image), data: data, contentMode: .fit, maxPixels: 480)
                    .frame(width: size.width, height: size.height)
                    .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .contentShape(Rectangle())
                    .onTapGesture(perform: open)
                    .contextMenu {
                        Button { copy() } label: { Label("复制图片", systemImage: "doc.on.doc") }
                        Button { save() } label: { Label("下载图片…", systemImage: "arrow.down.to.line") }
                    }
                    .help(link.name).accessibilityLabel(link.name).accessibilityAddTraits(.isButton)
            } else if failed {
                AttachmentCard(link: link, conversation: conversation)
            } else {
                RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Theme.card)
                    .frame(width: 240, height: 160)
                    .overlay(ProgressView().controlSize(.small))
            }
        }
        .task(id: link.id) {
            do {
                let bytes = try await conversation.image(link)
                data = bytes; image = NSImage(data: bytes); failed = image == nil
            } catch { failed = true }
        }
    }

    private var fileName: String { link.name.contains(".") ? link.name : link.name + ".png" }
    private func copy() {
        Task { @MainActor in
            if let original = try? await conversation.download(link), ImageClipboard.copy(data: original.data) {
                return
            }
            if let image { _ = ImageClipboard.copy(image: image, data: data) }
        }
    }
    private func save() {
        Task { @MainActor in
            do {
                let original = try await conversation.download(link)
                let suggested = original.filename == "attachment" ? fileName : original.filename
                _ = try FilePanels.save(original.data, suggested: suggested)
            } catch {
                if let data { _ = try? FilePanels.save(data, suggested: fileName) }
            }
        }
    }
    private func open() {
        guard let image else { return }
        if let onOpenGallery {
            onOpenGallery(link, image, data)
            return
        }
        onOpen(ChatImagePreview(image: image, animationData: data, copyData: {
            if let original = try? await conversation.download(link) { return original.data }
            return data
        }, save: {
            let original = try await conversation.download(link)
            let suggested = original.filename == "attachment" ? fileName : original.filename
            _ = try FilePanels.save(original.data, suggested: suggested)
        }, delete: {
            try await conversation.deleteImage(link, messageID: messageID)
        }))
    }
}

/// A sent or generated video, loaded through Core with frame thumbnail, playback viewer, save, and delete.
struct VideoAttachmentThumbnail: View {
    let link: AttachmentLink
    let conversation: ConversationStore
    let messageID: String
    let onOpen: (ChatVideoPreview) -> Void
    @State private var fileURL: URL?
    @State private var contentType: String?
    @State private var previewInfo: VideoPreviewInfo?
    @State private var failed = false

    var body: some View {
        Group {
            if let fileURL {
                ZStack {
                    if let cgImage = previewInfo?.thumbnail {
                        Image(cgImage, scale: 1, label: Text(link.name))
                            .resizable()
                            .scaledToFill()
                    } else {
                        Color.black.opacity(0.85)
                            .overlay { Image(systemName: "film").font(.system(size: 24)).foregroundStyle(.white.opacity(0.75)) }
                    }
                    VideoThumbnailBadge(durationText: previewInfo?.durationText)
                }
                .frame(width: 240, height: 160)
                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                .contentShape(Rectangle())
                .onTapGesture { open(fileURL) }
                .contextMenu { Button("存储视频…") { save(fileURL) } }
                .help(link.name)
                .accessibilityLabel("播放视频 \(link.name)")
                .accessibilityAddTraits(.isButton)
            } else if failed {
                AttachmentCard(link: link, conversation: conversation)
            } else {
                RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Theme.card)
                    .frame(width: 240, height: 160)
                    .overlay(ProgressView().controlSize(.small))
            }
        }
        .task(id: link.id) {
            do {
                let loaded = try await conversation.video(link)
                guard !Task.isCancelled else { return }
                fileURL = loaded.url
                contentType = loaded.contentType
                let info = await VideoPreviewInfo.load(url: loaded.url, maxDimension: 480)
                if !Task.isCancelled { previewInfo = info }
            } catch {
                if !Task.isCancelled { failed = true }
            }
        }
    }

    private func save(_ url: URL) {
        Task { @MainActor in
            _ = try? await VideoMediaSave.saveVideoFile(at: url, suggestedName: link.name, contentType: contentType)
        }
    }

    private func open(_ url: URL) {
        onOpen(ChatVideoPreview(url: url, name: link.name, contentType: contentType, delete: {
            try await conversation.deleteImage(link, messageID: messageID)
        }))
    }
}

struct ChatImagePreviewItem: Identifiable {
    let id: String
    var initialImage: NSImage? = nil
    var initialAnimationData: Data? = nil
    var load: (@MainActor () async throws -> (image: NSImage, animationData: Data?))? = nil
    var copyData: (@MainActor () async throws -> Data?)? = nil
    var save: (@MainActor () async throws -> Void)? = nil
    var delete: (@MainActor () async throws -> Void)? = nil
}

/// What the in-window picture viewer is showing. Supports one or more images with previous/next browsing.
struct ChatImagePreview: Identifiable {
    let id = UUID()
    let items: [ChatImagePreviewItem]
    let initialIndex: Int

    init(items: [ChatImagePreviewItem], initialIndex: Int = 0) {
        self.items = items
        self.initialIndex = items.isEmpty ? 0 : max(0, min(initialIndex, items.count - 1))
    }

    init(
        image: NSImage,
        animationData: Data? = nil,
        copyData: (@MainActor () async throws -> Data?)? = nil,
        save: (@MainActor () async throws -> Void)? = nil,
        delete: (@MainActor () async throws -> Void)? = nil
    ) {
        self.items = [ChatImagePreviewItem(
            id: UUID().uuidString,
            initialImage: image,
            initialAnimationData: animationData,
            copyData: copyData,
            save: save,
            delete: delete
        )]
        self.initialIndex = 0
    }
}

struct ChatImageViewer: View {
    let preview: ChatImagePreview
    let onClose: () -> Void
    @State private var items: [ChatImagePreviewItem]
    @State private var currentIndex: Int
    @State private var loadedImages: [String: (image: NSImage, data: Data?)] = [:]
    @State private var failedIDs: Set<String> = []
    @State private var deleting = false
    @State private var saving = false
    @State private var copying = false
    @State private var copied = false
    @State private var notice = ""
    @State private var error = ""

    init(preview: ChatImagePreview, onClose: @escaping () -> Void) {
        self.preview = preview
        self.onClose = onClose
        _items = State(initialValue: preview.items)
        _currentIndex = State(initialValue: preview.initialIndex)
    }

    private var safeIndex: Int { items.isEmpty ? 0 : max(0, min(currentIndex, items.count - 1)) }
    private var current: ChatImagePreviewItem? { items.isEmpty ? nil : items[safeIndex] }
    private var hasMultiple: Bool { items.count > 1 }
    private var hasPrev: Bool { hasMultiple && safeIndex > 0 }
    private var hasNext: Bool { hasMultiple && safeIndex < items.count - 1 }

    private var currentMedia: (image: NSImage, data: Data?)? {
        guard let current else { return nil }
        if let loaded = loadedImages[current.id] { return loaded }
        if let image = current.initialImage { return (image, current.initialAnimationData) }
        return nil
    }

    var body: some View {
        ZStack {
            Color.black.opacity(0.16).background(.ultraThinMaterial).ignoresSafeArea()
                .onTapGesture(perform: onClose)
            Group {
                if let media = currentMedia {
                    ChatAnimatedImage(still: Image(nsImage: media.image), data: media.data, contentMode: .fit, maxPixels: 1280)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .padding(32)
                        .contextMenu {
                            Button { copyCurrent() } label: { Label("复制图片", systemImage: "doc.on.doc") }
                            if let saveAction = current?.save {
                                Button { saveOriginal(saveAction) } label: { Label("下载图片…", systemImage: "arrow.down.to.line") }
                            }
                        }
                } else if let current, failedIDs.contains(current.id) {
                    VStack(spacing: 8) {
                        Image(systemName: "photo").font(.system(size: 28)).foregroundStyle(Theme.muted)
                        Text("无法加载图片").font(.system(size: 13)).foregroundStyle(Theme.muted)
                    }
                } else {
                    ProgressView().controlSize(.regular)
                }
            }
            .overlay(alignment: .topTrailing) {
                HStack(spacing: 8) {
                    Button { copyCurrent() } label: {
                        Group {
                            if copying { ProgressView().controlSize(.small) }
                            else { Image(systemName: copied ? "checkmark" : "doc.on.doc").font(.system(size: 13, weight: .semibold)) }
                        }
                        .frame(width: 34, height: 34)
                        .foregroundStyle(.white)
                        .background(.black.opacity(0.55), in: Circle())
                    }
                    .buttonStyle(.plain)
                    .disabled(copying || deleting || currentMedia == nil)
                    .help(copied ? "已复制" : "复制图片").accessibilityLabel("复制图片")

                    if let saveAction = current?.save {
                        Button { saveOriginal(saveAction) } label: {
                            Group {
                                if saving { ProgressView().controlSize(.small) }
                                else { Image(systemName: "arrow.down.to.line").font(.system(size: 13, weight: .semibold)) }
                            }
                            .frame(width: 34, height: 34)
                            .foregroundStyle(.white)
                            .background(.black.opacity(0.55), in: Circle())
                        }
                        .buttonStyle(.plain)
                        .disabled(saving || deleting)
                        .help("下载图片…").accessibilityLabel("下载图片")
                    }
                    if current?.delete != nil {
                        Button(action: remove) {
                            Group {
                                if deleting { ProgressView().controlSize(.small) }
                                else { Image(systemName: "trash").font(.system(size: 13, weight: .semibold)) }
                            }
                            .frame(width: 34, height: 34)
                            .foregroundStyle(.white)
                            .background(.black.opacity(0.55), in: Circle())
                        }
                        .buttonStyle(.plain)
                        .disabled(deleting)
                        .help("删除图片").accessibilityLabel("删除图片")
                    }
                    Button { onClose() } label: {
                        Image(systemName: "xmark").font(.system(size: 13, weight: .semibold))
                            .frame(width: 34, height: 34)
                            .foregroundStyle(.white)
                            .background(.black.opacity(0.55), in: Circle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("关闭图片预览")
                }
                .padding(.top, 16).padding(.trailing, 16)
            }
            if hasMultiple {
                HStack {
                    Button { step(-1) } label: {
                        Image(systemName: "chevron.left").font(.system(size: 16, weight: .semibold))
                            .frame(width: 40, height: 40)
                            .foregroundStyle(.white)
                            .background(.black.opacity(hasPrev ? 0.55 : 0.22), in: Circle())
                    }
                    .buttonStyle(.plain)
                    .disabled(!hasPrev || deleting)
                    .keyboardShortcut(.leftArrow, modifiers: [])
                    .help("上一张").accessibilityLabel("上一张")
                    Spacer()
                    Button { step(1) } label: {
                        Image(systemName: "chevron.right").font(.system(size: 16, weight: .semibold))
                            .frame(width: 40, height: 40)
                            .foregroundStyle(.white)
                            .background(.black.opacity(hasNext ? 0.55 : 0.22), in: Circle())
                    }
                    .buttonStyle(.plain)
                    .disabled(!hasNext || deleting)
                    .keyboardShortcut(.rightArrow, modifiers: [])
                    .help("下一张").accessibilityLabel("下一张")
                }
                .padding(.horizontal, 16)

                Text("\(safeIndex + 1) / \(items.count)")
                    .font(.system(size: 12, weight: .medium).monospacedDigit())
                    .foregroundStyle(.white)
                    .padding(.horizontal, 12).padding(.vertical, 5)
                    .background(.black.opacity(0.55), in: Capsule())
                    .frame(maxHeight: .infinity, alignment: .bottom).padding(.bottom, 16)
            }
            if !error.isEmpty {
                Text(error).font(.system(size: 12)).foregroundStyle(Theme.danger)
                    .padding(.horizontal, 14).padding(.vertical, 9)
                    .background(Theme.card, in: Capsule())
                    .frame(maxHeight: .infinity, alignment: .bottom).padding(.bottom, hasMultiple ? 52 : 28)
            } else if !notice.isEmpty {
                Text(notice).font(.system(size: 12)).foregroundStyle(.white)
                    .padding(.horizontal, 14).padding(.vertical, 9)
                    .background(.black.opacity(0.75), in: Capsule())
                    .frame(maxHeight: .infinity, alignment: .bottom).padding(.bottom, hasMultiple ? 52 : 28)
            }
        }
        .onExitCommand(perform: onClose)
        .task(id: current?.id) {
            await loadCurrentIfNeeded()
        }
    }

    private func step(_ delta: Int) {
        guard !deleting, !items.isEmpty else { return }
        let next = max(0, min(safeIndex + delta, items.count - 1))
        guard next != safeIndex else { return }
        error = ""
        copied = false
        currentIndex = next
    }

    @MainActor
    private func loadCurrentIfNeeded() async {
        guard let item = current,
              item.initialImage == nil,
              loadedImages[item.id] == nil,
              let load = item.load else { return }
        do {
            let loaded = try await load()
            guard !Task.isCancelled else { return }
            loadedImages[item.id] = (image: loaded.image, data: loaded.animationData)
            failedIDs.remove(item.id)
        } catch {
            if !Task.isCancelled { failedIDs.insert(item.id) }
        }
    }

    private func copyCurrent() {
        guard !copying, !deleting, let item = current else { return }
        copying = true; error = ""
        Task { @MainActor in
            defer { copying = false }
            var copiedOK = false
            if let copyData = item.copyData, let raw = try? await copyData() {
                copiedOK = ImageClipboard.copy(data: raw)
            }
            if !copiedOK, let media = currentMedia {
                copiedOK = ImageClipboard.copy(image: media.image, data: media.data)
            }
            if copiedOK {
                copied = true
                notice = "已复制图片"
                try? await Task.sleep(for: .seconds(1.8))
                copied = false
                if notice == "已复制图片" { notice = "" }
            } else {
                error = "复制图片失败"
            }
        }
    }

    private func saveOriginal(_ action: @escaping @MainActor () async throws -> Void) {
        guard !saving else { return }
        saving = true; error = ""
        Task { @MainActor in
            defer { saving = false }
            do { try await action() }
            catch { self.error = error.localizedDescription }
        }
    }

    private func remove() {
        guard !deleting, let deleteAction = current?.delete else { return }
        let removingIndex = safeIndex
        deleting = true; error = ""
        Task { @MainActor in
            do {
                try await deleteAction()
                if items.count <= 1 {
                    onClose()
                    return
                }
                items.remove(at: removingIndex)
                currentIndex = max(0, min(removingIndex, items.count - 1))
                deleting = false
            } catch {
                self.error = error.localizedDescription
                deleting = false
            }
        }
    }
}
