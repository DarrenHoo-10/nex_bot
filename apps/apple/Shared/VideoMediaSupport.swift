import AVFoundation
import AVKit
import SwiftUI
import UniformTypeIdentifiers
import NexClientKit
#if os(iOS)
import Photos
import UIKit
#else
import AppKit
#endif

/// Transferable video file wrapper for SwiftUI `PhotosPickerItem` (which requires `FileRepresentation` for `.movie`).
struct PickedVideoMovie: Transferable, Sendable {
    let url: URL

    static var transferRepresentation: some TransferRepresentation {
        FileRepresentation(contentType: .movie) { movie in
            SentTransferredFile(movie.url)
        } importing: { received in
            let dir = FileManager.default.temporaryDirectory
                .appendingPathComponent("NexBotPickedVideos", isDirectory: true)
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            let rawExt = received.file.pathExtension.lowercased()
            let ext = ChatAttachment.videoExtensions.contains(rawExt) ? rawExt : "mov"
            let dest = dir.appendingPathComponent("\(UUID().uuidString).\(ext)")
            if FileManager.default.fileExists(atPath: dest.path) {
                try? FileManager.default.removeItem(at: dest)
            }
            try FileManager.default.copyItem(at: received.file, to: dest)
            return Self(url: dest)
        }
    }
}

/// Extracted video frame thumbnail, formatted duration, and aspect ratio for message tiles and composer drafts.
struct VideoPreviewInfo: Sendable {
    let thumbnail: CGImage?
    let durationText: String?
    let aspectRatio: CGFloat?

    static func load(url: URL, maxDimension: CGFloat = 480) async -> VideoPreviewInfo {
        let asset = AVURLAsset(url: url)
        let durationSeconds = (try? await asset.load(.duration)).map(CMTimeGetSeconds)
        let durationText = durationSeconds.flatMap(formatDuration)
        let generator = AVAssetImageGenerator(asset: asset)
        generator.appliesPreferredTrackTransform = true
        generator.maximumSize = CGSize(width: maxDimension, height: maxDimension)
        let image: CGImage?
        if let generated = try? await generator.image(at: .zero) {
            image = generated.image
        } else {
            image = nil
        }
        let ratio: CGFloat? = image.flatMap { img in
            img.height > 0 ? CGFloat(img.width) / CGFloat(img.height) : nil
        }
        return VideoPreviewInfo(thumbnail: image, durationText: durationText, aspectRatio: ratio)
    }

    static func load(data: Data, name: String, maxDimension: CGFloat = 240) async -> VideoPreviewInfo {
        guard let tempURL = try? writeTempVideo(data: data, name: name) else {
            return VideoPreviewInfo(thumbnail: nil, durationText: nil, aspectRatio: nil)
        }
        defer { try? FileManager.default.removeItem(at: tempURL) }
        return await load(url: tempURL, maxDimension: maxDimension)
    }

    static func writeTempVideo(data: Data, name: String) throws -> URL {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("NexBotDraftVideos", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let rawExt = (name as NSString).pathExtension.lowercased()
        let ext = ChatAttachment.videoExtensions.contains(rawExt) ? rawExt : "mp4"
        let url = dir.appendingPathComponent("\(UUID().uuidString).\(ext)")
        try data.write(to: url, options: .atomic)
        return url
    }

    static func formatDuration(_ seconds: Double) -> String? {
        guard seconds.isFinite, seconds > 0 else { return nil }
        let total = max(1, Int(seconds.rounded()))
        let hours = total / 3600
        let minutes = (total % 3600) / 60
        let secs = total % 60
        if hours > 0 {
            return String(format: "%d:%02d:%02d", hours, minutes, secs)
        }
        return String(format: "%d:%02d", minutes, secs)
    }
}

/// Overlay play button and optional duration pill shared by every video thumbnail tile.
struct VideoThumbnailBadge: View {
    var durationText: String? = nil
    var compact: Bool = false

    var body: some View {
        ZStack {
            Circle()
                .fill(.black.opacity(0.56))
                .frame(width: compact ? 24 : 40, height: compact ? 24 : 40)
                .overlay {
                    Image(systemName: "play.fill")
                        .font(.system(size: compact ? 10 : 16, weight: .semibold))
                        .foregroundStyle(.white)
                        .offset(x: compact ? 1 : 1.5)
                }
                .shadow(color: .black.opacity(0.28), radius: 4, y: 1)

            if !compact, let durationText, !durationText.isEmpty {
                VStack {
                    Spacer()
                    HStack {
                        Spacer()
                        Text(durationText)
                            .font(Theme.font(10, weight: .semibold).monospacedDigit())
                            .foregroundStyle(.white)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(.black.opacity(0.64), in: Capsule())
                    }
                }
                .padding(7)
            }
        }
        .allowsHitTesting(false)
    }
}

/// Presentation payload for `ChatVideoViewer`.
struct ChatVideoPreview: Identifiable {
    let id = UUID()
    let url: URL
    let name: String
    var contentType: String? = nil
    var cleanupURL: Bool = false
    var save: (@MainActor () async throws -> Void)? = nil
    var delete: (@MainActor () async throws -> Void)? = nil
}

/// Unified video playback modal/overlay for NexBot (macOS & iOS), Finance Topics, and NexAgent.
struct ChatVideoViewer: View {
    let preview: ChatVideoPreview
    let onClose: () -> Void
    @State private var player: AVPlayer?
    @State private var playbackFailed = false
    @State private var saving = false
    @State private var savedNotice = false
    @State private var deleting = false
    @State private var errorText = ""
    #if os(iOS)
    @State private var shareURL: URL?
    #endif

    var body: some View {
        ZStack(alignment: .topTrailing) {
            Color.black.ignoresSafeArea()
            if playbackFailed {
                VStack(spacing: 12) {
                    Image(systemName: "film")
                        .font(.system(size: 36))
                        .foregroundStyle(.white.opacity(0.75))
                    Text(preview.name)
                        .font(.headline)
                        .foregroundStyle(.white)
                        .lineLimit(2)
                        .multilineTextAlignment(.center)
                    Text("当前格式暂不支持直接播放，请保存后查看")
                        .font(.footnote)
                        .foregroundStyle(.white.opacity(0.7))
                    Button { Task { await saveVideo() } } label: {
                        Label("保存视频", systemImage: "square.and.arrow.down")
                            .font(.subheadline.weight(.semibold))
                            .foregroundStyle(.black)
                            .padding(.horizontal, 16)
                            .padding(.vertical, 9)
                            .background(.white, in: Capsule())
                    }
                    .buttonStyle(.plain)
                    .disabled(saving)
                }
                .padding(24)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if let player {
                VideoPlayer(player: player)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ProgressView()
                    .tint(.white)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }

            HStack(spacing: 8) {
                Button { Task { await saveVideo() } } label: {
                    Group {
                        if saving {
                            ProgressView().tint(.white).controlSize(.small)
                        } else {
                            Image(systemName: savedNotice ? "checkmark" : "square.and.arrow.down")
                                .font(.system(size: 13, weight: .semibold))
                        }
                    }
                    .frame(width: 36, height: 36)
                    .foregroundStyle(.white)
                    .background(.black.opacity(0.62), in: Circle())
                }
                .buttonStyle(.plain)
                .disabled(saving || deleting)
                .accessibilityLabel("保存视频")
                #if os(macOS)
                .help("存储视频…")
                #endif

                if preview.delete != nil {
                    Button { Task { await removeVideo() } } label: {
                        Group {
                            if deleting {
                                ProgressView().tint(.white).controlSize(.small)
                            } else {
                                Image(systemName: "trash")
                                    .font(.system(size: 13, weight: .semibold))
                            }
                        }
                        .frame(width: 36, height: 36)
                        .foregroundStyle(.white)
                        .background(.black.opacity(0.62), in: Circle())
                    }
                    .buttonStyle(.plain)
                    .disabled(deleting)
                    .accessibilityLabel("删除视频")
                    #if os(macOS)
                    .help("删除视频")
                    #endif
                }

                Button(action: close) {
                    Image(systemName: "xmark")
                        .font(.system(size: 14, weight: .semibold))
                        .frame(width: 36, height: 36)
                        .foregroundStyle(.white)
                        .background(.black.opacity(0.62), in: Circle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("关闭视频预览")
                .keyboardShortcut(.cancelAction)
            }
            .padding(14)
        }
        .overlay(alignment: .bottom) {
            if !errorText.isEmpty {
                Text(errorText)
                    .font(.footnote)
                    .foregroundStyle(Theme.onDanger)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 8)
                    .background(Theme.danger.opacity(0.92), in: Capsule())
                    .padding(.horizontal, 16)
                    .padding(.bottom, 24)
            }
        }
        #if os(macOS)
        .frame(minWidth: 640, minHeight: 420)
        .background(ApprovalKeyShield())
        .onExitCommand(perform: close)
        #else
        .statusBarHidden()
        .sheet(isPresented: Binding(get: { shareURL != nil }, set: { if !$0 { shareURL = nil } })) {
            if let shareURL { VideoShareActivitySheet(url: shareURL) }
        }
        #endif
        .task(id: preview.id) {
            let asset = AVURLAsset(url: preview.url)
            let playable = (try? await asset.load(.isPlayable)) ?? false
            guard !Task.isCancelled else { return }
            if playable {
                let avPlayer = AVPlayer(url: preview.url)
                player = avPlayer
                avPlayer.play()
            } else {
                playbackFailed = true
            }
        }
        .onDisappear {
            player?.pause()
            player = nil
            if preview.cleanupURL {
                try? FileManager.default.removeItem(at: preview.url)
            }
        }
    }

    private func close() {
        guard !deleting else { return }
        player?.pause()
        onClose()
    }

    @MainActor
    private func saveVideo() async {
        guard !saving else { return }
        saving = true
        savedNotice = false
        errorText = ""
        defer { saving = false }
        do {
            if let customSave = preview.save {
                try await customSave()
                savedNotice = true
                return
            }
            #if os(iOS)
            if VideoMediaSave.canSaveToPhotos(url: preview.url, contentType: preview.contentType) {
                let saved = try await VideoMediaSave.saveVideoFile(at: preview.url, suggestedName: preview.name, contentType: preview.contentType)
                if saved { savedNotice = true }
            } else {
                shareURL = try VideoMediaSave.prepareShareCopy(from: preview.url, suggestedName: preview.name, contentType: preview.contentType)
            }
            #else
            let saved = try await VideoMediaSave.saveVideoFile(at: preview.url, suggestedName: preview.name, contentType: preview.contentType)
            if saved { savedNotice = true }
            #endif
        } catch {
            errorText = VideoMediaSave.errorMessage(error)
        }
    }

    @MainActor
    private func removeVideo() async {
        guard !deleting, let deleteAction = preview.delete else { return }
        deleting = true
        errorText = ""
        do {
            player?.pause()
            try await deleteAction()
            onClose()
        } catch {
            errorText = VideoMediaSave.errorMessage(error)
            deleting = false
        }
    }
}

#if os(iOS)
struct VideoShareActivitySheet: UIViewControllerRepresentable {
    let url: URL
    func makeUIViewController(context: Context) -> UIActivityViewController {
        UIActivityViewController(activityItems: [url], applicationActivities: nil)
    }
    func updateUIViewController(_ controller: UIActivityViewController, context: Context) {}
}
#endif

enum VideoMediaSave {
    static func resolvedFileName(name: String, contentType: String?) -> String {
        let cleaned = name
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: ":", with: "_")
        let baseName = cleaned.isEmpty ? "视频" : cleaned
        let existingExt = (baseName as NSString).pathExtension.lowercased()
        if ChatAttachment.videoExtensions.contains(existingExt) { return baseName }
        let preferred: String
        switch contentType?.split(separator: ";", maxSplits: 1).first.map({ String($0).trimmingCharacters(in: .whitespaces).lowercased() }) {
        case "video/quicktime": preferred = "mov"
        case "video/webm": preferred = "webm"
        default: preferred = "mp4"
        }
        let stem = existingExt.isEmpty ? baseName : (baseName as NSString).deletingPathExtension
        return "\(stem.isEmpty ? "视频" : stem).\(preferred)"
    }

    static func videoUTType(name: String, contentType: String?) -> UTType {
        if let rawMime = contentType?.split(separator: ";", maxSplits: 1).first {
            let mime = String(rawMime).trimmingCharacters(in: .whitespaces).lowercased()
            if !mime.isEmpty, let type = UTType(mimeType: mime) { return type }
        }
        let ext = (name as NSString).pathExtension.lowercased()
        if !ext.isEmpty, let type = UTType(filenameExtension: ext) { return type }
        return .mpeg4Movie
    }

    static func errorMessage(_ error: Error) -> String {
        if let core = error as? CoreError { return core.message }
        let nsError = error as NSError
        if (nsError.domain == "PHPhotosErrorDomain" && (nsError.code == 3310 || nsError.code == 3311)) ||
            (nsError.domain == "ALAssetsLibraryErrorDomain" && (nsError.code == -3311 || nsError.code == -3312)) {
            return "没有相册写入权限，请在系统设置中允许访问照片"
        }
        return error.localizedDescription
    }

    #if os(iOS)
    static func canSaveToPhotos(url: URL, contentType: String?) -> Bool {
        let mime = contentType?.split(separator: ";", maxSplits: 1).first.map { String($0).trimmingCharacters(in: .whitespaces).lowercased() }
        if mime == "video/webm" || url.pathExtension.lowercased() == "webm" { return false }
        return UIVideoAtPathIsCompatibleWithSavedPhotosAlbum(url.path)
    }

    static func prepareShareCopy(from sourceURL: URL, suggestedName: String, contentType: String?) throws -> URL {
        let fileName = resolvedFileName(name: suggestedName, contentType: contentType)
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("NexBotVideoShare", isDirectory: true)
            .appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let dest = dir.appendingPathComponent(fileName)
        try FileManager.default.copyItem(at: sourceURL, to: dest)
        return dest
    }
    #endif

    @MainActor
    @discardableResult
    static func saveVideoFile(at sourceURL: URL, suggestedName: String, contentType: String? = nil) async throws -> Bool {
        #if os(macOS)
        let panel = NSSavePanel()
        panel.nameFieldStringValue = resolvedFileName(name: suggestedName, contentType: contentType)
        panel.allowedContentTypes = [videoUTType(name: suggestedName, contentType: contentType)]
        panel.canCreateDirectories = true
        guard panel.runModal() == .OK, let destination = panel.url else { return false }
        let data = try Data(contentsOf: sourceURL, options: .mappedIfSafe)
        try data.write(to: destination, options: .atomic)
        return true
        #else
        try await Self.saveVideoToPhotoLibrary(at: sourceURL)
        return true
        #endif
    }

    #if !os(macOS)
    private nonisolated static func saveVideoToPhotoLibrary(at url: URL) async throws {
        try await PHPhotoLibrary.shared().performChanges {
            _ = PHAssetChangeRequest.creationRequestForAssetFromVideo(atFileURL: url)
        }
    }
    #endif
}
