import ImageIO
import SwiftUI
import NexClientKit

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

/// Shared felt companion reading an open book, used from 23pt shortcuts to bookshelf tiles.
struct FeltLibraryMark: View {
    var cover: LibraryCover = .nex
    var size: CGFloat = 23

    var companion: PlushAvatar { style.companion }
    var projectColor: Color { Color(hex: style.binding) }

    private var style: (companion: PlushAvatar, binding: UInt32, ribbon: UInt32) {
        switch cover {
        case .nex: (.blue, 0x355BC7, 0xFF8252)
        case .tech: (.iris, 0x7544B9, 0xEFA634)
        case .work: (.green, 0x167755, 0xFF9260)
        case .invest: (.green, 0x175E56, 0xD99A2A)
        case .read: (.petal, 0xB8435A, 0xD6365D)
        case .travel: (.apricot, 0xB76422, 0x289B88)
        case .me: (.apricot, 0xBC622B, 0xED6751)
        case .notes: (.slate, 0x354967, 0x6098FC)
        }
    }

    var body: some View {
        let style = style
        let large = size >= 60
        ZStack(alignment: .top) {
            Ellipse()
                .fill(
                    RadialGradient(
                        colors: [Color(hex: 0x342710).opacity(0.19), .clear],
                        center: .center,
                        startRadius: 0,
                        endRadius: size * 0.45
                    )
                )
                .frame(width: size * 0.90, height: size * 0.26)
                .offset(y: size * 0.78)
            PlushAvatarBody(avatar: style.companion, state: .idle, size: size * 0.78, animated: false)
            OpenBookLayer(
                binding: Color(hex: style.binding),
                ribbon: Color(hex: style.ribbon),
                showLines: size >= 40
            )
            .frame(width: size, height: size * 0.45)
            .shadow(
                color: Color(hex: large ? 0x2E1C11 : 0x231B13).opacity(large ? 0.11 : 0.16),
                radius: 1,
                y: large ? 2 : 1
            )
            .shadow(
                color: large ? Color(hex: 0x322309).opacity(0.08) : .clear,
                radius: large ? 4 : 0,
                y: large ? 4 : 0
            )
            .offset(y: size * 0.58)
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}

private struct OpenBookLayer: View {
    let binding: Color
    let ribbon: Color
    let showLines: Bool

    var body: some View {
        Canvas { context, canvasSize in
            let s = canvasSize.width / 100
            func pt(_ x: CGFloat, _ y: CGFloat) -> CGPoint { CGPoint(x: x * s, y: y * s) }

            var cloth = Path()
            cloth.move(to: pt(4, 13))
            cloth.addQuadCurve(to: pt(9, 9), control: pt(4, 9))
            cloth.addQuadCurve(to: pt(50, 15), control: pt(31, 8))
            cloth.addQuadCurve(to: pt(91, 9), control: pt(69, 8))
            cloth.addQuadCurve(to: pt(96, 13), control: pt(96, 9))
            cloth.addLine(to: pt(91, 35))
            cloth.addQuadCurve(to: pt(85, 39), control: pt(90, 39))
            cloth.addQuadCurve(to: pt(54, 42), control: pt(68, 37))
            cloth.addQuadCurve(to: pt(46, 42), control: pt(50, 44))
            cloth.addQuadCurve(to: pt(15, 39), control: pt(32, 37))
            cloth.addQuadCurve(to: pt(9, 35), control: pt(10, 39))
            cloth.closeSubpath()

            context.fill(cloth, with: .color(binding))
            let edgeGradient = Gradient(stops: [
                .init(color: .white.opacity(0.32), location: 0),
                .init(color: .white.opacity(0), location: 0.58),
                .init(color: Color(hex: 0x1A0E04).opacity(0.22), location: 1),
            ])
            context.fill(cloth, with: .linearGradient(edgeGradient, startPoint: pt(0, 9), endPoint: pt(0, 44)))

            var block = Path()
            block.move(to: pt(8, 9))
            block.addQuadCurve(to: pt(50, 12), control: pt(31, 5))
            block.addQuadCurve(to: pt(92, 9), control: pt(69, 5))
            block.addLine(to: pt(87, 35))
            block.addQuadCurve(to: pt(50, 39), control: pt(66, 33))
            block.addQuadCurve(to: pt(13, 35), control: pt(34, 33))
            block.closeSubpath()
            context.fill(block, with: .color(Color(hex: 0xC7B99E)))

            var pages = Path()
            pages.move(to: pt(10, 8))
            pages.addQuadCurve(to: pt(13, 4), control: pt(9, 5))
            pages.addQuadCurve(to: pt(50, 10), control: pt(34, 1))
            pages.addQuadCurve(to: pt(87, 4), control: pt(66, 1))
            pages.addQuadCurve(to: pt(90, 8), control: pt(91, 5))
            pages.addLine(to: pt(85, 31))
            pages.addQuadCurve(to: pt(81, 33), control: pt(84, 33))
            pages.addQuadCurve(to: pt(50, 37), control: pt(65, 31))
            pages.addQuadCurve(to: pt(19, 33), control: pt(35, 31))
            pages.addQuadCurve(to: pt(15, 31), control: pt(16, 33))
            pages.closeSubpath()

            let pageGradient = Gradient(stops: [
                .init(color: Color(hex: 0xECE1CF), location: 0),
                .init(color: Color(hex: 0xFFFAF0), location: 0.09),
                .init(color: Color(hex: 0xFFFDF5), location: 0.39),
                .init(color: Color(hex: 0xD8C9B3), location: 0.50),
                .init(color: Color(hex: 0xFFF8E9), location: 0.60),
                .init(color: Color(hex: 0xFFFDF6), location: 0.89),
                .init(color: Color(hex: 0xE5D8C4), location: 1),
            ])
            context.fill(pages, with: .linearGradient(pageGradient, startPoint: pt(10, 0), endPoint: pt(90, 0)))
            context.stroke(pages, with: .color(Color(hex: 0xE4D8C6)), lineWidth: max(0.5, 0.8 * s))

            if showLines {
                var lines = Path()
                lines.move(to: pt(20, 13))
                lines.addQuadCurve(to: pt(42, 16), control: pt(31, 12))
                lines.move(to: pt(21, 19))
                lines.addQuadCurve(to: pt(38, 21), control: pt(30, 18))
                lines.move(to: pt(58, 16))
                lines.addQuadCurve(to: pt(80, 13), control: pt(69, 12))
                lines.move(to: pt(59, 22))
                lines.addQuadCurve(to: pt(73, 19), control: pt(66, 19))
                context.stroke(lines, with: .color(Color(hex: 0xD6C8B3)), style: StrokeStyle(lineWidth: 2 * s, lineCap: .round))
            }

            var ribbonMark = Path()
            ribbonMark.move(to: pt(70, 4))
            ribbonMark.addLine(to: pt(78, 3))
            ribbonMark.addLine(to: pt(76, 18))
            ribbonMark.addLine(to: pt(72, 15))
            ribbonMark.addLine(to: pt(68, 19))
            ribbonMark.closeSubpath()
            context.fill(ribbonMark, with: .color(ribbon))
        }
    }
}

/// Task lists share a small felt pocket: green on the NexAgent side (任务), blue on the NexBot side (待办).
/// Reuse the cached Agent texture. No additional downloads or raster generation.
struct FeltTaskMark: View {
    enum Tone { case agent, bot }

    let size: CGFloat
    var tone: Tone = .agent

    var body: some View {
        let agent = tone == .agent
        let pocket = RoundedRectangle(cornerRadius: size * 0.19, style: .continuous)
        let paper = RoundedRectangle(cornerRadius: size * 0.10, style: .continuous)
        ZStack(alignment: .bottom) {
            pocket.fill(Color(hex: agent ? 0x08725E : 0x173FAE)).frame(height: size * 0.77)
            paper.fill(Color(hex: agent ? 0xBCDFD3 : 0xC3D2FA))
                .frame(width: size * 0.73, height: size * 0.71)
                .rotationEffect(.degrees(10))
                .offset(x: size * 0.03, y: -size * 0.18)
            paper.fill(Color(hex: 0xFFFCF1))
                .overlay(paper.strokeBorder(.black.opacity(0.10), lineWidth: 0.6))
                .overlay(alignment: .topLeading) {
                    Capsule().fill(Color(hex: agent ? 0xAAC9BB : 0xAFC0EC))
                        .frame(width: size * 0.40, height: size * 0.055)
                        .padding(size * 0.11)
                }
                .frame(width: size * 0.73, height: size * 0.71)
                .rotationEffect(.degrees(-8))
                .offset(x: -size * 0.045, y: -size * 0.23)
            pocket.fill(Color(hex: agent ? 0x079978 : 0x2457DC))
                .overlay {
                    if let fur = PlushTabArtwork.image(agent ? "green" : "blue") {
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
