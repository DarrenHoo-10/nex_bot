import ImageIO
import SwiftUI
import UniformTypeIdentifiers
import NexClientKit
#if os(iOS)
import PhotosUI
#endif

/// Selects a draft only. Cancelling the picker or the containing create sheet writes nothing.
struct NewAgentAvatarField: View {
    @Binding var appearance: AgentAppearance?
    @State private var choice = AgentAppearance.graphic("secretary-01")
    @State private var picking = false
    @State private var uploading = false

    var body: some View {
        Button {
            choice = appearance ?? .graphic("secretary-01")
            picking = true
        } label: {
            HStack {
                if let appearance { AgentAvatar(appearance: appearance, size: 32) }
                else { Image(systemName: "person.crop.circle").frame(width: 32, height: 32) }
                Text("选择头像")
            }
        }
        .sheet(isPresented: $picking) {
            VStack(spacing: 14) {
                ScrollView { RoleAvatarOptions(choice: $choice, onUploadingChange: { uploading = $0 }).padding(4) }
                HStack {
                    Button("取消") { picking = false }.keyboardShortcut(.cancelAction).disabled(uploading)
                    Spacer()
                    Button("使用头像") { appearance = choice; picking = false }.keyboardShortcut(.defaultAction).disabled(uploading)
                }
            }
            .padding()
            .interactiveDismissDisabled(uploading)
            #if os(macOS)
            .frame(width: 460, height: 480)
            #else
            .presentationDetents([.large])
            #endif
        }
    }
}

/// One additive catalog on both Apple clients. Descriptions are for VoiceOver only.
struct RoleAvatarOptions: View {
    @Binding var choice: AgentAppearance
    var columns = 4
    var onUploadingChange: ((Bool) -> Void)? = nil
    @Environment(WorkspaceStore.self) private var workspace: WorkspaceStore?
    @State private var uploadedCustomID: String?
    @State private var uploading = false
    @State private var uploadError: String?
    @State private var pickingFile = false
    #if os(iOS)
    @State private var pickingPhotos = false
    @State private var photoItem: PhotosPickerItem?
    #endif
    private var shape: String { if case .companion(let s, _) = choice { s } else { "soft" } }
    private var color: String { if case .companion(_, let c) = choice { c } else { "teal" } }
    private var shownCustomID: String? {
        if case .custom(let id) = choice { return id }
        return uploadedCustomID
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            if workspace != nil {
                customAvatarSection
                Divider().overlay(Theme.border)
            }
            Text("角色").font(.subheadline.weight(.semibold))
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 10), count: 3), spacing: 10) {
                ForEach(QAvatarCatalog.ids, id: \.self) { id in
                    VStack(spacing: 4) {
                        option(.q(id), label: "选择\(QAvatarCatalog.names[id] ?? id)", size: 88)
                        Text(QAvatarCatalog.names[id] ?? id).font(.caption)
                    }
                }
            }
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 10), count: columns), spacing: 10) {
                ForEach(AvatarCatalog.graphics) { item in
                    option(.graphic(item.id), label: item.description, size: 54)
                        .accessibilityIdentifier("graphic-\(item.id)")
                }
            }
            Divider().overlay(Theme.border)
            HStack(spacing: 8) {
                ForEach(AvatarCatalog.shapes) { item in
                    option(.companion(shape: item.id, color: color), label: "轮廓 \(item.name)", size: 36)
                }
            }
            HStack(spacing: 12) {
                ForEach(AvatarCatalog.colors) { item in
                    Button { choice = .companion(shape: shape, color: item.id) } label: {
                        Circle().fill(Color(hex: item.hex)).frame(width: 26, height: 26)
                            .overlay {
                                if case .companion(_, let c) = choice, c == item.id {
                                    Image(systemName: "checkmark").font(.system(size: 11, weight: .bold)).foregroundStyle(.white)
                                }
                            }
                            .frame(minWidth: 44, minHeight: 44).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain).accessibilityLabel("颜色 \(item.name)")
                }
            }
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 6), count: 5), spacing: 6) {
                ForEach(0..<20, id: \.self) { index in
                    let s = AvatarCatalog.shapes[index / 5], c = AvatarCatalog.colors[index % 5]
                    option(.companion(shape: s.id, color: c.id), label: AvatarCatalog.companionName(shape: s.id, color: c.id), size: 32)
                }
            }
        }
        .onDisappear { onUploadingChange?(false) }
        #if os(iOS)
        .photosPicker(isPresented: $pickingPhotos, selection: $photoItem, matching: .images)
        .onChange(of: photoItem) { _, picked in
            guard let picked else { return }
            photoItem = nil
            Task {
                guard let data = try? await picked.loadTransferable(type: Data.self) else {
                    uploadError = "无法读取所选图片"
                    return
                }
                await uploadRawImage(data)
            }
        }
        #endif
        .fileImporter(isPresented: $pickingFile, allowedContentTypes: [.image], allowsMultipleSelection: false) { result in
            switch result {
            case .failure(let cause):
                uploadError = cause.localizedDescription
            case .success(let urls):
                guard let url = urls.first else { return }
                let permitted = url.startAccessingSecurityScopedResource()
                defer { if permitted { url.stopAccessingSecurityScopedResource() } }
                if let size = try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize, size > 32 * 1024 * 1024 {
                    uploadError = "图片不能超过 10 MB"
                    return
                }
                guard let data = try? Data(contentsOf: url, options: .mappedIfSafe) else {
                    uploadError = "无法读取所选图片"
                    return
                }
                Task { await uploadRawImage(data) }
            }
        }
    }

    private var customAvatarSection: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("自定义头像").font(.subheadline.weight(.semibold))
            HStack(spacing: 12) {
                if let shownCustomID {
                    option(.custom(shownCustomID), label: "选择自定义头像", size: 48)
                        .frame(width: 68)
                        .disabled(uploading)
                }
                VStack(alignment: .leading, spacing: 6) {
                    #if os(iOS)
                    Menu {
                        Button("相册选择", systemImage: "photo.on.rectangle.angled") { pickingPhotos = true }
                        Button("选择文件", systemImage: "folder") { pickingFile = true }
                    } label: {
                        uploadButtonLabel
                    }
                    .disabled(uploading)
                    #else
                    Button { pickingFile = true } label: {
                        uploadButtonLabel
                    }
                    .buttonStyle(.plain)
                    .disabled(uploading)
                    #endif
                    Text("PNG / JPG / WebP / GIF，不超过 10 MB")
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                }
            }
            if let uploadError {
                Text(uploadError)
                    .font(.caption)
                    .foregroundStyle(Theme.danger)
            }
        }
    }

    private var uploadButtonLabel: some View {
        HStack(spacing: 6) {
            if uploading {
                ProgressView().controlSize(.small)
            } else {
                Image(systemName: "arrow.up.circle")
            }
            Text(uploading ? "上传中…" : (shownCustomID == nil ? "上传图片" : "更换图片"))
                .font(.subheadline.weight(.medium))
        }
        .foregroundStyle(Theme.foreground)
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
    }

    private func uploadRawImage(_ raw: Data) async {
        guard let workspace, !uploading else { return }
        uploading = true
        onUploadingChange?(true)
        uploadError = nil
        defer {
            uploading = false
            onUploadingChange?(false)
        }
        do {
            let payload = try Self.prepareUploadData(raw)
            let id = try await workspace.uploadBotAvatar(data: payload)
            uploadedCustomID = id
            choice = .custom(id)
        } catch {
            uploadError = CoreError.wrap(error).message
        }
    }

    private static func isSupportedWebImage(_ data: Data) -> Bool {
        let b = Array(data.prefix(12))
        if b.count >= 8 && b[0] == 137 && b[1] == 80 && b[2] == 78 && b[3] == 71 && b[4] == 13 && b[5] == 10 && b[6] == 26 && b[7] == 10 { return true }
        if b.count >= 3 && b[0] == 0xFF && b[1] == 0xD8 && b[2] == 0xFF { return true }
        if b.count >= 12 && b[0] == 0x52 && b[1] == 0x49 && b[2] == 0x46 && b[3] == 0x46 && b[8] == 0x57 && b[9] == 0x45 && b[10] == 0x42 && b[11] == 0x50 { return true }
        if b.count >= 6 && b[0] == 0x47 && b[1] == 0x49 && b[2] == 0x46 && b[3] == 0x38 && (b[4] == 0x37 || b[4] == 0x39) && b[5] == 0x61 { return true }
        return false
    }

    private static func prepareUploadData(_ raw: Data) throws -> Data {
        guard !raw.isEmpty else { throw CoreError(kind: .http, message: "图片内容为空", status: 400) }
        if isSupportedWebImage(raw) {
            guard raw.count <= CoreClient.botAvatarMaxBytes else {
                throw CoreError(kind: .http, message: "图片不能超过 10 MB", status: 400)
            }
            return raw
        }
        guard raw.count <= 32 * 1024 * 1024 else {
            throw CoreError(kind: .http, message: "图片不能超过 10 MB", status: 400)
        }
        guard let source = CGImageSourceCreateWithData(raw as CFData, nil) else {
            throw CoreError(kind: .http, message: "仅支持 PNG、JPG、WebP 或 GIF 图片", status: 400)
        }
        let thumbOptions: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: 2048,
        ]
        guard let cgImage = CGImageSourceCreateThumbnailAtIndex(source, 0, thumbOptions as CFDictionary)
                ?? CGImageSourceCreateImageAtIndex(source, 0, nil) else {
            throw CoreError(kind: .http, message: "无法读取所选图片", status: 400)
        }
        let buffer = NSMutableData()
        guard let destination = CGImageDestinationCreateWithData(buffer, UTType.jpeg.identifier as CFString, 1, nil) else {
            throw CoreError(kind: .http, message: "图片转换失败", status: 400)
        }
        let destOptions: [CFString: Any] = [
            kCGImageDestinationLossyCompressionQuality: 0.9,
            kCGImageDestinationBackgroundColor: CGColor(gray: 1, alpha: 1),
        ]
        CGImageDestinationAddImage(destination, cgImage, destOptions as CFDictionary)
        guard CGImageDestinationFinalize(destination), buffer.length > 0 else {
            throw CoreError(kind: .http, message: "图片转换失败", status: 400)
        }
        guard buffer.length <= CoreClient.botAvatarMaxBytes else {
            throw CoreError(kind: .http, message: "图片不能超过 10 MB", status: 400)
        }
        return buffer as Data
    }

    private func option(_ value: AgentAppearance, label: String, size: CGFloat) -> some View {
        let selected = choice == value
        return Button { choice = value } label: {
            AgentAvatar(appearance: value, size: size)
                .frame(maxWidth: .infinity).frame(height: size + 16)
                .background(selected ? Theme.brandSoft : Theme.card.opacity(0.65), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(selected ? Theme.identityAccent : Theme.border, lineWidth: selected ? 2 : 1))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityLabel(label)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}
