import ImageIO
import SwiftUI
import UniformTypeIdentifiers

/// Displays the usual still image immediately, then plays the original GIF when available.
struct ChatAnimatedImage: View {
    let still: Image
    let data: Data?
    let contentMode: ContentMode
    let maxPixels: Int

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var frame: CGImage?

    var body: some View {
        (frame.map { Image(decorative: $0, scale: 1) } ?? still)
            .resizable()
            .aspectRatio(contentMode: contentMode)
            .task(id: reduceMotion ? nil : data) {
                frame = nil
                if !reduceMotion, let data { await play(data) }
            }
    }

    @MainActor
    private func play(_ data: Data) async {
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
        ] as CFDictionary
        var pass = 0
        repeat {
            for index in 0..<count {
                guard !Task.isCancelled, let next = CGImageSourceCreateThumbnailAtIndex(source, index, options) else { return }
                frame = next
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
