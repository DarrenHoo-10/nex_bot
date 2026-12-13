import SwiftUI
import QuickLook
import UIKit
import NexClientKit

/// A temporary file handed to the share sheet or Quick Look.
struct SharedFile: Identifiable {
    let id = UUID()
    let url: URL
}

enum TempFiles {
    /// Writes `data` as `<tmp>/NexBotShare/<uuid>/<name>`; the name is reduced to a safe last path component.
    static func write(_ data: Data, name: String, fallback: String = "附件") throws -> URL {
        let cleaned = name.map { "\\/:*?\"<>|".contains($0) ? "_" : $0 }.map(String.init).joined().trimmingCharacters(in: .whitespacesAndNewlines)
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("NexBotShare", isDirectory: true).appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let url = directory.appendingPathComponent(cleaned.isEmpty || cleaned == "." || cleaned == ".." ? fallback : cleaned)
        try data.write(to: url, options: .atomic)
        return url
    }
}

/// The system share sheet for one file.
struct ShareSheet: UIViewControllerRepresentable {
    let url: URL
    func makeUIViewController(context: Context) -> UIActivityViewController { UIActivityViewController(activityItems: [url], applicationActivities: nil) }
    func updateUIViewController(_ controller: UIActivityViewController, context: Context) {}
}

/// Embedded Quick Look for an allowlisted local Office file. The reader owns navigation and saving.
struct OfficePreview: UIViewControllerRepresentable {
    let url: URL
    func makeCoordinator() -> Coordinator { Coordinator(url) }
    func makeUIViewController(context: Context) -> QLPreviewController {
        let controller = QLPreviewController()
        controller.dataSource = context.coordinator
        controller.delegate = context.coordinator
        return controller
    }
    func updateUIViewController(_ controller: QLPreviewController, context: Context) {}

    final class Coordinator: NSObject, QLPreviewControllerDataSource, QLPreviewControllerDelegate {
        let url: URL
        init(_ url: URL) { self.url = url }
        func numberOfPreviewItems(in controller: QLPreviewController) -> Int { 1 }
        func previewController(_ controller: QLPreviewController, previewItemAt index: Int) -> QLPreviewItem { url as NSURL }
        nonisolated func previewController(_ controller: QLPreviewController, shouldOpen url: URL, for item: QLPreviewItem) -> Bool { false }
    }
}

/// File icon for a name's extension.
func attachmentIcon(_ name: String) -> String {
    switch (name as NSString).pathExtension.lowercased() {
    case "png", "jpg", "jpeg", "gif", "webp", "heic": "photo"
    case "mp4", "m4v", "webm", "mov": "film"
    case "pdf": "doc.richtext"
    case "zip", "gz", "tar": "doc.zipper"
    default: "doc.text"
    }
}

/// Sent attachments of a message: pictures and videos are thumbnails, other files are cards.
struct AttachmentCards: View {
    let links: [AttachmentLink]
    let workspace: WorkspaceStore
    let conversation: ConversationStore
    let messageID: String
    var trailing = false
    var onOpenImage: ((String, AttachmentLink, UIImage, Data?) -> Void)? = nil
    @State private var loading: String?
    @State private var errorText: String?
    @Environment(Navigation.self) private var nav
    @State private var shareFile: SharedFile?
    @State private var imagePreview: ImagePreview?
    @State private var videoPreview: ChatVideoPreview?
    @State private var failedMedia: Set<String> = []

    var body: some View {
        VStack(alignment: trailing ? .trailing : .leading, spacing: 6) {
            ForEach(links) { link in
                if failedMedia.contains(link.id) { card(link) }
                else if link.isVideo {
                    VideoThumbnail(link: link, workspace: workspace, onOpen: { url, contentType in
                        videoPreview = ChatVideoPreview(url: url, name: link.name, contentType: contentType, delete: {
                            try await conversation.deleteImage(link, messageID: messageID)
                        })
                    }, onSave: { url, contentType in
                        Task { await saveVideo(url: url, name: link.name, contentType: contentType) }
                    }, onFailure: { failedMedia.insert(link.id) })
                } else if link.isImage {
                    ImageThumbnail(link: link, workspace: workspace, onOpen: { image, data in
                        if let onOpenImage {
                            onOpenImage(messageID, link, image, data)
                        } else {
                            openLocalGallery(clickedLink: link, clickedImage: image, clickedData: data)
                        }
                    }, onCopy: { image, data in
                        Task { await copyLink(link, fallbackImage: image, fallbackData: data) }
                    }, onSave: { Task { await save(link) } }, onFailure: { failedMedia.insert(link.id) })
                }
                else { card(link) }
            }
            if let errorText { Text(errorText).font(.caption).foregroundStyle(Theme.danger) }
        }
        .sheet(item: $shareFile) { file in ShareSheet(url: file.url) }
        .fullScreenCover(item: $imagePreview) { preview in NativeImageViewer(preview: preview) }
        .fullScreenCover(item: $videoPreview) { preview in ChatVideoViewer(preview: preview) { videoPreview = nil } }
        .onDebugUI { cmd, arg in
            if cmd == "openattachment", let link = links.first(where: { arg.isEmpty || $0.name.contains(arg) }) { open(link) }
        }
    }

    private func copyLink(_ link: AttachmentLink, fallbackImage: UIImage?, fallbackData: Data?) async {
        if let file = try? await workspace.downloadAttachment(id: link.id), ImageClipboard.copy(data: file.data) {
            return
        }
        if let fallbackImage { _ = ImageClipboard.copy(image: fallbackImage, data: fallbackData) }
    }

    private func openLocalGallery(clickedLink: AttachmentLink, clickedImage: UIImage, clickedData: Data?) {
        let imageLinks = links.filter { $0.isImage && !failedMedia.contains($0.id) }
        var items: [ImagePreviewItem] = []
        for itemLink in imageLinks {
            let isClicked = itemLink.id == clickedLink.id
            var loadAction: (@MainActor () async throws -> (image: UIImage, animationData: Data?))? = nil
            if !isClicked {
                loadAction = { @MainActor in
                    let bytes = try await workspace.attachmentImage(id: itemLink.id)
                    guard let loaded = UIImage(data: bytes) else { throw ImageViewerError.unreadable }
                    let anim: Data? = bytes.starts(with: [0x47, 0x49, 0x46]) ? bytes : nil
                    return (image: loaded, animationData: anim)
                }
            }
            items.append(ImagePreviewItem(
                id: "\(messageID):\(itemLink.id)",
                initialImage: isClicked ? clickedImage : nil,
                initialAnimationData: isClicked ? clickedData : nil,
                load: loadAction,
                copyData: { @MainActor in
                    if let file = try? await workspace.downloadAttachment(id: itemLink.id) { return file.data }
                    if isClicked { return clickedData }
                    return try? await workspace.attachmentImage(id: itemLink.id)
                },
                prepareSave: { @MainActor in
                    try await prepareShareURL(itemLink)
                },
                onDelete: { @MainActor in
                    try await conversation.deleteImage(itemLink, messageID: messageID)
                }
            ))
        }
        let idx = imageLinks.firstIndex { $0.id == clickedLink.id } ?? 0
        imagePreview = items.isEmpty
            ? ImagePreview(image: clickedImage, animationData: clickedData, prepareSave: { try await prepareShareURL(clickedLink) }, onDelete: { try await conversation.deleteImage(clickedLink, messageID: messageID) })
            : ImagePreview(items: items, initialIndex: idx)
    }

    private func card(_ link: AttachmentLink) -> some View {
        HStack(spacing: 0) {
            Button { open(link) } label: {
                HStack(spacing: 8) {
                    Image(systemName: attachmentIcon(link.name)).foregroundStyle(Theme.brand)
                    Text(link.name).font(.subheadline.weight(.medium)).lineLimit(1).truncationMode(.middle).foregroundStyle(Theme.foreground)
                }
                .padding(.leading, 12).frame(maxWidth: .infinity, minHeight: 44, alignment: .leading).contentShape(Rectangle())
            }
            .accessibilityLabel("预览 \(link.name)")
            Button { Task { await save(link) } } label: {
                Group {
                    if loading == link.id { ProgressView().controlSize(.small) }
                    else { Image(systemName: "arrow.down.circle").foregroundStyle(Theme.muted) }
                }.frame(width: 44, height: 44).contentShape(Rectangle())
            }
            .disabled(loading != nil).accessibilityLabel("存储 \(link.name)")
        }
        .frame(maxWidth: 260).cardStyle(radius: 10).buttonStyle(.plain)
    }

    private func open(_ link: AttachmentLink) {
        nav.push(.file(bot: conversation.botID, target: .attachment(link)))
    }

    private func prepareShareURL(_ link: AttachmentLink) async throws -> URL {
        let file = try await workspace.downloadAttachment(id: link.id)
        let name = file.filename == "attachment" ? (link.picture ? link.name + ".png" : link.name) : file.filename
        return try TempFiles.write(file.data, name: name)
    }

    private func save(_ link: AttachmentLink) async {
        loading = link.id; errorText = nil
        defer { loading = nil }
        do {
            shareFile = SharedFile(url: try await prepareShareURL(link))
        } catch { errorText = coreMessage(error) }
    }

    private func saveVideo(url: URL, name: String, contentType: String?) async {
        errorText = nil
        do {
            let shareCopy = try VideoMediaSave.prepareShareCopy(from: url, suggestedName: name, contentType: contentType)
            shareFile = SharedFile(url: shareCopy)
        } catch { errorText = coreMessage(error) }
    }
}

/// A sent or generated video, loaded through Core with frame thumbnail, duration badge, tap playback, and save.
struct VideoThumbnail: View {
    let link: AttachmentLink
    let workspace: WorkspaceStore
    let onOpen: (URL, String?) -> Void
    let onSave: (URL, String?) -> Void
    let onFailure: () -> Void
    @State private var fileURL: URL?
    @State private var contentType: String?
    @State private var info: VideoPreviewInfo?

    var body: some View {
        Button {
            if let fileURL { onOpen(fileURL, contentType) }
        } label: {
            Group {
                if fileURL != nil {
                    ZStack {
                        if let cgImage = info?.thumbnail {
                            Image(cgImage, scale: 1, label: Text(link.name))
                                .resizable()
                                .scaledToFill()
                        } else {
                            Color.black.opacity(0.85)
                                .overlay { Image(systemName: "film").font(.title3).foregroundStyle(.white.opacity(0.75)) }
                        }
                        VideoThumbnailBadge(durationText: info?.durationText)
                    }
                    .frame(width: 240, height: 160)
                    .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                } else {
                    RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Theme.card)
                        .frame(width: 240, height: 160)
                        .overlay { ProgressView() }
                }
            }
        }
        .buttonStyle(.plain)
        .contextMenu {
            if let fileURL {
                Button { onSave(fileURL, contentType) } label: { Label("存储视频", systemImage: "square.and.arrow.down") }
            }
        }
        .accessibilityLabel("视频 \(link.name)")
        .task(id: link.id) {
            do {
                let loaded = try await workspace.attachmentVideo(id: link.id, name: link.name)
                guard !Task.isCancelled else { return }
                fileURL = loaded.url
                contentType = loaded.contentType
                let previewInfo = await VideoPreviewInfo.load(url: loaded.url, maxDimension: 480)
                if !Task.isCancelled { info = previewInfo }
            } catch {
                if !Task.isCancelled { onFailure() }
            }
        }
    }
}

/// A sent or generated picture, loaded through Core.
struct ImageThumbnail: View {
    let link: AttachmentLink
    let workspace: WorkspaceStore
    let onOpen: (UIImage, Data?) -> Void
    let onCopy: (UIImage?, Data?) -> Void
    let onSave: () -> Void
    let onFailure: () -> Void
    @State private var image: UIImage?
    @State private var animationData: Data?

    var body: some View {
        Button { if let image { onOpen(image, animationData) } } label: {
            Group {
                if let image {
                    let size = chatImageSize(image.size)
                    ChatAnimatedImage(still: Image(uiImage: image), data: animationData, contentMode: .fit, maxPixels: 480)
                        .frame(width: size.width, height: size.height)
                        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                } else {
                    RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Theme.card)
                        .frame(width: 240, height: 160)
                        .overlay { ProgressView() }
                }
            }
        }
        .buttonStyle(.plain)
        .contextMenu {
            Button { onCopy(image, animationData) } label: { Label("复制图片", systemImage: "doc.on.doc") }
            Button { onSave() } label: { Label("下载图片", systemImage: "square.and.arrow.down") }
        }
        .accessibilityLabel("图片 \(link.name)")
        .task(id: link.id) {
            do {
                let bytes = try await workspace.attachmentImage(id: link.id)
                guard !Task.isCancelled else { return }
                animationData = bytes.starts(with: [0x47, 0x49, 0x46]) ? bytes : nil
                image = UIImage(data: bytes)
                if image == nil { onFailure() }
            } catch { if !Task.isCancelled { onFailure() } }
        }
    }
}

struct ImagePreviewItem: Identifiable {
    let id: String
    var initialImage: UIImage? = nil
    var initialAnimationData: Data? = nil
    var load: (@MainActor () async throws -> (image: UIImage, animationData: Data?))? = nil
    var copyData: (@MainActor () async throws -> Data?)? = nil
    var prepareSave: (@MainActor () async throws -> URL)? = nil
    var onDelete: (@MainActor () async throws -> Void)? = nil
}

/// What the picture viewer is showing. Supports single or multi-image previous/next browsing.
struct ImagePreview: Identifiable {
    let id = UUID()
    let items: [ImagePreviewItem]
    let initialIndex: Int

    init(items: [ImagePreviewItem], initialIndex: Int = 0) {
        self.items = items
        self.initialIndex = items.isEmpty ? 0 : max(0, min(initialIndex, items.count - 1))
    }

    init(
        image: UIImage,
        animationData: Data? = nil,
        copyData: (@MainActor () async throws -> Data?)? = nil,
        prepareSave: (@MainActor () async throws -> URL)? = nil,
        onDelete: (@MainActor () async throws -> Void)? = nil
    ) {
        self.items = [ImagePreviewItem(
            id: UUID().uuidString,
            initialImage: image,
            initialAnimationData: animationData,
            copyData: copyData,
            prepareSave: prepareSave,
            onDelete: onDelete
        )]
        self.initialIndex = 0
    }
}

struct NativeImageViewer: View {
    let preview: ImagePreview
    @Environment(\.dismiss) private var dismiss
    @State private var items: [ImagePreviewItem]
    @State private var currentIndex: Int
    @State private var loadedImages: [String: (image: UIImage, data: Data?)] = [:]
    @State private var failedIDs: Set<String> = []
    @State private var deleting = false
    @State private var saving = false
    @State private var copying = false
    @State private var copied = false
    @State private var shareFile: SharedFile?
    @State private var noticeText = ""
    @State private var errorText = ""

    init(preview: ImagePreview) {
        self.preview = preview
        _items = State(initialValue: preview.items)
        _currentIndex = State(initialValue: preview.initialIndex)
    }

    private var safeIndex: Int { items.isEmpty ? 0 : max(0, min(currentIndex, items.count - 1)) }
    private var current: ImagePreviewItem? { items.isEmpty ? nil : items[safeIndex] }
    private var hasMultiple: Bool { items.count > 1 }
    private var hasPrev: Bool { hasMultiple && safeIndex > 0 }
    private var hasNext: Bool { hasMultiple && safeIndex < items.count - 1 }

    private func media(for item: ImagePreviewItem) -> (image: UIImage, data: Data?)? {
        if let loaded = loadedImages[item.id] { return loaded }
        if let image = item.initialImage { return (image, item.initialAnimationData) }
        return nil
    }

    var body: some View {
        ZStack {
            Theme.background.opacity(0.82).background(.ultraThinMaterial).ignoresSafeArea()
                .onTapGesture { dismiss() }
            if hasMultiple {
                TabView(selection: $currentIndex) {
                    ForEach(Array(items.enumerated()), id: \.element.id) { idx, item in
                        pageContent(item)
                            .tag(idx)
                    }
                }
                .tabViewStyle(.page(indexDisplayMode: .never))
                .ignoresSafeArea(edges: .bottom)
            } else if let current {
                pageContent(current)
            }

            VStack {
                HStack {
                    Spacer()
                    HStack(spacing: 8) {
                        Button { copyCurrent() } label: {
                            Group {
                                if copying { ProgressView().tint(.white) }
                                else { Image(systemName: copied ? "checkmark" : "doc.on.doc").font(.system(size: 13, weight: .semibold)) }
                            }
                            .frame(width: 34, height: 34)
                            .foregroundStyle(.white)
                            .background(.black.opacity(0.55), in: Circle())
                        }
                        .buttonStyle(.plain)
                        .disabled(copying || deleting || current.flatMap(media(for:)) == nil)
                        .accessibilityLabel("复制图片")

                        if let prepareSave = current?.prepareSave {
                            Button { save(prepareSave) } label: {
                                Group {
                                    if saving { ProgressView().tint(.white) }
                                    else { Image(systemName: "square.and.arrow.down").font(.system(size: 13, weight: .semibold)) }
                                }
                                .frame(width: 34, height: 34)
                                .foregroundStyle(.white)
                                .background(.black.opacity(0.55), in: Circle())
                            }
                            .buttonStyle(.plain)
                            .disabled(saving || deleting)
                            .accessibilityLabel("下载图片")
                        }
                        if current?.onDelete != nil {
                            Button { remove() } label: {
                                Group {
                                    if deleting { ProgressView().tint(.white) }
                                    else { Image(systemName: "trash").font(.system(size: 13, weight: .semibold)) }
                                }
                                .frame(width: 34, height: 34)
                                .foregroundStyle(.white)
                                .background(.black.opacity(0.55), in: Circle())
                            }
                            .buttonStyle(.plain)
                            .disabled(deleting)
                            .accessibilityLabel("删除图片")
                        }
                        Button { dismiss() } label: {
                            Image(systemName: "xmark").font(.system(size: 13, weight: .semibold))
                                .frame(width: 34, height: 34)
                                .foregroundStyle(.white)
                                .background(.black.opacity(0.55), in: Circle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("关闭图片预览")
                    }
                    .padding(.top, 14).padding(.trailing, 16)
                }
                Spacer()
            }

            if hasMultiple {
                HStack {
                    Button { step(-1) } label: {
                        Image(systemName: "chevron.left").font(.system(size: 15, weight: .semibold))
                            .frame(width: 38, height: 38)
                            .foregroundStyle(.white)
                            .background(.black.opacity(hasPrev ? 0.52 : 0.2), in: Circle())
                    }
                    .buttonStyle(.plain)
                    .disabled(!hasPrev || deleting)
                    .accessibilityLabel("上一张")
                    Spacer()
                    Button { step(1) } label: {
                        Image(systemName: "chevron.right").font(.system(size: 15, weight: .semibold))
                            .frame(width: 38, height: 38)
                            .foregroundStyle(.white)
                            .background(.black.opacity(hasNext ? 0.52 : 0.2), in: Circle())
                    }
                    .buttonStyle(.plain)
                    .disabled(!hasNext || deleting)
                    .accessibilityLabel("下一张")
                }
                .padding(.horizontal, 12)

                Text("\(safeIndex + 1) / \(items.count)")
                    .font(.caption.weight(.medium).monospacedDigit())
                    .foregroundStyle(.white)
                    .padding(.horizontal, 12).padding(.vertical, 5)
                    .background(.black.opacity(0.55), in: Capsule())
                    .frame(maxHeight: .infinity, alignment: .bottom).padding(.bottom, 18)
            }

            if !errorText.isEmpty {
                Text(errorText).font(.caption).foregroundStyle(Theme.danger)
                    .padding(.horizontal, 14).padding(.vertical, 9)
                    .background(Theme.card, in: Capsule())
                    .frame(maxHeight: .infinity, alignment: .bottom).padding(.bottom, hasMultiple ? 56 : 28)
            } else if !noticeText.isEmpty {
                Text(noticeText).font(.caption).foregroundStyle(.white)
                    .padding(.horizontal, 14).padding(.vertical, 9)
                    .background(.black.opacity(0.75), in: Capsule())
                    .frame(maxHeight: .infinity, alignment: .bottom).padding(.bottom, hasMultiple ? 56 : 28)
            }
        }
        .statusBarHidden()
        .sheet(item: $shareFile) { file in ShareSheet(url: file.url) }
        .onChange(of: currentIndex) { _, _ in
            copied = false
            errorText = ""
        }
    }

    @ViewBuilder
    private func pageContent(_ item: ImagePreviewItem) -> some View {
        Group {
            if let media = media(for: item) {
                ChatAnimatedImage(still: Image(uiImage: media.image), data: media.data, contentMode: .fit, maxPixels: 1280)
                    .padding(16)
                    .contextMenu {
                        Button { copyItem(item) } label: { Label("复制图片", systemImage: "doc.on.doc") }
                        if let prepareSave = item.prepareSave {
                            Button { save(prepareSave) } label: { Label("下载图片", systemImage: "square.and.arrow.down") }
                        }
                    }
            } else if failedIDs.contains(item.id) {
                VStack(spacing: 8) {
                    Image(systemName: "photo").font(.title2).foregroundStyle(Theme.muted)
                    Text("无法加载图片").font(.footnote).foregroundStyle(Theme.muted)
                }
            } else {
                ProgressView()
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .task(id: item.id) {
            await loadIfNeeded(item)
        }
    }

    private func step(_ delta: Int) {
        guard !deleting, !items.isEmpty else { return }
        let next = max(0, min(safeIndex + delta, items.count - 1))
        guard next != safeIndex else { return }
        withAnimation(.easeInOut(duration: 0.2)) { currentIndex = next }
    }

    @MainActor
    private func loadIfNeeded(_ item: ImagePreviewItem) async {
        guard item.initialImage == nil, loadedImages[item.id] == nil, let load = item.load else { return }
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
        guard let current else { return }
        copyItem(current)
    }

    private func copyItem(_ item: ImagePreviewItem) {
        guard !copying, !deleting else { return }
        copying = true; errorText = ""
        Task { @MainActor in
            defer { copying = false }
            var copiedOK = false
            if let copyData = item.copyData, let raw = try? await copyData() {
                copiedOK = ImageClipboard.copy(data: raw)
            }
            if !copiedOK, let media = media(for: item) {
                copiedOK = ImageClipboard.copy(image: media.image, data: media.data)
            }
            if copiedOK {
                copied = true
                noticeText = "已复制图片"
                try? await Task.sleep(for: .seconds(1.8))
                copied = false
                if noticeText == "已复制图片" { noticeText = "" }
            } else {
                errorText = "复制图片失败"
            }
        }
    }

    private func save(_ prepareSave: @escaping @MainActor () async throws -> URL) {
        guard !saving, !deleting else { return }
        saving = true; errorText = ""
        Task { @MainActor in
            defer { saving = false }
            do { shareFile = SharedFile(url: try await prepareSave()) }
            catch { errorText = coreMessage(error) }
        }
    }

    private func remove() {
        guard !deleting, let onDelete = current?.onDelete else { return }
        let removingIndex = safeIndex
        deleting = true; errorText = ""
        Task { @MainActor in
            do {
                try await onDelete()
                if items.count <= 1 {
                    dismiss()
                    return
                }
                items.remove(at: removingIndex)
                currentIndex = max(0, min(removingIndex, items.count - 1))
                deleting = false
            } catch {
                errorText = coreMessage(error)
                deleting = false
            }
        }
    }
}
