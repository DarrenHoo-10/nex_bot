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
    private var activation: CGFloat?
    private var gaze: CGSize = .zero
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    init(variant: Variant, size: CGFloat = 26, active: Bool = true) {
        self.variant = variant
        self.size = size
        self.active = active
    }

    init(agent: Bool, size: CGFloat = 26, active: Bool = true) {
        self.init(variant: agent ? .agent : .bot, size: size, active: active)
    }

    #if os(macOS)
    /// The sidebar drives both layers from the same position as its sliding thumb.
    init(agent: Bool, size: CGFloat, activation: CGFloat, gaze: CGSize) {
        self.init(agent: agent, size: size)
        self.activation = activation
        self.gaze = gaze
    }
    #endif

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
        let strength = activation ?? (active ? 1 : 0)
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
                        .position(x: size * face.x + gaze.width, y: size * face.y + gaze.height)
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
        .scaleEffect(1 + 0.06 * strength)
        .saturation(0.84 + 0.16 * strength)
        .opacity(0.80 + 0.20 * strength)
        .animation(reduceMotion ? nil : .easeOut(duration: 0.16), value: active)
    }
}

#if os(iOS)
/// The task shortcut and the board title share a small felt pocket.
/// Reuse the cached Agent texture. No additional downloads or raster generation.
struct FeltTaskMark: View {
    let size: CGFloat

    var body: some View {
        let pocket = RoundedRectangle(cornerRadius: size * 0.19, style: .continuous)
        let paper = RoundedRectangle(cornerRadius: size * 0.10, style: .continuous)
        ZStack(alignment: .bottom) {
            pocket.fill(Color(hex: 0x08725E)).frame(height: size * 0.77)
            paper.fill(Color(hex: 0xBCDFD3))
                .frame(width: size * 0.73, height: size * 0.71)
                .rotationEffect(.degrees(10))
                .offset(x: size * 0.03, y: -size * 0.18)
            paper.fill(Color(hex: 0xFFFCF1))
                .overlay(paper.strokeBorder(.black.opacity(0.10), lineWidth: 0.6))
                .overlay(alignment: .topLeading) {
                    Capsule().fill(Color(hex: 0xAAC9BB))
                        .frame(width: size * 0.40, height: size * 0.055)
                        .padding(size * 0.11)
                }
                .frame(width: size * 0.73, height: size * 0.71)
                .rotationEffect(.degrees(-8))
                .offset(x: -size * 0.045, y: -size * 0.23)
            pocket.fill(Color(hex: 0x079978))
                .overlay {
                    if let fur = PlushTabArtwork.image("green") {
                        Image(decorative: fur, scale: 2)
                            .resizable().scaledToFill().scaleEffect(1.34)
                    }
                }
                .clipShape(pocket)
                .overlay(pocket.strokeBorder(.white.opacity(0.24), lineWidth: 0.7))
                .overlay {
                    Image(systemName: "checkmark")
                        .font(.system(size: size * 0.39, weight: .heavy, design: .rounded))
                        .foregroundStyle(.white)
                        .shadow(color: .black.opacity(0.22), radius: 0.7, y: 0.8)
                }
                .frame(height: size * 0.63)
                .shadow(color: .black.opacity(0.12), radius: 1, y: -0.6)
        }
        .frame(width: size, height: size)
        .shadow(color: .black.opacity(0.12), radius: 1.4, y: 1.2)
        .accessibilityHidden(true)
    }
}
#endif
