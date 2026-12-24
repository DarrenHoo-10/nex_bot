import AVFoundation
import ImageIO
import Observation
import os
import Photos
import PhotosUI
import SwiftUI
import UIKit
import UniformTypeIdentifiers

struct InlinePickedPhoto: Sendable {
    let name: String
    let data: Data
}

private enum InlinePhotoEncoder {
    static let maxBytes = 5 * 1024 * 1024
    static let maxEdge = 1920
    /// What Core reads as a picture (shared/cli-images.ts).
    static let uploadableTypes: Set<String> = [UTType.png.identifier, UTType.jpeg.identifier, UTType.webP.identifier]

    static func encode(data: Data, name: String, original: Bool) throws -> InlinePickedPhoto {
        let baseName = ((name as NSString).deletingPathExtension).isEmpty
            ? "照片"
            : (name as NSString).deletingPathExtension
        guard !data.isEmpty else { throw PhotoEncodeError.empty }
        guard let source = CGImageSourceCreateWithData(data as CFData, nil) else {
            guard data.count <= maxBytes else { throw PhotoEncodeError.readFailed }
            return InlinePickedPhoto(name: name.isEmpty ? "照片.jpg" : name, data: data)
        }
        if original {
            if let type = CGImageSourceGetType(source) as String?, uploadableTypes.contains(type) {
                guard data.count <= maxBytes else { throw PhotoEncodeError.originalTooLarge }
                return InlinePickedPhoto(name: name.isEmpty ? "照片.jpg" : name, data: data)
            }
            // HEIC, the iPhone camera's own format, is not read as a picture by Core: keep the size, change the format.
            let info = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any]
            let width = info?[kCGImagePropertyPixelWidth] as? Int ?? 0, height = info?[kCGImagePropertyPixelHeight] as? Int ?? 0
            guard max(width, height) > 0 else { throw PhotoEncodeError.readFailed }
            for quality in [0.95, 0.85, 0.75] {
                if let jpeg = jpeg(source, edge: max(width, height), quality: quality) {
                    return InlinePickedPhoto(name: "\(baseName).jpg", data: jpeg)
                }
            }
            throw PhotoEncodeError.originalTooLarge
        }
        for (edge, quality) in [(maxEdge, 0.82), (maxEdge, 0.68), (1440, 0.72), (1024, 0.68)] {
            if let jpeg = jpeg(source, edge: edge, quality: quality) {
                return InlinePickedPhoto(name: "\(baseName).jpg", data: jpeg)
            }
        }
        throw PhotoEncodeError.tooLarge
    }

    /// The first image as an upright JPEG no longer than `edge`; nil when it cannot be made or is over the upload limit.
    private static func jpeg(_ source: CGImageSource, edge: Int, quality: Double) -> Data? {
        let thumbOptions: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: edge,
        ]
        let out = NSMutableData()
        guard let cgImage = CGImageSourceCreateThumbnailAtIndex(source, 0, thumbOptions as CFDictionary),
              let destination = CGImageDestinationCreateWithData(out, UTType.jpeg.identifier as CFString, 1, nil) else { return nil }
        let destOptions: [CFString: Any] = [
            kCGImageDestinationLossyCompressionQuality: quality,
            kCGImageDestinationBackgroundColor: CGColor(gray: 1, alpha: 1),
        ]
        CGImageDestinationAddImage(destination, cgImage, destOptions as CFDictionary)
        guard CGImageDestinationFinalize(destination), out.length > 0, out.length <= maxBytes else { return nil }
        return out as Data
    }

    static func encode(image: UIImage, original: Bool) throws -> InlinePickedPhoto {
        let timestamp = Int(Date().timeIntervalSince1970)
        let name = "photo-\(timestamp).jpg"
        if original {
            for quality in [0.95, 0.85] {
                if let data = image.jpegData(compressionQuality: quality), !data.isEmpty, data.count <= maxBytes {
                    return InlinePickedPhoto(name: name, data: data)
                }
            }
            throw PhotoEncodeError.originalTooLarge
        }
        if let raw = image.jpegData(compressionQuality: 0.92), let encoded = try? encode(data: raw, name: name, original: false) {
            return encoded
        }
        for quality in [0.82, 0.68, 0.5] {
            if let data = image.jpegData(compressionQuality: quality), !data.isEmpty, data.count <= maxBytes {
                return InlinePickedPhoto(name: name, data: data)
            }
        }
        throw PhotoEncodeError.tooLarge
    }

    enum PhotoEncodeError: LocalizedError {
        case empty
        case readFailed
        case originalTooLarge
        case tooLarge

        var errorDescription: String? {
            switch self {
            case .empty: return "图片内容为空"
            case .readFailed: return "无法读取所选图片"
            case .originalTooLarge: return "原图超过 5 MB，请取消勾选原图后发送"
            case .tooLarge: return "图片超过 5 MB，请选择更小的图片"
            }
        }
    }
}

@Observable
@MainActor
private final class InlinePhotoTrayModel {
    enum PermissionState: Equatable {
        case loading
        case authorized
        case limited
        case denied
    }

    var permission: PermissionState = .loading
    var assetIDs: [String] = []
    var thumbnails: [String: UIImage] = [:]

    private var assetsByID: [String: PHAsset] = [:]
    private let imageManager = PHCachingImageManager()
    private var requestedThumbIDs: Set<String> = []
    private static let recentLimit = 40
    private static let thumbPixelSize = CGSize(width: 360, height: 480)

    func load(requestIfNeeded: Bool) async {
        var status = PHPhotoLibrary.authorizationStatus(for: .readWrite)
        if status == .notDetermined && requestIfNeeded {
            status = await PHPhotoLibrary.requestAuthorization(for: .readWrite)
        }
        switch status {
        case .authorized:
            permission = .authorized
            fetchRecentAssets()
        case .limited:
            permission = .limited
            fetchRecentAssets()
        case .denied, .restricted:
            permission = .denied
            assetIDs = []
            assetsByID = [:]
        case .notDetermined:
            permission = .denied
            assetIDs = []
            assetsByID = [:]
        @unknown default:
            permission = .denied
            assetIDs = []
            assetsByID = [:]
        }
    }

    private func fetchRecentAssets() {
        let options = PHFetchOptions()
        options.sortDescriptors = [NSSortDescriptor(key: "creationDate", ascending: false)]
        options.fetchLimit = Self.recentLimit
        let result = PHAsset.fetchAssets(with: .image, options: options)
        var ids: [String] = []
        var map: [String: PHAsset] = [:]
        ids.reserveCapacity(result.count)
        result.enumerateObjects { asset, _, _ in
            let id = asset.localIdentifier
            ids.append(id)
            map[id] = asset
        }
        assetIDs = ids
        assetsByID = map
        let valid = Set(ids)
        thumbnails = thumbnails.filter { valid.contains($0.key) }
        requestedThumbIDs = requestedThumbIDs.intersection(valid)
    }

    func requestThumbnailIfNeeded(for id: String) {
        guard thumbnails[id] == nil, !requestedThumbIDs.contains(id), let asset = assetsByID[id] else { return }
        requestedThumbIDs.insert(id)
        let options = PHImageRequestOptions()
        options.deliveryMode = .opportunistic
        options.resizeMode = .fast
        options.isNetworkAccessAllowed = true
        imageManager.requestImage(
            for: asset,
            targetSize: Self.thumbPixelSize,
            contentMode: .aspectFill,
            options: options
        ) { [weak self] image, _ in
            guard let image else { return }
            Task { @MainActor [weak self] in
                self?.thumbnails[id] = image
            }
        }
    }

    func loadPhotos(ids: [String], original: Bool) async throws -> [InlinePickedPhoto] {
        var output: [InlinePickedPhoto] = []
        for (index, id) in ids.enumerated() {
            guard let asset = assetsByID[id] else { continue }
            let resourceName = PHAssetResource.assetResources(for: asset).first?.originalFilename
                ?? "照片-\(index + 1).jpg"
            let rawData = try await requestImageData(for: asset)
            let encoded = try await Task.detached(priority: .userInitiated) {
                try InlinePhotoEncoder.encode(data: rawData, name: resourceName, original: original)
            }.value
            output.append(encoded)
        }
        return output
    }

    private func requestImageData(for asset: PHAsset) async throws -> Data {
        let options = PHImageRequestOptions()
        options.version = .current
        options.deliveryMode = .highQualityFormat
        options.isNetworkAccessAllowed = true
        let once = OSAllocatedUnfairLock(initialState: false)
        return try await withCheckedThrowingContinuation { continuation in
            imageManager.requestImageDataAndOrientation(for: asset, options: options) { data, _, _, info in
                let shouldResume = once.withLock { resumed -> Bool in
                    if resumed { return false }
                    resumed = true
                    return true
                }
                guard shouldResume else { return }
                if let data, !data.isEmpty {
                    continuation.resume(returning: data)
                } else if let error = info?[PHImageErrorKey] as? Error {
                    continuation.resume(throwing: error)
                } else {
                    continuation.resume(throwing: InlinePhotoEncoder.PhotoEncodeError.readFailed)
                }
            }
        }
    }
}

/// Feishu-style inline photo tray displayed beneath the iOS composer (camera + system gallery rail,
/// horizontal recent photos strip with numbered selection badges, and bottom 原图 + 发送 bar).
struct InlinePhotoTray: View {
    let maxCount: Int
    var disabled: Bool = false
    let onSend: ([InlinePickedPhoto]) -> Void
    let onError: (String) -> Void
    let onClose: () -> Void

    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.scenePhase) private var scenePhase
    @State private var model = InlinePhotoTrayModel()
    @State private var selectedIDs: [String] = []
    @State private var sendOriginal = false
    @State private var busy = false
    @State private var showGallery = false
    @State private var galleryItems: [PhotosPickerItem] = []
    @State private var showCamera = false

    private var railBackground: Color {
        colorScheme == .dark
            ? Color(red: 0x23 / 255.0, green: 0x24 / 255.0, blue: 0x28 / 255.0)
            : Color(red: 0x2C / 255.0, green: 0x2D / 255.0, blue: 0x31 / 255.0)
    }

    private var sendDisabled: Bool { disabled || busy || selectedIDs.isEmpty }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 0) {
                VStack(spacing: 0) {
                    Button {
                        Task { await openCamera() }
                    } label: {
                        Image(systemName: "camera")
                            .font(.system(size: 20, weight: .medium))
                            .foregroundStyle(.white.opacity(0.92))
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .disabled(disabled || busy)
                    .accessibilityLabel("拍照")

                    Rectangle()
                        .fill(Color.white.opacity(0.12))
                        .frame(height: 1)

                    Button {
                        if maxCount <= 0 {
                            onError("最多添加 5 张图片")
                        } else {
                            showGallery = true
                        }
                    } label: {
                        Image(systemName: "photo.on.rectangle")
                            .font(.system(size: 20, weight: .medium))
                            .foregroundStyle(.white.opacity(0.92))
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .disabled(disabled || busy)
                    .accessibilityLabel("系统相册")
                }
                .frame(width: 64)
                .background(railBackground)

                stripContent
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(Theme.secondary)
            }
            .frame(height: 212)

            Rectangle()
                .fill(Theme.border)
                .frame(height: 1)

            HStack(spacing: 12) {
                Button {
                    sendOriginal.toggle()
                } label: {
                    HStack(spacing: 8) {
                        ZStack {
                            Circle()
                                .strokeBorder(sendOriginal ? Theme.brand : Theme.muted, lineWidth: 1.5)
                                .background(Circle().fill(sendOriginal ? Theme.brand : Color.clear))
                                .frame(width: 19, height: 19)
                            if sendOriginal {
                                Image(systemName: "checkmark")
                                    .font(.system(size: 10, weight: .bold))
                                    .foregroundStyle(.white)
                            }
                        }
                        Text("原图")
                            .font(.system(size: 13.5, weight: .medium))
                            .foregroundStyle(Theme.foreground)
                    }
                    .padding(.vertical, 6)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .disabled(disabled || busy)
                .accessibilityLabel("原图")
                .accessibilityValue(sendOriginal ? "已开启" : "未开启")

                Spacer(minLength: 0)

                Button {
                    Task { await sendSelected() }
                } label: {
                    Text(busy ? "发送中…" : (selectedIDs.isEmpty ? "发送" : "发送 (\(selectedIDs.count))"))
                        .font(.system(size: 13.5, weight: .medium))
                        .foregroundStyle(sendDisabled ? Theme.muted : Color.white)
                        .padding(.horizontal, 14)
                        .frame(minWidth: 68, minHeight: 32)
                        .background(
                            sendDisabled ? Theme.wash : Theme.brand,
                            in: RoundedRectangle(cornerRadius: 8, style: .continuous)
                        )
                }
                .buttonStyle(.plain)
                .disabled(sendDisabled)
            }
            .padding(.horizontal, 12)
            .frame(height: 48)
            .background(Theme.card)
        }
        .clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .strokeBorder(Theme.border, lineWidth: 1)
        )
        .task {
            await model.load(requestIfNeeded: true)
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active {
                Task { await model.load(requestIfNeeded: false) }
            }
        }
        .photosPicker(
            isPresented: $showGallery,
            selection: $galleryItems,
            maxSelectionCount: max(1, maxCount),
            matching: .images
        )
        .onChange(of: galleryItems) { _, items in
            guard !items.isEmpty else { return }
            let picked = items
            galleryItems = []
            Task { await handleGallerySelection(picked) }
        }
        .fullScreenCover(isPresented: $showCamera) {
            InlineCameraCaptureView(
                onCapture: { image in
                    showCamera = false
                    Task { await handleCameraCapture(image) }
                },
                onCancel: {
                    showCamera = false
                }
            )
            .ignoresSafeArea()
        }
    }

    @ViewBuilder
    private var stripContent: some View {
        switch model.permission {
        case .loading:
            HStack(spacing: 3) {
                ForEach(0..<3, id: \.self) { _ in
                    Rectangle()
                        .fill(Theme.foreground.opacity(0.07))
                        .frame(width: 132)
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 3)

        case .denied:
            VStack(spacing: 10) {
                Text("未开启相册权限")
                    .font(.system(size: 13))
                    .foregroundStyle(Theme.muted)
                Button("去设置") {
                    if let url = URL(string: UIApplication.openSettingsURLString) {
                        UIApplication.shared.open(url)
                    }
                }
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(Theme.foreground)
                .padding(.horizontal, 14)
                .frame(height: 32)
                .background(Theme.card, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .strokeBorder(Theme.border, lineWidth: 1)
                )
            }

        case .authorized, .limited:
            if model.assetIDs.isEmpty {
                VStack(spacing: 10) {
                    Text(model.permission == .limited ? "暂无已授权照片" : "暂无照片")
                        .font(.system(size: 13))
                        .foregroundStyle(Theme.muted)
                    if model.permission == .limited {
                        Button("系统相册") { showGallery = true }
                            .font(.system(size: 13, weight: .medium))
                            .foregroundStyle(Theme.foreground)
                            .padding(.horizontal, 14)
                            .frame(height: 32)
                            .background(Theme.card, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                            .overlay(
                                RoundedRectangle(cornerRadius: 8, style: .continuous)
                                    .strokeBorder(Theme.border, lineWidth: 1)
                            )
                    }
                }
            } else {
                ScrollView(.horizontal, showsIndicators: false) {
                    LazyHStack(spacing: 3) {
                        ForEach(model.assetIDs, id: \.self) { id in
                            let selectionIndex = selectedIDs.firstIndex(of: id)
                            Button {
                                toggleSelection(id)
                            } label: {
                                ZStack(alignment: .topTrailing) {
                                    Group {
                                        if let image = model.thumbnails[id] {
                                            Image(uiImage: image)
                                                .resizable()
                                                .scaledToFill()
                                        } else {
                                            Rectangle()
                                                .fill(Theme.foreground.opacity(0.07))
                                        }
                                    }
                                    .frame(width: 132, height: 212)
                                    .clipped()
                                    .opacity(selectionIndex != nil ? 0.86 : 1)

                                    selectionBadge(index: selectionIndex)
                                        .padding(8)
                                }
                                .frame(width: 132, height: 212)
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .disabled(disabled || busy)
                            .onAppear {
                                model.requestThumbnailIfNeeded(for: id)
                            }
                        }
                    }
                    .padding(.horizontal, 3)
                }
            }
        }
    }

    @ViewBuilder
    private func selectionBadge(index: Int?) -> some View {
        ZStack {
            if let index {
                Circle()
                    .fill(Theme.brand)
                    .frame(width: 24, height: 24)
                Text("\(index + 1)")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(.white)
            } else {
                Circle()
                    .fill(Color.black.opacity(0.34))
                    .frame(width: 24, height: 24)
                    .overlay(Circle().strokeBorder(Color.white.opacity(0.92), lineWidth: 1.75))
            }
        }
        .shadow(color: .black.opacity(0.25), radius: 2, y: 1)
    }

    private func toggleSelection(_ id: String) {
        if let existing = selectedIDs.firstIndex(of: id) {
            selectedIDs.remove(at: existing)
            return
        }
        guard maxCount > 0 else {
            onError("最多添加 5 张图片")
            return
        }
        guard selectedIDs.count < maxCount else {
            onError("最多还可选择 \(maxCount) 张图片")
            return
        }
        selectedIDs.append(id)
    }

    private func openCamera() async {
        guard maxCount > 0 else {
            onError("最多添加 5 张图片")
            return
        }
        guard UIImagePickerController.isSourceTypeAvailable(.camera) else {
            onError("当前设备不支持拍照")
            return
        }
        let status = AVCaptureDevice.authorizationStatus(for: .video)
        switch status {
        case .authorized:
            showCamera = true
        case .notDetermined:
            let granted = await AVCaptureDevice.requestAccess(for: .video)
            if granted {
                showCamera = true
            } else {
                onError("未获得相机权限")
            }
        case .denied, .restricted:
            onError("请在系统设置中开启相机权限")
        @unknown default:
            onError("未获得相机权限")
        }
    }

    private func sendSelected() async {
        guard !selectedIDs.isEmpty, !busy else { return }
        busy = true
        defer { busy = false }
        do {
            let photos = try await model.loadPhotos(ids: selectedIDs, original: sendOriginal)
            guard !photos.isEmpty else { return }
            onClose()
            onSend(photos)
        } catch {
            onError(error.localizedDescription)
        }
    }

    private func handleGallerySelection(_ items: [PhotosPickerItem]) async {
        guard !items.isEmpty, !busy else { return }
        busy = true
        defer { busy = false }
        let original = sendOriginal
        var encodedPhotos: [InlinePickedPhoto] = []
        var firstError: String?
        for (index, item) in items.prefix(max(0, maxCount)).enumerated() {
            do {
                guard let data = try await item.loadTransferable(type: Data.self), !data.isEmpty else {
                    firstError = firstError ?? "无法读取所选图片"
                    continue
                }
                let ext = item.supportedContentTypes.first?.preferredFilenameExtension ?? "jpg"
                let name = "照片-\(index + 1).\(ext)"
                let photo = try await Task.detached(priority: .userInitiated) {
                    try InlinePhotoEncoder.encode(data: data, name: name, original: original)
                }.value
                encodedPhotos.append(photo)
            } catch {
                firstError = firstError ?? error.localizedDescription
            }
        }
        if let firstError, encodedPhotos.isEmpty {
            onError(firstError)
            return
        }
        if !encodedPhotos.isEmpty {
            onClose()
            onSend(encodedPhotos)
        }
    }

    private func handleCameraCapture(_ image: UIImage) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        let original = sendOriginal
        do {
            let photo = try InlinePhotoEncoder.encode(image: image, original: original)
            onClose()
            onSend([photo])
        } catch {
            onError(error.localizedDescription)
        }
    }
}

private struct InlineCameraCaptureView: UIViewControllerRepresentable {
    let onCapture: (UIImage) -> Void
    let onCancel: () -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(onCapture: onCapture, onCancel: onCancel)
    }

    func makeUIViewController(context: Context) -> UIImagePickerController {
        let picker = UIImagePickerController()
        picker.sourceType = .camera
        picker.cameraCaptureMode = .photo
        picker.allowsEditing = false
        picker.delegate = context.coordinator
        return picker
    }

    func updateUIViewController(_ uiViewController: UIImagePickerController, context: Context) {}

    final class Coordinator: NSObject, UINavigationControllerDelegate, UIImagePickerControllerDelegate {
        let onCapture: (UIImage) -> Void
        let onCancel: () -> Void

        init(onCapture: @escaping (UIImage) -> Void, onCancel: @escaping () -> Void) {
            self.onCapture = onCapture
            self.onCancel = onCancel
        }

        func imagePickerControllerDidCancel(_ picker: UIImagePickerController) {
            onCancel()
        }

        func imagePickerController(
            _ picker: UIImagePickerController,
            didFinishPickingMediaWithInfo info: [UIImagePickerController.InfoKey: Any]
        ) {
            if let image = info[.originalImage] as? UIImage {
                onCapture(image)
            } else {
                onCancel()
            }
        }
    }
}
