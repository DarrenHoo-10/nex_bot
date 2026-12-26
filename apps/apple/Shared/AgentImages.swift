import ImageIO
import SwiftUI
import UniformTypeIdentifiers
import NexClientKit
#if os(iOS)
import UIKit
import PhotosUI
#else
import AppKit
#endif

/// A non-image file attached to a NexAgent message (uploaded to the session's computer via `/attach` or inlined as UTF-8 text).
struct CliFileUpload: Sendable, Hashable, Identifiable {
    let id = UUID()
    let name: String
    let data: Data
}

/// An open session's permission modes in the + menu (its CLI's own), and when a choice takes effect.
struct AgentPermissionChoice {
    let engine: CliEngine
    let modes: [CliPermissionMode]
    let value: CliPermissionMode?
    /// set while the CLI has not taken the choice yet
    let pending: String?
    let choose: (CliPermissionMode) -> Void
}

struct AgentComposerAdd: View {
    private enum MenuPage: Equatable {
        case root
        case attach
        case permissions
    }

    @Binding var images: [CliImageUpload]
    var files: Binding<[CliFileUpload]>? = nil
    @Binding var error: String
    var openSkills: (() -> Void)?
    var openModels: (() -> Void)?
    var goalActive: Bool = false
    var onToggleGoal: (() -> Void)? = nil
    var permissions: AgentPermissionChoice?
    @State private var menuPresented = false
    @State private var menuPage: MenuPage = .root
    @State private var importerPresented = false
    @State private var menuGlide = ToneHoverGlideState()
    #if os(iOS)
    @State private var pickingPhotos = false
    @State private var photoItems: [PhotosPickerItem] = []
    #endif

    private var allowedImportTypes: [UTType] {
        if files != nil { return [.item] }
        return [.image, .movie, .mpeg4Movie, .quickTimeMovie] + [UTType(filenameExtension: "webm")].compactMap { $0 }
    }

    private func deferAfterDismiss(_ action: @escaping @MainActor () -> Void) {
        menuPresented = false
        menuPage = .root
        #if os(iOS)
        Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(160))
            action()
        }
        #else
        Task { @MainActor in
            action()
        }
        #endif
    }

    var body: some View {
        Button {
            menuPage = .root
            menuGlide.clearImmediately()
            menuPresented.toggle()
        } label: {
            ComposerAddIcon()
                .foregroundStyle(menuPresented ? Theme.foreground : Theme.nexAgentMuted)
                .background(
                    menuPresented ? Theme.wash : .clear,
                    in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
                )
        }
        .buttonStyle(TonePressStyle(.icon))
        .accessibilityLabel("添加")
        .popover(isPresented: $menuPresented, arrowEdge: .bottom) {
            popoverContent
                .presentationCompactAdaptation(.popover)
        }
        #if os(iOS)
        .photosPicker(isPresented: $pickingPhotos, selection: $photoItems, maxSelectionCount: max(1, ChatAttachment.maxCount - images.count), matching: .any(of: [.images, .videos]))
        .onChange(of: photoItems) { _, picked in
            guard !picked.isEmpty else { return }
            let items = picked
            photoItems = []
            Task {
                for (index, item) in items.enumerated() {
                    let isVideo = item.supportedContentTypes.contains { $0.conforms(to: .movie) || $0.conforms(to: .video) }
                    if isVideo {
                        guard let movie = try? await item.loadTransferable(type: PickedVideoMovie.self) else {
                            error = "无法读取所选视频"
                            continue
                        }
                        defer { try? FileManager.default.removeItem(at: movie.url) }
                        if let size = try? movie.url.resourceValues(forKeys: [.fileSizeKey]).fileSize, size > ChatAttachment.maxVideoBytes {
                            error = ChatAttachment.videoTooLargeMessage
                            continue
                        }
                        guard let bytes = try? Data(contentsOf: movie.url), !bytes.isEmpty else {
                            error = "无法读取所选视频"
                            continue
                        }
                        let rawExt = movie.url.pathExtension.lowercased()
                        let ext = ChatAttachment.videoExtensions.contains(rawExt) ? rawExt : "mov"
                        addVideo("视频\(index + 1).\(ext)", bytes: bytes)
                    } else if let data = try? await item.loadTransferable(type: Data.self) {
                        add("照片\(index + 1).jpg", bytes: data)
                    }
                }
            }
        }
        #endif
        .fileImporter(
            isPresented: $importerPresented,
            allowedContentTypes: allowedImportTypes,
            allowsMultipleSelection: true
        ) { result in
            switch result {
            case .failure(let cause): error = cause.localizedDescription
            case .success(let urls): importAttachments(urls)
            }
        }
    }

    @ViewBuilder private var popoverContent: some View {
        VStack(spacing: 2) {
            switch menuPage {
            case .root:
                rootMenu
            case .attach:
                #if os(iOS)
                attachMenu
                #else
                rootMenu
                #endif
            case .permissions:
                if let permissions, !permissions.modes.isEmpty {
                    permissionsMenu(permissions)
                } else {
                    rootMenu
                }
            }
        }
        .toneGlideContainer(fill: Theme.wash, cornerRadius: ToneRadius.md, state: menuGlide)
        .padding(6)
        .frame(width: 240)
        .background(Theme.nexAgentSurface)
        .animation(.easeOut(duration: 0.14), value: menuPage)
        .onChange(of: menuPage) { _, _ in menuGlide.clearImmediately() }
    }

    // Same fixed top-to-bottom order as Web: 添加附件 · (技能) · 目标模式 · (模型) · 权限模式.
    @ViewBuilder private var rootMenu: some View {
        #if os(iOS)
        menuRow(id: "attach", icon: "paperclip", title: "添加附件", chevron: true) {
            menuPage = .attach
        }
        #else
        menuRow(id: "attach", icon: "paperclip", title: "添加附件") {
            deferAfterDismiss { importerPresented = true }
        }
        #endif
        if let openSkills {
            menuRow(id: "skills", icon: "book", title: "技能") {
                deferAfterDismiss { openSkills() }
            }
        }
        if let onToggleGoal {
            menuRow(id: "goal", icon: "target", title: "目标模式", checked: goalActive) {
                menuPresented = false
                onToggleGoal()
            }
        }
        if let openModels {
            menuRow(id: "models", icon: "cpu", title: "模型") {
                deferAfterDismiss { openModels() }
            }
        }
        if let permissions, !permissions.modes.isEmpty {
            let currentLabel = permissions.value.map { CliPermissions.label(engine: permissions.engine, mode: $0) }
            menuRow(id: "permissions", icon: "shield", title: "权限模式", detail: currentLabel, chevron: true) {
                menuPage = .permissions
            }
        }
    }

    #if os(iOS)
    @ViewBuilder private var attachMenu: some View {
        subpageHeader("添加附件")
        menuRow(id: "attach-photos", icon: "photo.on.rectangle", title: "照片图库") {
            deferAfterDismiss { pickingPhotos = true }
        }
        menuRow(id: "attach-files", icon: "folder", title: "浏览文件") {
            deferAfterDismiss { importerPresented = true }
        }
        menuRow(id: "attach-paste", icon: "clipboard", title: "粘贴图片") {
            deferAfterDismiss { paste() }
        }
    }
    #endif

    @ViewBuilder private func permissionsMenu(_ permissions: AgentPermissionChoice) -> some View {
        subpageHeader("权限模式")
        ForEach(permissions.modes, id: \.self) { mode in
            menuRow(
                id: "perm-\(mode.rawValue)",
                icon: nil,
                title: CliPermissions.label(engine: permissions.engine, mode: mode),
                checked: permissions.value == mode
            ) {
                permissions.choose(mode)
                menuPresented = false
                menuPage = .root
            }
        }
        if let pending = permissions.pending, !pending.isEmpty {
            Text(pending)
                .font(Theme.font(11.5))
                .foregroundStyle(Theme.muted)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 10)
                .padding(.top, 4)
                .padding(.bottom, 2)
        }
    }

    private func subpageHeader(_ title: String) -> some View {
        VStack(spacing: 4) {
            Button {
                menuPage = .root
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "chevron.left")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.muted)
                    Text(title)
                        .font(Theme.font(13, weight: .semibold))
                        .foregroundStyle(Theme.foreground)
                    Spacer(minLength: 0)
                }
                .padding(.horizontal, 8)
                .frame(height: 30)
                .contentShape(Rectangle())
            }
            .buttonStyle(TonePressStyle(.row))
            .toneGlideItem(id: "subpage-back")
            Divider().overlay(Theme.hairline).padding(.horizontal, 4)
        }
        .padding(.bottom, 2)
    }

    private func menuRow(
        id: String,
        icon: String?,
        title: String,
        detail: String? = nil,
        checked: Bool = false,
        chevron: Bool = false,
        action: @escaping () -> Void
    ) -> some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        return Button(action: action) {
            HStack(spacing: 10) {
                if let icon {
                    Image(systemName: icon)
                        .font(.system(size: 15, weight: .regular))
                        .foregroundStyle(checked ? Theme.foreground : Theme.muted)
                        .frame(width: 20, alignment: .center)
                }
                Text(title)
                    .font(Theme.font(14, weight: .medium))
                    .foregroundStyle(Theme.foreground)
                    .lineLimit(1)
                Spacer(minLength: 8)
                if let detail, !detail.isEmpty {
                    Text(detail)
                        .font(Theme.font(12))
                        .foregroundStyle(Theme.muted)
                        .lineLimit(1)
                }
                if checked {
                    Image(systemName: "checkmark")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.brand)
                }
                if chevron {
                    Image(systemName: "chevron.right")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(Theme.muted)
                }
            }
            .padding(.horizontal, 10)
            .frame(minHeight: 38)
            .contentShape(shape)
        }
        .buttonStyle(TonePressStyle(.row))
        .toneGlideItem(id: id)
    }

    private func importAttachments(_ urls: [URL]) {
        var firstError: String?
        for url in urls {
            error = ""
            let permitted = url.startAccessingSecurityScopedResource()
            defer {
                if permitted { url.stopAccessingSecurityScopedResource() }
                if firstError == nil, !error.isEmpty { firstError = error }
            }
            let name = url.lastPathComponent
            let resource = try? url.resourceValues(forKeys: [.isDirectoryKey, .fileSizeKey, .contentTypeKey])
            if resource?.isDirectory == true { error = "不支持直接附加文件夹"; continue }

            let kind = resource?.contentType
            let isVideo = ChatAttachment.isVideoFileName(name) || (files == nil && (kind?.conforms(to: .movie) == true || kind?.conforms(to: .video) == true))
            let isImage = Self.imageExtensions.contains(url.pathExtension.lowercased()) || kind?.conforms(to: .image) == true
            let maxBytes = isVideo ? ChatAttachment.maxVideoBytes : isImage ? 32 * 1024 * 1024 : CoreClient.cliMaxAttachBytes
            let tooLarge = isVideo ? ChatAttachment.videoTooLargeMessage : isImage ? "图片不能超过 32 MB" : "单个附件不能超过 8 MB"
            if let size = resource?.fileSize, size > maxBytes { error = tooLarge; continue }
            guard let bytes = try? Data(contentsOf: url, options: .mappedIfSafe), !bytes.isEmpty else {
                error = "无法读取文件 \(name)"
                continue
            }
            if bytes.count > maxBytes { error = tooLarge; continue }
            if isVideo { addVideo(name, bytes: bytes) }
            else if isImage { add(name, bytes: bytes) }
            else if let files { files.wrappedValue.append(CliFileUpload(name: name, data: bytes)) }
            else { error = "请选择图片或视频" }
        }
        error = firstError ?? ""
    }

    #if os(iOS)
    private func paste() {
        if !Self.pasteImageFromClipboard(to: &images, error: &error, requireImageOnly: false) {
            error = "剪贴板里没有可用的图片"
        }
    }
    #endif

    private func add(_ name: String, bytes: Data) {
        Self.append(name: name, bytes: bytes, to: &images, error: &error)
    }

    private func addVideo(_ name: String, bytes: Data) {
        Self.appendVideo(name: name, bytes: bytes, to: &images, error: &error)
    }

    private static let imageExtensions: Set<String> = ["png", "jpg", "jpeg", "gif", "webp", "heic", "tiff"]

    /// Reads an image or copied media files on macOS from the system clipboard and appends them to `images`.
    /// When `requireImageOnly` is true (direct Cmd+V inside the text box), plain-text clipboards return false
    /// so text paste continues normally.
    @discardableResult
    static func pasteImageFromClipboard(to images: inout [CliImageUpload], error: inout String, requireImageOnly: Bool = false) -> Bool {
        #if os(iOS)
        guard let bytes = UIPasteboard.general.image?.pngData() else { return false }
        append(name: "粘贴的图片.png", bytes: bytes, to: &images, error: &error)
        return true
        #else
        let clipboard = NSPasteboard.general
        let files = (clipboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL]) ?? []
        let media = files.filter { imageExtensions.contains($0.pathExtension.lowercased()) || ChatAttachment.isVideoFileName($0.lastPathComponent) }
        if !media.isEmpty {
            for url in media {
                let isVideo = ChatAttachment.isVideoFileName(url.lastPathComponent)
                let maxSize = isVideo ? ChatAttachment.maxVideoBytes : 32 * 1024 * 1024
                if let size = try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize, size > maxSize {
                    error = isVideo ? ChatAttachment.videoTooLargeMessage : "图片不能超过 32 MB"
                    continue
                }
                guard let bytes = try? Data(contentsOf: url, options: .mappedIfSafe), !bytes.isEmpty else {
                    error = isVideo ? "无法读取所选视频" : "无法读取所选图片"
                    continue
                }
                if isVideo {
                    appendVideo(name: url.lastPathComponent, bytes: bytes, to: &images, error: &error)
                } else {
                    append(name: url.lastPathComponent, bytes: bytes, to: &images, error: &error)
                }
            }
            return true
        }
        if requireImageOnly, let text = clipboard.string(forType: .string), !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return false
        }
        guard files.isEmpty, let bytes = clipboard.data(forType: .png) ?? clipboard.data(forType: .tiff) else { return false }
        append(name: "粘贴的图片.png", bytes: bytes, to: &images, error: &error)
        return true
        #endif
    }

    static func appendVideo(name: String, bytes: Data, to images: inout [CliImageUpload], error: inout String) {
        guard images.count < ChatAttachment.maxCount else { error = "最多添加 5 个图片或视频"; return }
        guard !bytes.isEmpty, bytes.count <= ChatAttachment.maxVideoBytes else { error = ChatAttachment.videoTooLargeMessage; return }
        let finalName = ChatAttachment.isVideoFileName(name) ? name : (name.isEmpty ? "视频.mp4" : "\(name).mp4")
        images.append(.init(name: finalName, data: bytes, isVideo: true))
        error = ""
    }

    static func append(name: String, bytes: Data, to images: inout [CliImageUpload], error: inout String) {
        guard images.count < ChatAttachment.maxCount else { error = "最多添加 5 张图片"; return }
        guard !bytes.isEmpty, bytes.count <= 32 * 1024 * 1024 else { error = "图片不能超过 32 MB"; return }
        guard let source = CGImageSourceCreateWithData(bytes as CFData, nil) else { error = "无法读取所选图片"; return }
        for edge in [1920, 1440, 1024, 640] {
            let options = [kCGImageSourceCreateThumbnailFromImageAlways: true, kCGImageSourceCreateThumbnailWithTransform: true,
                           kCGImageSourceThumbnailMaxPixelSize: edge] as CFDictionary
            let buffer = NSMutableData()
            guard let image = CGImageSourceCreateThumbnailAtIndex(source, 0, options),
                  let output = CGImageDestinationCreateWithData(buffer, UTType.jpeg.identifier as CFString, 1, nil) else {
                error = "无法读取所选图片"; return
            }
            CGImageDestinationAddImage(output, image, [kCGImageDestinationLossyCompressionQuality: 0.8,
                                                 kCGImageDestinationBackgroundColor: CGColor(gray: 1, alpha: 1)] as CFDictionary)
            guard CGImageDestinationFinalize(output), buffer.length > 0, buffer.length <= 512 * 1024 else { continue }
            images.append(.init(name: (name as NSString).deletingPathExtension + ".jpg", data: buffer as Data))
            error = ""
            return
        }
        error = "图片压缩失败"
    }

    static func importImages(_ urls: [URL], to images: inout [CliImageUpload], error: inout String) {
        var firstError: String?
        for url in urls {
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            let resource = try? url.resourceValues(forKeys: [.isDirectoryKey, .fileSizeKey])
            if resource?.isDirectory == true { continue }
            let maxBytes = 32 * 1024 * 1024
            if let size = resource?.fileSize, size > maxBytes {
                firstError = firstError ?? "图片不能超过 32 MB"
                continue
            }
            guard let bytes = try? Data(contentsOf: url, options: .mappedIfSafe), !bytes.isEmpty else {
                firstError = firstError ?? "无法读取所选图片"
                continue
            }
            if bytes.count > maxBytes {
                firstError = firstError ?? "图片不能超过 32 MB"
                continue
            }
            var itemError = ""
            append(name: url.lastPathComponent, bytes: bytes, to: &images, error: &itemError)
            if !itemError.isEmpty { firstError = firstError ?? itemError }
        }
        if let firstError { error = firstError }
    }
}

#if os(macOS)
@MainActor
private final class AgentPasteMonitorBox {
    var active = false
    var paste: @MainActor () -> Bool = { false }
    private var token: Any?

    func install() {
        guard token == nil else { return }
        token = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
            guard flags == .command, !event.isARepeat,
                  event.charactersIgnoringModifiers?.lowercased() == "v" else { return event }
            let handled = MainActor.assumeIsolated { () -> Bool in
                guard let self, self.active else { return false }
                return self.paste()
            }
            return handled ? nil : event
        }
    }

    func uninstall() {
        if let token { NSEvent.removeMonitor(token) }
        token = nil
    }
}

private struct AgentMacImagePasteModifier: ViewModifier {
    let active: Bool
    @Binding var images: [CliImageUpload]
    @Binding var error: String
    var onPasteLongText: ((String) -> Void)? = nil
    @State private var box = AgentPasteMonitorBox()

    func body(content: Content) -> some View {
        let imagesBinding = $images
        let errorBinding = $error
        let longTextHandler = onPasteLongText
        content
            .onAppear {
                box.active = active
                box.paste = {
                    if AgentComposerAdd.pasteImageFromClipboard(to: &imagesBinding.wrappedValue, error: &errorBinding.wrappedValue, requireImageOnly: true) {
                        return true
                    }
                    if let longTextHandler {
                        let board = NSPasteboard.general
                        let files = (board.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL]) ?? []
                        if files.isEmpty, let text = board.string(forType: .string), PastedTextCard.shouldConvert(text) {
                            longTextHandler(text)
                            return true
                        }
                    }
                    return false
                }
                box.install()
            }
            .onChange(of: active) { _, next in
                box.active = next
            }
            .onDisappear {
                box.uninstall()
            }
    }
}

extension View {
    func agentImagePaste(active: Bool, images: Binding<[CliImageUpload]>, error: Binding<String>, onPasteLongText: ((String) -> Void)? = nil) -> some View {
        modifier(AgentMacImagePasteModifier(active: active, images: images, error: error, onPasteLongText: onPasteLongText))
    }
}
#endif

/// Images about to be sent: only their thumbnails, which open the picture, each with a remove button on its corner.
struct AgentImageDrafts: View {
    @Binding var images: [CliImageUpload]
    @State private var gallery: AgentImageGallerySelection?

    var body: some View {
        if !images.isEmpty {
            ScrollView(.horizontal) {
                HStack(spacing: 10) {
                    ForEach(images) { image in
                        AgentImageDraft(image: image, onOpenImage: { thumb in
                            openDraftGallery(clicked: image, thumbnail: thumb)
                        }) { images.removeAll { $0.id == image.id } }
                    }
                }
                // room for the corner buttons, which sit half outside each thumbnail
                .padding(.top, 8).padding(.trailing, 8)
            }
            .scrollIndicators(.hidden)
            .sheet(item: $gallery) { selection in
                AgentImageViewer(items: selection.items, initialIndex: selection.initialIndex)
            }
        }
    }

    private func openDraftGallery(clicked: CliImageUpload, thumbnail: CGImage) {
        let photoDrafts = images.filter { !$0.isVideo }
        let items = photoDrafts.map { item in
            let isClicked = item.id == clicked.id
            let bytes = item.data
            return AgentGalleryImage(
                id: item.id.uuidString,
                name: item.name,
                path: item.id.uuidString,
                initialData: bytes,
                initialThumbnail: isClicked ? thumbnail : nil,
                load: { _ in bytes }
            )
        }
        let idx = photoDrafts.firstIndex { $0.id == clicked.id } ?? 0
        gallery = AgentImageGallerySelection(items: items, initialIndex: idx)
    }
}

private struct AgentImageDraft: View {
    let image: CliImageUpload
    let onOpenImage: (CGImage) -> Void
    let remove: @MainActor () -> Void
    @State private var thumbnail: CGImage?
    @State private var videoPreview: ChatVideoPreview?

    var body: some View {
        Button {
            if image.isVideo {
                if let url = try? VideoPreviewInfo.writeTempVideo(data: image.data, name: image.name) {
                    videoPreview = ChatVideoPreview(url: url, name: image.name, cleanupURL: true, delete: { remove() })
                }
            } else if let thumbnail {
                onOpenImage(thumbnail)
            }
        } label: {
            ZStack {
                if let thumbnail {
                    Image(thumbnail, scale: 1, label: Text(image.name)).resizable().scaledToFill()
                } else {
                    (image.isVideo ? Color.black.opacity(0.85) : Theme.card).overlay {
                        Image(systemName: image.isVideo ? "film" : "photo")
                            .foregroundStyle(image.isVideo ? .white.opacity(0.75) : Theme.muted)
                    }
                }
                if image.isVideo {
                    VideoThumbnailBadge(compact: true)
                }
            }
            .frame(width: 48, height: 48)
            .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.border))
        }
        .buttonStyle(.plain)
        .disabled(!image.isVideo && thumbnail == nil)
        .accessibilityLabel((image.isVideo ? "预览视频 " : "查看图片 ") + image.name)
        .contextMenu {
            if !image.isVideo {
                Button { _ = ImageClipboard.copy(data: image.data) } label: { Label("复制图片", systemImage: "doc.on.doc") }
            }
        }
        #if os(iOS)
        // Keep the remove target out of the 48 pt preview.
        .padding(.trailing, 44)
        #endif
        .overlay(alignment: .topTrailing) {
            Button(action: remove) {
                Image(systemName: "xmark").font(.system(size: 8, weight: .bold)).foregroundStyle(.white)
                    .frame(width: 18, height: 18)
                    .background(.black.opacity(0.72), in: Circle())
                    .overlay(Circle().strokeBorder(.white, lineWidth: 1.5))
                    .contentShape(Circle().inset(by: -6)).hitSlop()
            }
            .chatPress(.icon)
            #if os(macOS)
            .offset(x: 7, y: -7)
            #endif
            .accessibilityLabel("移除 " + image.name)
        }
        .task(id: image.id) {
            let bytes = image.data
            if image.isVideo {
                let info = await VideoPreviewInfo.load(data: bytes, name: image.name, maxDimension: 160)
                if !Task.isCancelled { thumbnail = info.thumbnail }
            } else {
                let preview = await Task.detached { agentPreview(bytes, pixels: 160) }.value
                if !Task.isCancelled { thumbnail = preview }
            }
        }
        .sheet(item: $videoPreview) { preview in
            ChatVideoViewer(preview: preview) { videoPreview = nil }
        }
    }
}

struct AgentGalleryImage: Identifiable {
    let id: String
    let name: String
    let path: String
    /// Shown beside the counter when there is more than one image.
    var caption: String? = nil
    var initialData: Data? = nil
    var initialThumbnail: CGImage? = nil
    let load: (String) async throws -> Data
    var loadOriginal: ((String) async throws -> (data: Data, contentType: String?))? = nil
}

struct AgentImageGallerySelection: Identifiable {
    let id = UUID()
    let items: [AgentGalleryImage]
    let initialIndex: Int
}

struct AgentOpenImageGalleryAction {
    let open: @MainActor (_ messageID: String?, _ path: String, _ data: Data, _ thumbnail: CGImage) -> Void
}

private struct OpenAgentImageGalleryKey: EnvironmentKey {
    static var defaultValue: AgentOpenImageGalleryAction? { nil }
}

extension EnvironmentValues {
    var openAgentImageGallery: AgentOpenImageGalleryAction? {
        get { self[OpenAgentImageGalleryKey.self] }
        set { self[OpenAgentImageGalleryKey.self] = newValue }
    }
}

struct AgentImageMessage: View {
    let text: String
    var pasteRanges: [CliPasteRange]? = nil
    var markdown = false
    var streaming = false
    var linkSentFiles = false
    var messageID: String? = nil
    var embedded = false
    var localImages: [CliImageUpload] = []
    let load: (String) async throws -> Data
    var loadOriginal: ((String) async throws -> (data: Data, contentType: String?))? = nil
    var loadVideo: ((String, String) async throws -> (url: URL, contentType: String?))? = nil
    @Environment(\.openAgentImageGallery) private var openSessionGallery
    @State private var localGallery: AgentImageGallerySelection?
    private static let pattern = /!\[([^\]\n]*)\]\((?:https?:\/\/[^\/\s()]+)?(\/api\/cli-agents\/images\/[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})(?:\?ticket=[^)\s]+)?\)/
    private static let standalone = /(?m)^[ \t]*(?:https?:\/\/[^\/\s()]+)?(\/api\/cli-agents\/images\/[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})(?:\?ticket=[^\s)]+)?[ \t]*$/

    private func openGallery(clickedPath: String, data: Data, thumbnail: CGImage, images: [(name: String, path: String)]) {
        if let openSessionGallery {
            openSessionGallery.open(messageID, clickedPath, data, thumbnail)
            return
        }
        var galleryItems: [AgentGalleryImage] = []
        var matchIndex = -1
        for local in localImages where !local.isVideo {
            let localPath = local.id.uuidString
            let isClicked = localPath == clickedPath
            if isClicked && matchIndex < 0 { matchIndex = galleryItems.count }
            let bytes = local.data
            galleryItems.append(AgentGalleryImage(
                id: "local:\(localPath)",
                name: local.name,
                path: localPath,
                initialData: bytes,
                initialThumbnail: isClicked ? thumbnail : nil,
                load: { _ in bytes }
            ))
        }
        for item in images where !ChatAttachment.isVideoFileName(item.name) {
            let isClicked = item.path == clickedPath
            if isClicked && matchIndex < 0 { matchIndex = galleryItems.count }
            galleryItems.append(AgentGalleryImage(
                id: item.path,
                name: item.name,
                path: item.path,
                initialData: isClicked ? data : nil,
                initialThumbnail: isClicked ? thumbnail : nil,
                load: load,
                loadOriginal: loadOriginal
            ))
        }
        if galleryItems.isEmpty {
            galleryItems.append(AgentGalleryImage(
                id: clickedPath,
                name: "图片",
                path: clickedPath,
                initialData: data,
                initialThumbnail: thumbnail,
                load: load,
                loadOriginal: loadOriginal
            ))
            matchIndex = 0
        }
        localGallery = AgentImageGallerySelection(items: galleryItems, initialIndex: max(0, matchIndex))
    }

    @ViewBuilder
    private func photoQueueStrip(for images: [(name: String, path: String)], trailing: Bool = false) -> some View {
        let localPhotos = localImages.filter { !$0.isVideo }
        let remotePhotos = images.filter { !ChatAttachment.isVideoFileName($0.name) }
        if !localPhotos.isEmpty || !remotePhotos.isEmpty {
            #if os(iOS)
            let tileSize: CGFloat = 60
            #else
            let tileSize: CGFloat = 68
            #endif
            ScrollView(.horizontal, showsIndicators: false) {
                LazyHStack(spacing: 8) {
                    ForEach(localPhotos) { local in
                        AgentImagePreview(name: local.name, path: local.id.uuidString, load: { _ in local.data }, local: true, squareSize: tileSize) { data, thumbnail in
                            openGallery(clickedPath: local.id.uuidString, data: data, thumbnail: thumbnail, images: images)
                        }
                    }
                    ForEach(remotePhotos, id: \.path) { item in
                        AgentImagePreview(name: item.name, path: item.path, load: load, loadOriginal: loadOriginal, squareSize: tileSize) { data, thumbnail in
                            openGallery(clickedPath: item.path, data: data, thumbnail: thumbnail, images: images)
                        }
                    }
                }
                .padding(.vertical, 2)
                .frame(minWidth: 0, alignment: trailing ? .trailing : .leading)
            }
            .fixedSize(horizontal: localPhotos.count + remotePhotos.count <= 3, vertical: false)
        }
    }

    @ViewBuilder
    private func mediaTile(name: String, path: String, allImages: [(name: String, path: String)]) -> some View {
        if ChatAttachment.isVideoFileName(name), let loadVideo {
            AgentVideoPreview(name: name, path: path, loadVideo: loadVideo)
        } else {
            AgentImagePreview(name: name, path: path, load: load, loadOriginal: loadOriginal) { data, thumbnail in
                openGallery(clickedPath: path, data: data, thumbnail: thumbnail, images: allImages)
            }
        }
    }

    private struct ParsedContents {
        let caption: String
        let images: [(name: String, path: String)]
    }

    private static let contentsCache = BoundedValueCache<UTF8StringKey, ParsedContents>(
        countLimit: 128,
        maxEntryCost: 100_000,
        maxTotalCost: 1_000_000
    )

    private static func trimmed(_ text: String) -> String {
        guard let first = text.unicodeScalars.first, let last = text.unicodeScalars.last else { return text }
        let set = CharacterSet.whitespacesAndNewlines
        guard set.contains(first) || set.contains(last) else { return text }
        return text.trimmingCharacters(in: set)
    }

    /// The inline editor reuses the displayed media paths, never expiring delivery tickets.
    static func contents(of text: String) -> (caption: String, images: [(name: String, path: String)]) {
        // Both image syntaxes require this literal path. Avoid four regex passes over plain replies.
        guard text.contains("/api/cli-agents/images/") else {
            return (trimmed(text), [])
        }
        let key = UTF8StringKey(text)
        if let hit = contentsCache.get(key) {
            return (hit.caption, hit.images)
        }
        let withoutMarkdown = text.replacing(Self.pattern, with: "")
        let matches = text.matches(of: Self.pattern).map {
            (name: String($0.output.1), path: String($0.output.2), start: $0.range.lowerBound)
        } + text.matches(of: Self.standalone).map {
            (name: "图片", path: String($0.output.1), start: $0.range.lowerBound)
        }
        var seen = Set<String>()
        let images = matches.sorted { $0.start < $1.start }.filter { seen.insert($0.path).inserted }
        let caption = trimmed(withoutMarkdown.replacing(Self.standalone, with: ""))
        let pairs = images.map { (name: $0.name, path: $0.path) }
        contentsCache.set(ParsedContents(caption: caption, images: pairs), for: key, cost: text.utf8.count)
        return (caption, pairs)
    }

    private var userBubble: UnevenRoundedRectangle {
        guard AgentSessionLayout.isPhone else { return Bubble.user }
        return UnevenRoundedRectangle(topLeadingRadius: 16, bottomLeadingRadius: 16, bottomTrailingRadius: 5, topTrailingRadius: 16, style: .continuous)
    }

    var body: some View {
        let split = CliPasteRange.split(text, ranges: pasteRanges)
        let (caption, images) = Self.contents(of: split.text)
        // with words, the media sits above the bubble, outside it, so it never inflates the bubble; without, it stands on its own
        Group {
            let videos = images.filter { ChatAttachment.isVideoFileName($0.name) }
            if markdown {
                VStack(alignment: .leading, spacing: 8) {
                    if !caption.isEmpty { AgentReplyCaption(caption: caption, streaming: streaming).equatable() }
                    ForEach(videos, id: \.path) { item in mediaTile(name: item.name, path: item.path, allImages: images) }
                    photoQueueStrip(for: images)
                }
            } else {
                let cleanCaption = CliTranscript.stripLeadingMemoryContext(caption)
                let parsedAnn = CliTranscript.parseSentAnnotations(cleanCaption)
                let bodyText = parsedAnn.annotations.isEmpty ? cleanCaption : parsedAnn.text
                let trailingLayout = !embedded
                VStack(alignment: trailingLayout ? .trailing : .leading, spacing: 6) {
                    if !bodyText.isEmpty {
                        if embedded {
                            AgentUserCaptionView(caption: bodyText, linkSentFiles: linkSentFiles, fontSize: 13.5, lineSpacing: 3)
                                .equatable()
                        } else {
                            AgentUserCaptionView(caption: bodyText, linkSentFiles: linkSentFiles)
                                .equatable()
                                .padding(.horizontal, 15).padding(.vertical, 10)
                                .background(Theme.nexAgentUserBubble, in: userBubble)
                                .overlay(userBubble.strokeBorder(Theme.nexAgentUserBubbleBorder, lineWidth: 1))
                        }
                    }
                    if !videos.isEmpty {
                        OutlineFlow(spacing: 6, trailing: trailingLayout) {
                            ForEach(videos, id: \.path) { item in
                                mediaTile(name: item.name, path: item.path, allImages: images)
                            }
                        }
                    }
                    photoQueueStrip(for: images, trailing: trailingLayout)
                    if !split.pastes.isEmpty || !parsedAnn.annotations.isEmpty {
                        OutlineFlow(spacing: 6, trailing: trailingLayout) {
                            if !split.pastes.isEmpty {
                                AgentSentDetailsPill(symbol: "doc.text", label: "\(split.pastes.count) 段粘贴文本", count: split.pastes.count) { index in
                                    AgentSentPasteRow(text: split.pastes[index])
                                }
                            }
                            if !parsedAnn.annotations.isEmpty {
                                AgentSentDetailsPill(symbol: "text.bubble", label: "\(parsedAnn.annotations.count) 条注释", count: parsedAnn.annotations.count) { index in
                                    AgentSentAnnotationRow(ann: parsedAnn.annotations[index])
                                }
                            }
                        }
                    }
                }
            }
        }
        .sheet(item: $localGallery) { selection in
            AgentImageViewer(items: selection.items, initialIndex: selection.initialIndex)
        }
    }
}

struct ChatSentAnnotationsPill: View {
    let annotations: [CliSentAnnotation]

    var body: some View {
        AgentSentDetailsPill(symbol: "text.bubble", label: "\(annotations.count) 条注释", count: annotations.count) { index in
            AgentSentAnnotationRow(ann: annotations[index])
        }
    }
}

struct AgentSentAnnotationRow: View {
    let ann: CliSentAnnotation

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text("所选文本:")
                .font(Theme.font(12))
                .foregroundStyle(Theme.nexAgentMuted)
            Text(ann.quote)
                .font(Theme.font(13.5))
                .foregroundStyle(Theme.nexAgentInk)
                .lineLimit(4)
                .textSelection(.enabled)
            Text("用户评论:")
                .font(Theme.font(12))
                .foregroundStyle(Theme.nexAgentMuted)
                .padding(.top, 8)
            Text(ann.body)
                .font(Theme.font(13.5))
                .foregroundStyle(Theme.nexAgentInk)
                .textSelection(.enabled)
        }
    }
}

private struct AgentSentPasteRow: View {
    let text: String
    @State private var copied = false

    var body: some View {
        VStack(alignment: .trailing, spacing: 6) {
            Text(verbatim: text)
                .font(Theme.font(13.5))
                .foregroundStyle(Theme.nexAgentInk)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
            Button {
                copyAgentText(text)
                copied = true
            } label: {
                Image(systemName: copied ? "checkmark" : "doc.on.doc")
                    .foregroundStyle(Theme.nexAgentMuted)
                    .frame(width: 32, height: 32).hitSlop()
            }
            .buttonStyle(.plain)
            .accessibilityLabel(copied ? "已复制" : "复制")
        }
    }
}

struct AgentSentDetailsPill<Row: View>: View {
    let symbol: String
    let label: String
    let count: Int
    @ViewBuilder let row: (Int) -> Row
    @State private var open = false

    var body: some View {
        Button {
            open.toggle()
        } label: {
            HStack(spacing: 6) {
                Image(systemName: symbol)
                    .font(.system(size: 13))
                    .foregroundStyle(Theme.nexAgentMuted)
                Text(label)
                    .font(Theme.font(13.5, weight: .medium))
                    .foregroundStyle(Theme.nexAgentInk)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 8)
            .background(Theme.nexAgentSurface, in: Capsule())
            .overlay(Capsule().strokeBorder(Theme.nexAgentBorderStrong))
            .shadow(color: Theme.shadowInk.opacity(0.06), radius: 4, y: 1)
        }
        .buttonStyle(.plain)
        .popover(isPresented: $open, arrowEdge: .bottom) {
            let rows = VStack(alignment: .leading, spacing: 0) {
                ForEach(0..<count, id: \.self) { index in
                    if index > 0 {
                        Divider().overlay(Theme.nexAgentBorder)
                    }
                    HStack(alignment: .top, spacing: 10) {
                        Text("\(index + 1).")
                            .font(Theme.font(13, weight: .medium).monospacedDigit())
                            .foregroundStyle(Theme.nexAgentMuted)
                            .frame(minWidth: 18, alignment: .leading)
                        row(index)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .padding(.horizontal, 16)
                    .padding(.vertical, 14)
                }
            }
            ViewThatFits(in: .vertical) {
                rows.fixedSize(horizontal: false, vertical: true)
                ScrollView { rows }
            }
            .frame(minWidth: 300, idealWidth: 348, maxWidth: 380)
            .frame(maxHeight: 360)
            .background(Theme.nexAgentSurface)
            .presentationCompactAdaptation(.popover)
        }
    }
}

/// Only the text subtree is comparable. Media loaders, gallery actions and
/// translation controls continue to receive their live bindings and callbacks.
private struct AgentReplyCaption: View, Equatable {
    let caption: String
    let streaming: Bool

    var body: some View {
        MarkdownText(source: caption, fontSize: AgentSessionLayout.isPhone ? 15 : 14.5, streaming: streaming)
    }
}

private struct AgentUserCaptionView: View, Equatable {
    let caption: String
    let linkSentFiles: Bool
    var fontSize: CGFloat = 15
    var lineSpacing: CGFloat? = nil
    #if os(macOS)
    @Environment(\.agentSelectionCoordinator) private var selectionCoordinator
    @Environment(\.agentAnnotationMessageID) private var annotationMessageID
    @Environment(\.colorScheme) private var colorScheme
    #endif

    nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
        UTF8StringKey.equals(lhs.caption, rhs.caption)
            && lhs.linkSentFiles == rhs.linkSentFiles
            && lhs.fontSize == rhs.fontSize
            && lhs.lineSpacing == rhs.lineSpacing
    }

    var body: some View {
        let parts = CliTranscript.parseUserMessageParts(caption)
        let resolvedLineSpacing = lineSpacing ?? (AgentSessionLayout.isPhone ? 6 : 4)
        if parts.isEmpty || CliTranscript.isPlainUserMessageParts(parts) {
            #if os(macOS)
            if let coordinator = selectionCoordinator, let messageID = annotationMessageID {
                let attributed = AgentAttributedBuilder.sentFileAttributed(
                    caption,
                    fontSize: fontSize,
                    lineSpacing: resolvedLineSpacing,
                    ink: Theme.nexAgentInk,
                    linkSentFiles: linkSentFiles
                )
                let signature = (linkSentFiles ? 1 : 0)
                    | ((colorScheme == .dark ? 1 : 0) << 1)
                    | (Int((fontSize * 10).rounded()) << 2)
                AgentSelectableText(
                    messageID: messageID,
                    blockID: "user:plain",
                    attributed: attributed,
                    styleSignature: signature,
                    hug: true,
                    coordinator: coordinator
                )
            } else {
                Text(ChatLinks.sentFileText(caption, enabled: linkSentFiles))
                    .font(Theme.font(fontSize))
                    .lineSpacing(resolvedLineSpacing)
                    .foregroundStyle(Theme.nexAgentInk)
                    .textSelection(.enabled)
            }
            #else
            Text(ChatLinks.sentFileText(caption, enabled: linkSentFiles))
                .font(Theme.font(fontSize))
                .lineSpacing(resolvedLineSpacing)
                .foregroundStyle(Theme.nexAgentInk)
                .textSelection(.enabled)
            #endif
        } else {
            VStack(alignment: .leading, spacing: 6) {
                ForEach(Array(parts.enumerated()), id: \.offset) { index, part in
                    switch part {
                    case .quote(let text):
                        AgentUserQuoteCard(text: text)
                            .padding(.top, Self.quoteTopPadding(at: index, in: parts))
                    case .text(let segments):
                        AgentUserInlineText(segments: segments, linkSentFiles: linkSentFiles, fontSize: fontSize, lineSpacing: resolvedLineSpacing)
                    }
                }
            }
        }
    }

    private static func quoteTopPadding(at index: Int, in parts: [CliUserMessagePart]) -> CGFloat {
        guard index > 0 else { return 0 }
        switch parts[index - 1] {
        case .text: return 6
        case .quote: return 2
        }
    }
}

private struct AgentUserQuoteCard: View {
    let text: String
    @State private var expanded = false

    private var isLong: Bool {
        text.count > 120 || text.components(separatedBy: "\n").count > 3
    }

    var body: some View {
        let card = Text(text)
            .font(Theme.font(13))
            .lineSpacing(3)
            .foregroundStyle(Theme.nexAgentInk.opacity(0.84))
            .multilineTextAlignment(.leading)
            .lineLimit(isLong && !expanded ? 3 : nil)
            .fixedSize(horizontal: false, vertical: true)
            .padding(.leading, 13)
            .padding(.trailing, 10)
            .padding(.vertical, 6)
            .background(
                RoundedRectangle(cornerRadius: 9, style: .continuous)
                    .fill(Theme.nexAgentInk.opacity(0.055))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 9, style: .continuous)
                    .stroke(Theme.nexAgentInk.opacity(0.10), lineWidth: 1)
            )
            .overlay(alignment: .leading) {
                RoundedRectangle(cornerRadius: 1.5, style: .continuous)
                    .fill(Theme.nexAgentInk.opacity(0.38))
                    .frame(width: 2.5)
                    .padding(.leading, 5)
                    .padding(.vertical, 7)
            }

        if isLong {
            card
                .contentShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
                .onTapGesture {
                    withAnimation(.easeInOut(duration: 0.16)) {
                        expanded.toggle()
                    }
                }
        } else {
            card
        }
    }
}

private struct AgentUserInlineText: View {
    let segments: [CliUserInlineSegment]
    let linkSentFiles: Bool
    var fontSize: CGFloat = 15
    var lineSpacing: CGFloat? = nil

    var body: some View {
        Text(attributed())
            .lineSpacing(lineSpacing ?? (AgentSessionLayout.isPhone ? 6 : 4))
            .foregroundStyle(Theme.nexAgentInk)
            .textSelection(.enabled)
    }

    private func attributed() -> AttributedString {
        var result = AttributedString()
        for (index, segment) in segments.enumerated() {
            switch segment {
            case .text(let text):
                var run = ChatLinks.sentFileText(text, enabled: linkSentFiles)
                run.font = Theme.font(fontSize)
                result.append(run)
            case .quoteChip:
                let needsLeadSpace: Bool
                if index > 0, case .text(let prev) = segments[index - 1] {
                    needsLeadSpace = !prev.hasSuffix("\n")
                } else {
                    needsLeadSpace = index > 0
                }
                if needsLeadSpace {
                    var lead = AttributedString(" ")
                    lead.font = Theme.font(fontSize)
                    result.append(lead)
                }
                var chip = AttributedString(" ❝ 引用 ")
                chip.font = Theme.font(12, weight: .medium)
                chip.foregroundColor = Theme.nexAgentInk.opacity(0.88)
                chip.backgroundColor = Theme.nexAgentInk.opacity(0.09)
                result.append(chip)
                let needsTrailSpace: Bool
                if index + 1 < segments.count, case .text(let next) = segments[index + 1] {
                    needsTrailSpace = !next.hasPrefix("\n")
                } else {
                    needsTrailSpace = false
                }
                if needsTrailSpace {
                    var trail = AttributedString(" ")
                    trail.font = Theme.font(max(13, fontSize - 0.5))
                    result.append(trail)
                }
            }
        }
        return result
    }
}

private struct AgentVideoPreview: View {
    let name: String
    let path: String
    let loadVideo: (String, String) async throws -> (url: URL, contentType: String?)
    @State private var fileURL: URL?
    @State private var contentType: String?
    @State private var info: VideoPreviewInfo?
    @State private var failed = false
    @State private var viewer: ChatVideoPreview?
    @State private var saveError = ""
    #if os(iOS)
    @State private var shareURL: URL?
    #endif

    private var bounds: CGSize {
        #if os(iOS)
        CGSize(width: 160, height: 106)
        #else
        CGSize(width: 240, height: 160)
        #endif
    }

    var body: some View {
        Button {
            if let fileURL {
                viewer = ChatVideoPreview(url: fileURL, name: name, contentType: contentType)
            }
        } label: {
            Group {
                if fileURL != nil {
                    ZStack {
                        if let cgImage = info?.thumbnail {
                            Image(cgImage, scale: 1, label: Text(name))
                                .resizable()
                                .scaledToFill()
                        } else {
                            Color.black.opacity(0.85)
                                .overlay { Image(systemName: "film").foregroundStyle(.white.opacity(0.75)) }
                        }
                        VideoThumbnailBadge(durationText: info?.durationText)
                    }
                    .frame(width: bounds.width, height: bounds.height)
                } else {
                    RoundedRectangle(cornerRadius: 12).fill(Theme.card)
                        .overlay {
                            if failed { Image(systemName: "film").foregroundStyle(Theme.muted) }
                            else { ProgressView().controlSize(.small) }
                        }
                        .frame(width: bounds.width, height: bounds.height)
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: 12))
        }
        .buttonStyle(.plain)
        .disabled(fileURL == nil)
        .accessibilityLabel(failed ? "视频无法显示：\(name)" : "播放视频 \(name)")
        .contextMenu {
            if let fileURL {
                Button {
                    Task { await saveFromContextMenu(url: fileURL) }
                } label: {
                    Label("保存视频", systemImage: "square.and.arrow.down")
                }
            }
        }
        .alert("无法保存视频", isPresented: Binding(get: { !saveError.isEmpty }, set: { if !$0 { saveError = "" } })) {
            Button("好", role: .cancel) { saveError = "" }
        } message: {
            Text(saveError)
        }
        .task(id: path) {
            do {
                let loaded = try await loadVideo(path, name)
                guard !Task.isCancelled else { return }
                fileURL = loaded.url
                contentType = loaded.contentType
                let preview = await VideoPreviewInfo.load(url: loaded.url, maxDimension: 480)
                if !Task.isCancelled { info = preview }
            } catch {
                if !Task.isCancelled { failed = true }
            }
        }
        .sheet(item: $viewer) { preview in
            ChatVideoViewer(preview: preview) { viewer = nil }
        }
        #if os(iOS)
        .sheet(isPresented: Binding(get: { shareURL != nil }, set: { if !$0 { shareURL = nil } })) {
            if let shareURL { VideoShareActivitySheet(url: shareURL) }
        }
        #endif
    }

    @MainActor
    private func saveFromContextMenu(url: URL) async {
        do {
            #if os(iOS)
            if VideoMediaSave.canSaveToPhotos(url: url, contentType: contentType) {
                _ = try await VideoMediaSave.saveVideoFile(at: url, suggestedName: name, contentType: contentType)
            } else {
                shareURL = try VideoMediaSave.prepareShareCopy(from: url, suggestedName: name, contentType: contentType)
            }
            #else
            _ = try await VideoMediaSave.saveVideoFile(at: url, suggestedName: name, contentType: contentType)
            #endif
        } catch {
            saveError = VideoMediaSave.errorMessage(error)
        }
    }
}

private struct AgentImagePreview: View {
    let name: String
    let path: String
    let load: (String) async throws -> Data
    var loadOriginal: ((String) async throws -> (data: Data, contentType: String?))? = nil
    var local = false
    var squareSize: CGFloat? = nil
    var onOpen: ((Data, CGImage) -> Void)? = nil
    @State private var thumbnail: CGImage?
    @State private var data: Data?
    @State private var loadedPath: String?
    @State private var failed = false
    @State private var open = false
    @State private var saveError = ""

    private var bounds: CGSize {
        if let squareSize { return CGSize(width: squareSize, height: squareSize) }
        #if os(iOS)
        return CGSize(width: 36, height: 36)
        #else
        return CGSize(width: 240, height: 160)
        #endif
    }

    private var cornerRadius: CGFloat {
        if squareSize != nil { return 10 }
        return bounds.width <= 36 ? 5 : 12
    }

    var body: some View {
        Button {
            if let data, let thumbnail {
                if let onOpen { onOpen(data, thumbnail) }
                else { open = true }
            }
        } label: {
            Group {
                if let thumbnail {
                    if let squareSize {
                        Image(thumbnail, scale: 1, label: Text(name)).resizable()
                            .scaledToFill()
                            .frame(width: squareSize, height: squareSize)
                            .clipped()
                    } else {
                        let width = CGFloat(thumbnail.width)
                        let height = CGFloat(thumbnail.height)
                        let scale = min(bounds.width / width, bounds.height / height)
                        Image(thumbnail, scale: 1, label: Text(name)).resizable()
                            .frame(width: width * scale, height: height * scale)
                    }
                } else {
                    RoundedRectangle(cornerRadius: cornerRadius).fill(Theme.card)
                        .overlay {
                            if failed { Image(systemName: "photo").foregroundStyle(Theme.muted) }
                            else if !local { ProgressView().controlSize(.small) }
                        }
                        .frame(width: bounds.width, height: bounds.height)
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: cornerRadius))
        }
        .buttonStyle(.plain)
        .disabled(thumbnail == nil)
        .accessibilityLabel(failed ? "图片无法显示：\(name)" : "查看图片 \(name)")
        .contextMenu {
            if data != nil {
                Button {
                    Task { await copyFromContextMenu() }
                } label: {
                    Label("复制图片", systemImage: "doc.on.doc")
                }
                Button {
                    Task { await saveFromContextMenu() }
                } label: {
                    Label("下载图片", systemImage: "square.and.arrow.down")
                }
            }
        }
        .alert("无法保存图片", isPresented: Binding(get: { !saveError.isEmpty }, set: { if !$0 { saveError = "" } })) {
            Button("好", role: .cancel) { saveError = "" }
        } message: {
            Text(saveError)
        }
        .task(id: UTF8StringKey(path)) {
            let samePath = loadedPath.map { UTF8StringKey.equals($0, path) } == true
            if samePath, thumbnail != nil { return }
            if !samePath {
                thumbnail = nil
                data = nil
                failed = false
            }
            let target = path
            do {
                let bytes = try await load(target)
                let preview = await Task.detached { agentPreview(bytes, pixels: 480) }.value
                guard !Task.isCancelled, UTF8StringKey.equals(path, target) else { return }
                thumbnail = preview
                data = preview == nil ? nil : bytes
                loadedPath = preview == nil ? nil : target
                failed = preview == nil
            } catch {
                if !Task.isCancelled, UTF8StringKey.equals(path, target) { failed = true }
            }
        }
        .sheet(isPresented: $open) {
            if let data, let thumbnail {
                AgentImageViewer(
                    data: data,
                    thumbnail: thumbnail,
                    name: name,
                    loadOriginal: loadOriginal.map { fetch in { try await fetch(path) } }
                )
            }
        }
    }

    @MainActor
    private func copyFromContextMenu() async {
        if let loadOriginal, let (raw, _) = try? await loadOriginal(path), ImageClipboard.copy(data: raw) {
            return
        }
        if let data { _ = ImageClipboard.copy(data: data) }
    }

    @MainActor
    private func saveFromContextMenu() async {
        do {
            let (raw, contentType): (Data, String?)
            if let loadOriginal {
                (raw, contentType) = try await loadOriginal(path)
            } else if let data {
                (raw, contentType) = (data, nil)
            } else {
                return
            }
            _ = try await saveAgentImage(data: raw, name: name, contentType: contentType)
        } catch {
            saveError = saveImageErrorMessage(error)
        }
    }
}

struct AgentImageViewer: View {
    let items: [AgentGalleryImage]
    let initialIndex: Int
    @State private var currentIndex: Int
    @State private var loadedData: [String: Data] = [:]
    @State private var loadedImages: [String: CGImage] = [:]
    @State private var failedIDs: Set<String> = []
    @State private var copying = false
    @State private var saving = false
    @State private var noticeText = ""
    @State private var saveError = ""
    @Environment(\.dismiss) private var dismiss

    init(items: [AgentGalleryImage], initialIndex: Int = 0) {
        self.items = items
        let clamped = items.isEmpty ? 0 : max(0, min(initialIndex, items.count - 1))
        self.initialIndex = clamped
        _currentIndex = State(initialValue: clamped)
    }

    init(
        data: Data,
        thumbnail: CGImage,
        name: String,
        loadOriginal: (() async throws -> (data: Data, contentType: String?))? = nil
    ) {
        let path = UUID().uuidString
        let item = AgentGalleryImage(
            id: path,
            name: name,
            path: path,
            initialData: data,
            initialThumbnail: thumbnail,
            load: { _ in data },
            loadOriginal: loadOriginal.map { fetch in { _ in try await fetch() } }
        )
        self.init(items: [item], initialIndex: 0)
    }

    private var safeIndex: Int { items.isEmpty ? 0 : max(0, min(currentIndex, items.count - 1)) }
    private var current: AgentGalleryImage? { items.isEmpty ? nil : items[safeIndex] }
    private var hasMultiple: Bool { items.count > 1 }
    private var hasPrev: Bool { hasMultiple && safeIndex > 0 }
    private var hasNext: Bool { hasMultiple && safeIndex < items.count - 1 }

    private var statusText: String {
        if saving { return "正在保存…" }
        if copying { return "正在复制…" }
        return noticeText
    }

    private func renderedImage(for item: AgentGalleryImage) -> CGImage? {
        loadedImages[item.id] ?? item.initialThumbnail
    }

    private func rawData(for item: AgentGalleryImage) -> Data? {
        loadedData[item.id] ?? item.initialData
    }

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
                .onTapGesture { dismiss() }
            #if os(iOS)
            if hasMultiple {
                TabView(selection: $currentIndex) {
                    ForEach(Array(items.enumerated()), id: \.element.id) { idx, item in
                        pageView(item).tag(idx)
                    }
                }
                .tabViewStyle(.page(indexDisplayMode: .never))
            } else if let current {
                pageView(current)
            }
            #else
            if let current {
                pageView(current)
            }
            #endif

            VStack {
                HStack {
                    Spacer()
                    Button { dismiss() } label: {
                        Image(systemName: "xmark").font(.system(size: 15, weight: .semibold))
                            .frame(width: 38, height: 38)
                            .foregroundStyle(.white)
                            .background(.black.opacity(0.65), in: Circle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("关闭图片预览")
                    .keyboardShortcut(.cancelAction)
                    .padding(12)
                }
                Spacer()
            }

            #if os(macOS)
            if current != nil {
                Button("") {
                    Task { await copyCurrent() }
                }
                .keyboardShortcut("c", modifiers: .command)
                .frame(width: 0, height: 0)
                .opacity(0)
                .accessibilityHidden(true)
            }
            #endif

            if hasMultiple {
                HStack(spacing: 4) {
                    Button { step(-1) } label: {
                        Image(systemName: "chevron.left").font(.system(size: 14, weight: .semibold))
                            .frame(width: 34, height: 34).hitSlop()
                            .foregroundStyle(.white.opacity(hasPrev ? 1 : 0.32))
                    }
                    .buttonStyle(.plain)
                    .disabled(!hasPrev)
                    #if os(macOS)
                    .keyboardShortcut(.leftArrow, modifiers: [])
                    .help("上一张")
                    #endif
                    .accessibilityLabel("上一张")

                    if let caption = current?.caption {
                        Text(caption).font(.footnote.weight(.semibold)).foregroundStyle(.white).lineLimit(1).padding(.leading, 4)
                    }
                    Text("\(safeIndex + 1) / \(items.count)")
                        .font(.footnote.weight(.medium).monospacedDigit())
                        .foregroundStyle(.white)
                        .frame(minWidth: 46)

                    Button { step(1) } label: {
                        Image(systemName: "chevron.right").font(.system(size: 14, weight: .semibold))
                            .frame(width: 34, height: 34).hitSlop()
                            .foregroundStyle(.white.opacity(hasNext ? 1 : 0.32))
                    }
                    .buttonStyle(.plain)
                    .disabled(!hasNext)
                    #if os(macOS)
                    .keyboardShortcut(.rightArrow, modifiers: [])
                    .help("下一张")
                    #endif
                    .accessibilityLabel("下一张")
                }
                .padding(.horizontal, 6).padding(.vertical, 4)
                .background(.black.opacity(0.62), in: Capsule())
                .frame(maxHeight: .infinity, alignment: .bottom)
                .padding(.bottom, 16)
            }
        }
        .overlay(alignment: .bottom) {
            if !saveError.isEmpty {
                Text(saveError)
                    .font(.footnote)
                    .foregroundStyle(Theme.onDanger)
                    .padding(.horizontal, 14).padding(.vertical, 8)
                    .background(Theme.danger.opacity(0.92), in: Capsule())
                    .padding(.horizontal, 16).padding(.bottom, hasMultiple ? 68 : 20)
            } else if !statusText.isEmpty {
                Text(statusText)
                    .font(.footnote)
                    .foregroundStyle(.white)
                    .padding(.horizontal, 14).padding(.vertical, 8)
                    .background(.black.opacity(0.8), in: Capsule())
                    .padding(.horizontal, 16).padding(.bottom, hasMultiple ? 68 : 20)
            }
        }
        #if os(macOS)
        .frame(minWidth: 640, minHeight: 420)
        #endif
        .onChange(of: currentIndex) { _, _ in
            saveError = ""
        }
    }

    @ViewBuilder
    private func pageView(_ item: AgentGalleryImage) -> some View {
        Group {
            if let cg = renderedImage(for: item) {
                Image(cg, scale: 1, label: Text(item.name)).resizable().scaledToFit()
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 56)
                    .contextMenu {
                        Button {
                            Task { await copyItem(item) }
                        } label: {
                            Label("复制图片", systemImage: "doc.on.doc")
                        }
                        Button {
                            Task { await saveItem(item) }
                        } label: {
                            Label("下载图片", systemImage: "square.and.arrow.down")
                        }
                    }
            } else if failedIDs.contains(item.id) {
                VStack(spacing: 8) {
                    Image(systemName: "photo").font(.title2).foregroundStyle(.white.opacity(0.7))
                    Text("无法加载图片").font(.footnote).foregroundStyle(.white.opacity(0.7))
                }
            } else {
                ProgressView().tint(.white)
            }
        }
        .task(id: item.id) {
            await loadHighRes(item)
        }
    }

    private func step(_ delta: Int) {
        guard !items.isEmpty else { return }
        let next = max(0, min(safeIndex + delta, items.count - 1))
        guard next != safeIndex else { return }
        #if os(iOS)
        withAnimation(.easeInOut(duration: 0.2)) { currentIndex = next }
        #else
        currentIndex = next
        #endif
    }

    @MainActor
    private func loadHighRes(_ item: AgentGalleryImage) async {
        guard loadedImages[item.id] == nil else { return }
        do {
            let bytes: Data
            if let existing = rawData(for: item) {
                bytes = existing
            } else {
                bytes = try await item.load(item.path)
                guard !Task.isCancelled else { return }
                loadedData[item.id] = bytes
            }
            let preview = await Task.detached { agentPreview(bytes, pixels: 3200) }.value
            guard !Task.isCancelled else { return }
            if let preview {
                loadedImages[item.id] = preview
                failedIDs.remove(item.id)
            } else if item.initialThumbnail == nil {
                failedIDs.insert(item.id)
            }
        } catch {
            if !Task.isCancelled && item.initialThumbnail == nil {
                failedIDs.insert(item.id)
            }
        }
    }

    #if os(macOS)
    @MainActor
    private func copyCurrent() async {
        guard let current else { return }
        await copyItem(current)
    }
    #endif

    @MainActor
    private func copyItem(_ item: AgentGalleryImage) async {
        guard !copying else { return }
        copying = true
        saveError = ""
        defer { copying = false }
        var raw: Data?
        if let loadOriginal = item.loadOriginal, let fetched = try? await loadOriginal(item.path) {
            raw = fetched.data
        } else if let existing = rawData(for: item) {
            raw = existing
        } else {
            raw = try? await item.load(item.path)
        }
        if let raw, ImageClipboard.copy(data: raw) {
            noticeText = "已复制图片"
            try? await Task.sleep(for: .seconds(1.8))
            if noticeText == "已复制图片" { noticeText = "" }
        } else {
            saveError = "复制图片失败"
        }
    }

    @MainActor
    private func saveItem(_ item: AgentGalleryImage) async {
        guard !saving else { return }
        saving = true
        saveError = ""
        defer { saving = false }
        do {
            let (raw, contentType): (Data, String?)
            if let loadOriginal = item.loadOriginal {
                (raw, contentType) = try await loadOriginal(item.path)
            } else if let existing = rawData(for: item) {
                (raw, contentType) = (existing, nil)
            } else {
                (raw, contentType) = (try await item.load(item.path), nil)
            }
            let saved = try await saveAgentImage(data: raw, name: item.name, contentType: contentType)
            if saved {
                noticeText = "已保存图片"
                try? await Task.sleep(for: .seconds(1.8))
                if noticeText == "已保存图片" { noticeText = "" }
            }
        } catch {
            saveError = saveImageErrorMessage(error)
        }
    }
}

private enum AgentImageSaveError: LocalizedError {
    case unreadableImage

    var errorDescription: String? {
        switch self {
        case .unreadableImage: "无法解析图片内容"
        }
    }
}

private func saveImageErrorMessage(_ error: Error) -> String {
    if let core = error as? CoreError { return core.message }
    let nsError = error as NSError
    if (nsError.domain == "PHPhotosErrorDomain" && (nsError.code == 3310 || nsError.code == 3311)) ||
        (nsError.domain == "ALAssetsLibraryErrorDomain" && (nsError.code == -3311 || nsError.code == -3312)) {
        return "没有相册写入权限，请在系统设置中允许访问照片"
    }
    return error.localizedDescription
}

private func detectedImageType(data: Data, contentType: String?) -> UTType? {
    if let source = CGImageSourceCreateWithData(data as CFData, nil),
       let uti = CGImageSourceGetType(source) as String?,
       let type = UTType(uti) {
        return type
    }
    if let rawMime = contentType?.split(separator: ";", maxSplits: 1).first {
        let mime = rawMime.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if !mime.isEmpty, let type = UTType(mimeType: mime) {
            return type
        }
    }
    return nil
}

private func preferredImageExtension(for type: UTType) -> String? {
    if type == .jpeg { return "jpg" }
    return type.preferredFilenameExtension
}

private func resolvedImageFileName(name: String, actualType: UTType?) -> String {
    let cleaned = name
        .trimmingCharacters(in: .whitespacesAndNewlines)
        .replacingOccurrences(of: "/", with: "_")
        .replacingOccurrences(of: ":", with: "_")
    let baseName = cleaned.isEmpty ? "image" : cleaned
    guard let actualType, let preferredExt = preferredImageExtension(for: actualType) else {
        return cleaned.isEmpty ? "image.png" : cleaned
    }
    let existingExt = (baseName as NSString).pathExtension
    if !existingExt.isEmpty,
       let existingType = UTType(filenameExtension: existingExt.lowercased()),
       existingType.conforms(to: actualType) {
        return baseName
    }
    let stem = existingExt.isEmpty ? baseName : (baseName as NSString).deletingPathExtension
    let safeStem = stem.isEmpty ? "image" : stem
    return "\(safeStem).\(preferredExt)"
}

#if os(iOS)
private final class PhotoAlbumSaver: NSObject, @unchecked Sendable {
    private let lock = NSLock()
    private var continuation: CheckedContinuation<Void, Error>?
    private var selfRetain: PhotoAlbumSaver?

    @MainActor
    func save(_ image: UIImage) async throws {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
            lock.lock()
            self.continuation = continuation
            self.selfRetain = self
            lock.unlock()
            UIImageWriteToSavedPhotosAlbum(
                image,
                self,
                #selector(PhotoAlbumSaver.image(_:didFinishSavingWithError:contextInfo:)),
                nil
            )
        }
    }

    @objc
    private func image(_ image: UIImage, didFinishSavingWithError error: NSError?, contextInfo: UnsafeMutableRawPointer?) {
        lock.lock()
        let pending = continuation
        continuation = nil
        selfRetain = nil
        lock.unlock()
        if let error {
            pending?.resume(throwing: error)
        } else {
            pending?.resume()
        }
    }
}
#endif

@MainActor
@discardableResult
private func saveAgentImage(data: Data, name: String, contentType: String? = nil) async throws -> Bool {
    #if os(macOS)
    let actualType = detectedImageType(data: data, contentType: contentType)
    let panel = NSSavePanel()
    panel.nameFieldStringValue = resolvedImageFileName(name: name, actualType: actualType)
    if let actualType {
        panel.allowedContentTypes = [actualType]
    }
    panel.canCreateDirectories = true
    guard panel.runModal() == .OK, let url = panel.url else { return false }
    try data.write(to: url, options: .atomic)
    return true
    #else
    guard let img = UIImage(data: data) else { throw AgentImageSaveError.unreadableImage }
    try await PhotoAlbumSaver().save(img)
    return true
    #endif
}

func agentPreview(_ data: Data, pixels: Int) -> CGImage? {
    guard let source = CGImageSourceCreateWithData(data as CFData, [kCGImageSourceShouldCache: false] as CFDictionary) else { return nil }
    return CGImageSourceCreateThumbnailAtIndex(source, 0, [
        kCGImageSourceCreateThumbnailFromImageAlways: true,
        kCGImageSourceCreateThumbnailWithTransform: true,
        kCGImageSourceThumbnailMaxPixelSize: pixels,
    ] as CFDictionary)
}
