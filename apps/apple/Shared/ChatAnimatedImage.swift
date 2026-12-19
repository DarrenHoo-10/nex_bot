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
                await ChatFrameDecoder().play(playback.data, maxPixels: playback.maxPixels) { next in
                    guard !Task.isCancelled else { return }
                    frame = next
                }
            }
            .onDisappear { frame = nil }
    }
}

/// ImageIO and the frame clock stay on this actor. Awaiting each swap bounds playback
/// to the displayed frame and one decoding frame, even if the main actor is busy.
private actor ChatFrameDecoder {
    func play(_ data: Data, maxPixels: Int, display: @MainActor @Sendable (CGImage) -> Void) async {
        guard !Task.isCancelled else { return }
        guard let source = CGImageSourceCreateWithData(data as CFData, [kCGImageSourceShouldCache: false] as CFDictionary) else { return }
        let count = CGImageSourceGetCount(source)
        guard count > 1 else { return }
        let keys: (dictionary: CFString, loop: CFString, unclamped: CFString, delay: CFString)
        guard let format = CGImageSourceGetType(source) as String? else { return }
        switch format {
        case UTType.gif.identifier:
            keys = (kCGImagePropertyGIFDictionary, kCGImagePropertyGIFLoopCount, kCGImagePropertyGIFUnclampedDelayTime, kCGImagePropertyGIFDelayTime)
        case UTType.webP.identifier:
            keys = (kCGImagePropertyWebPDictionary, kCGImagePropertyWebPLoopCount, kCGImagePropertyWebPUnclampedDelayTime, kCGImagePropertyWebPDelayTime)
        case UTType.png.identifier:
            keys = (kCGImagePropertyPNGDictionary, kCGImagePropertyAPNGLoopCount, kCGImagePropertyAPNGUnclampedDelayTime, kCGImagePropertyAPNGDelayTime)
        default: return
        }
        let properties = CGImageSourceCopyProperties(source, nil) as? [CFString: Any]
        let metadata = properties?[keys.dictionary] as? [CFString: Any]
        let loops = metadata?[keys.loop] as? Int
        // GIF counts repeats after the first pass. WebP and APNG count total passes.
        let passes = (loops ?? 0) + (format == UTType.gif.identifier ? 1 : 0)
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
                let metadata = properties?[keys.dictionary] as? [CFString: Any]
                let raw = (metadata?[keys.unclamped] as? Double) ?? (metadata?[keys.delay] as? Double) ?? 0.1
                let delay = raw.isFinite && raw >= 0.02 ? min(raw, 60) : 0.1
                do { try await Task.sleep(for: .seconds(delay)) } catch { return }
            }
            pass += 1
        } while loops == 0 || pass < passes
    }
}
