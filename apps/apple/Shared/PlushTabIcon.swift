import ImageIO
import SwiftUI

@MainActor private enum PlushTabArtwork {
    private static var cache: [String: CGImage] = [:]

    static func image(_ name: String) -> CGImage? {
        if let cached = cache[name] { return cached }
        guard let url = Bundle.main.url(forResource: name, withExtension: "webp", subdirectory: "companions/plush"),
              let source = CGImageSourceCreateWithURL(url as CFURL, nil) else { return nil }
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceThumbnailMaxPixelSize: 128,
            kCGImageSourceShouldCacheImmediately: true,
        ]
        let decoded = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
            ?? CGImageSourceCreateImageAtIndex(source, 0, nil)
        if let decoded { cache[name] = decoded }
        return decoded
    }
}

/// Layered plush companion icon used in the top-level Bot / Agent / 我的 navigation tabs.
struct PlushTabIcon: View {
    enum Variant { case bot, agent, me }

    let variant: Variant
    var size: CGFloat = 26
    var active: Bool = true

    init(variant: Variant, size: CGFloat = 26, active: Bool = true) {
        self.variant = variant
        self.size = size
        self.active = active
    }

    init(agent: Bool, size: CGFloat = 26, active: Bool = true) {
        self.init(variant: agent ? .agent : .bot, size: size, active: active)
    }

    private var bodyName: String {
        switch variant {
        case .bot: "blue"
        case .agent: "green"
        case .me: "me"
        }
    }

    private var eyesName: String {
        variant == .agent ? "green-eyes" : "blue-eyes"
    }

    private var face: (x: CGFloat, y: CGFloat, width: CGFloat, tilt: Double) {
        switch variant {
        case .bot: (0.414, 0.542, 0.466, -9.4)
        case .agent: (0.4553, 0.5027, 0.467, 8.6)
        case .me: (0.50, 0.54, 0.455, 0)
        }
    }

    var body: some View {
        Group {
            if let bodyImage = PlushTabArtwork.image(bodyName),
               let eyesImage = PlushTabArtwork.image(eyesName) {
                ZStack {
                    Image(decorative: bodyImage, scale: 2)
                        .resizable()
                        .scaledToFit()
                        .frame(width: size, height: size)
                    Image(decorative: eyesImage, scale: 2)
                        .resizable()
                        .scaledToFit()
                        .frame(width: size * face.width)
                        .rotationEffect(.degrees(face.tilt))
                        .position(x: size * face.x, y: size * face.y)
                }
                .frame(width: size, height: size)
            } else if variant == .me {
                Image(systemName: "person.crop.circle.fill")
                    .resizable()
                    .scaledToFit()
                    .frame(width: size * 0.85, height: size * 0.85)
                    .foregroundStyle(Theme.muted)
            } else {
                BrandMark(size: size, agent: variant == .agent)
            }
        }
        .scaleEffect(active ? 1.06 : 1.0)
        .saturation(active ? 1.0 : 0.84)
        .opacity(active ? 1.0 : 0.80)
        .animation(.easeOut(duration: 0.16), value: active)
    }
}
