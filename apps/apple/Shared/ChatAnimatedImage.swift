import ImageIO
import SwiftUI
import UniformTypeIdentifiers

/// The size a chat picture shows at: the whole picture, scaled into 240×160 (web `.message-image.is-fitted`).
func chatImageSize(_ size: CGSize, in bounds: CGSize = CGSize(width: 240, height: 160)) -> CGSize {
    guard size.width > 0, size.height > 0 else { return bounds }
    let scale = min(bounds.width / size.width, bounds.height / size.height)
    return CGSize(width: size.width * scale, height: size.height * scale)
}

/// Displays the usual still image immediately, then plays the original GIF when available.
struct ChatAnimatedImage: View {
    let still: Image
    let data: Data?
    let contentMode: ContentMode
    let maxPixels: Int

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.scenePhase) private var scenePhase
    @State private var frame: CGImage?

    private struct Playback: Equatable {
        let data: Data
        let maxPixels: Int
    }

    var body: some View {
        let playback = scenePhase == .active && !reduceMotion
            ? data.map { Playback(data: $0, maxPixels: maxPixels) } : nil
        return (frame.map { Image(decorative: $0, scale: 1) } ?? still)
            .resizable()
            .aspectRatio(contentMode: contentMode)
            // SwiftUI cancels this task on disappearance or when the source/scene changes.
            .task(id: playback) {
                guard !Task.isCancelled else { return }
                frame = nil
                guard let playback else { return }
                await ChatGIFDecoder().play(playback.data, maxPixels: playback.maxPixels) { next in
                    guard !Task.isCancelled else { return }
                    frame = next
                }
            }
            .onDisappear { frame = nil }
    }
}

/// ImageIO and the frame clock stay on this actor. Awaiting each swap bounds playback
/// to the displayed frame and one decoding frame, even if the main actor is busy.
private actor ChatGIFDecoder {
    func play(_ data: Data, maxPixels: Int, display: @MainActor @Sendable (CGImage) -> Void) async {
        guard !Task.isCancelled else { return }
        guard data.starts(with: [0x47, 0x49, 0x46]),
              let source = CGImageSourceCreateWithData(data as CFData, [kCGImageSourceShouldCache: false] as CFDictionary),
              CGImageSourceGetType(source) as String? == UTType.gif.identifier else { return }
        let count = CGImageSourceGetCount(source)
        guard count > 1 else { return }
        let properties = CGImageSourceCopyProperties(source, nil) as? [CFString: Any]
        let metadata = properties?[kCGImagePropertyGIFDictionary] as? [CFString: Any]
        let loops = metadata?[kCGImagePropertyGIFLoopCount] as? Int
        let options = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceThumbnailMaxPixelSize: maxPixels,
            kCGImageSourceShouldCacheImmediately: true,
        ] as CFDictionary
        var pass = 0
        repeat {
            for index in 0..<count {
                guard !Task.isCancelled, let next = CGImageSourceCreateThumbnailAtIndex(source, index, options),
                      !Task.isCancelled else { return }
                await display(next)
                let properties = CGImageSourceCopyPropertiesAtIndex(source, index, nil) as? [CFString: Any]
                let metadata = properties?[kCGImagePropertyGIFDictionary] as? [CFString: Any]
                let raw = (metadata?[kCGImagePropertyGIFUnclampedDelayTime] as? Double)
                    ?? (metadata?[kCGImagePropertyGIFDelayTime] as? Double) ?? 0.1
                let delay = raw.isFinite && raw >= 0.02 ? min(raw, 60) : 0.1
                do { try await Task.sleep(for: .seconds(delay)) } catch { return }
            }
            pass += 1
        } while loops == 0 || pass <= (loops ?? 0)
    }
}
