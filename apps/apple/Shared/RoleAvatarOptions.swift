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
    @State private var choice = AgentAppearance.plush(.blue)
    @State private var picking = false
    @State private var uploading = false

    var body: some View {
        Button {
            choice = appearance ?? .plush(.blue)
            picking = true
        } label: {
            HStack {
                if let appearance { AgentAvatar(appearance: appearance, size: 32) }
                else { Image(systemName: "person.crop.circle").frame(width: 32, height: 32).hitSlop() }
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

/// Shared companion catalog and custom image picker on both Apple clients.
struct RoleAvatarOptions: View {
    @Binding var choice: AgentAppearance
    var onUploadingChange: ((Bool) -> Void)? = nil
    @Environment(WorkspaceStore.self) private var workspace: WorkspaceStore?

    private var customID: String? {
        if case .custom(let id) = choice { return id }
        return nil
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 10), count: 3), spacing: 10) {
                ForEach(PlushAvatar.allCases, id: \.self) { avatar in
                    let value = AgentAppearance.plush(avatar)
                    AvatarTile(label: avatar.name, selected: choice == value, tint: value.accent, action: { choice = value }) {
                        AgentAvatar(appearance: value, size: 72)
                    }.accessibilityIdentifier("plush-\(avatar.rawValue)")
                }
            }
            if workspace != nil {
                Divider().overlay(Theme.border)
                AvatarUpload(selectedID: customID, onUploadingChange: onUploadingChange) { choice = .custom($0) }
            }
        }
    }
}

struct AvatarTile<Art: View>: View {
    let label: String
    let selected: Bool
    let tint: Color
    let action: () -> Void
    @ViewBuilder var art: () -> Art

    var body: some View {
        Button(action: action) {
            VStack(spacing: 6) {
                art()
                Text(label).font(.caption.weight(.medium)).lineLimit(1).minimumScaleFactor(0.8)
            }
            .frame(maxWidth: .infinity).padding(.vertical, 10)
            .background(selected ? Theme.brandSoft : tint.opacity(0.08), in: RoundedRectangle(cornerRadius: 14))
            .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(selected ? Theme.identityAccent : .clear, lineWidth: 2))
            .overlay(alignment: .topTrailing) {
                if selected {
                    Image(systemName: "checkmark.circle.fill").font(.system(size: 16))
                        .foregroundStyle(Theme.primaryForeground, Theme.primary).padding(6)
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityLabel(label)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

/// Both account and assistant editors upload the original bytes through the same workspace.
struct AvatarUpload: View {
    var account = false
    let selectedID: String?
    let onUploadingChange: ((Bool) -> Void)?
    let select: (String) -> Void
    @Environment(WorkspaceStore.self) private var workspace: WorkspaceStore?
    @State private var uploadedCustomID: String?
    @State private var uploading = false
    @State private var uploadError: String?
    @State private var pickingFile = false
    #if os(iOS)
    @State private var pickingPhotos = false
    @State private var photoItem: PhotosPickerItem?
    #endif
    private var shownCustomID: String? { selectedID ?? uploadedCustomID }

    var body: some View {
        customAvatarSection
        .onChange(of: selectedID, initial: true) { _, id in
            if let id { uploadedCustomID = id }
        }
        .onDisappear { onUploadingChange?(false) }
        #if os(iOS)
        .photosPicker(isPresented: $pickingPhotos, selection: $photoItem, matching: .images, preferredItemEncoding: .current)
        .onChange(of: photoItem) { _, picked in
            guard let picked else { return }
            photoItem = nil
            Task { await uploadRawImage { try? await picked.loadTransferable(type: Data.self) } }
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
                Task { await uploadRawImage { data } }
            }
        }
    }

    private var customAvatarSection: some View {
        VStack(alignment: account ? .center : .leading, spacing: 10) {
            if !account { Text("自定义头像").font(.subheadline.weight(.semibold)) }
            HStack(spacing: 12) {
                if let shownCustomID {
                    Button { select(shownCustomID) } label: {
                        if account {
                            UserAvatar(workspace: workspace, size: 34, choice: .custom(shownCustomID), animated: false)
                                .modifier(PortraitSelection(selected: selectedID == shownCustomID))
                                .padding(4)
                        } else {
                            AgentAvatar(appearance: .custom(shownCustomID), size: 48)
                                .padding(6)
                                .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 12))
                                .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(selectedID == shownCustomID ? Theme.identityAccent : .clear, lineWidth: 2))
                        }
                    }
                    .buttonStyle(.plain).disabled(uploading)
                    .accessibilityLabel("选择自定义头像")
                    .accessibilityAddTraits(selectedID == shownCustomID ? .isSelected : [])
                }
                VStack(alignment: account ? .center : .leading, spacing: 6) {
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
                    if !account {
                        Text("PNG / JPG / WebP / GIF，不超过 10 MB")
                            .font(.system(size: 12))
                            .foregroundStyle(Theme.muted)
                    }
                }
            }
            if let uploadError {
                Text(uploadError)
                    .font(.system(size: 12))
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
        .foregroundStyle(account ? PortraitTheme.ink : Theme.foreground)
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(account ? PortraitTheme.card : Theme.card, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous)
            .strokeBorder(account ? PortraitTheme.line : Theme.border, lineWidth: 1))
    }

    private func uploadRawImage(_ load: @MainActor () async -> Data?) async {
        guard let workspace, !uploading else { return }
        uploading = true
        onUploadingChange?(true)
        uploadError = nil
        defer {
            uploading = false
            onUploadingChange?(false)
        }
        do {
            guard let raw = await load() else { uploadError = "无法读取所选图片"; return }
            let payload = try Self.prepareUploadData(raw)
            let id = try await workspace.uploadBotAvatar(data: payload)
            uploadedCustomID = id
            select(id)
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

    static func prepareUploadData(_ raw: Data) throws -> Data {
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

}

struct RoleAvatarPreview: View {
    let choice: AgentAppearance
    let name: String
    @Binding var state: CompanionState
    let animated: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var replay = 0
    @State private var jumping = false

    var body: some View {
        VStack(spacing: 10) {
            switch choice {
            case .plush(let avatar):
                Button { jumping = true; replay += 1 } label: {
                    PlushAvatarBody(avatar: avatar, state: jumping ? .done : state, size: 184, animated: animated, onKey: true)
                        .id(replay).contentShape(Rectangle())
                }
                .buttonStyle(.plain).disabled(reduceMotion || !animated)
                .accessibilityLabel("让\(avatar.name)跳一下")
                .task(id: replay) {
                    guard jumping else { return }
                    do { try await Task.sleep(for: .milliseconds(920)); jumping = false }
                    catch { /* A new interaction took over. */ }
                }
            case .external, .custom:
                AgentAvatar(appearance: choice, state: state, size: 104, animated: animated)
            }
            Text(name).font(.headline).lineLimit(1)
            Text(state.label).font(.caption).foregroundStyle(Theme.muted)
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 4), count: 4), spacing: 4) {
                ForEach(CompanionState.allCases, id: \.self) { item in
                    Button {
                        jumping = false
                        state = item
                        replay += 1
                    } label: {
                        Text(item.previewLabel).font(.caption).lineLimit(1).minimumScaleFactor(0.85)
                            .frame(maxWidth: .infinity).frame(height: 34)
                            .foregroundStyle(state == item ? Theme.identityAccent : Theme.foreground)
                            .background(state == item ? Theme.card : .clear, in: RoundedRectangle(cornerRadius: 8))
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain).accessibilityLabel("预览状态 \(item.previewLabel)")
                    .accessibilityAddTraits(state == item ? .isSelected : [])
                }
            }
        }
        .onChange(of: choice) { _, _ in jumping = false; replay += 1 }
        .padding(12).frame(maxWidth: .infinity)
        .background { WorkspaceSurface(kind: .sidebar) }
        .clipShape(RoundedRectangle(cornerRadius: 18))
    }
}
