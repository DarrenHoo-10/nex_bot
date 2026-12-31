import ImageIO
import SwiftUI
import NexClientKit

extension PlushAvatar {
    /// Eye layer coordinates in the square portrait, before body transforms.
    var face: (x: CGFloat, y: CGFloat, width: CGFloat, tilt: Double) {
        switch self {
        case .blue: (0.414, 0.542, 0.42, -9.4)
        case .green: (0.4553, 0.5027, 0.421, 8.6)
        case .apricot: (0.53, 0.55, 0.41, -5.7)
        case .iris: (0.46, 0.56, 0.41, 4.9)
        case .petal: (0.52, 0.62, 0.38, 6.6)
        case .slate: (0.54, 0.56, 0.41, -2)
        case .gold: (0.524, 0.509, 0.394, -6.5)
        case .lagoon: (0.377, 0.584, 0.385, 5)
        case .berry: (0.521, 0.458, 0.41, -4.1)
        }
    }

    var eyesAssetName: String {
        self == .green ? "green-eyes" : "blue-eyes"
    }

    /// Signature theme colour aligned with `shared/plush-art.ts` (`tint`).
    var tintColor: Color {
        switch self {
        case .blue: Color(hex: 0x4579FF)
        case .green: Color(hex: 0x23C590)
        case .apricot: Color(hex: 0xFFA40E)
        case .iris: Color(hex: 0x9655EB)
        case .petal: Color(hex: 0xFF7186)
        case .slate: Color(hex: 0x52698C)
        case .gold: Color(hex: 0xFFBD16)
        case .lagoon: Color(hex: 0x00BAD6)
        case .berry: Color(hex: 0xDC1955)
        }
    }
}

/// Bundled assistant layers and account presets, decoded once per size tier.
@MainActor enum PlushArtwork {
    private static var images: [String: CGImage] = [:]

    static func image(_ name: String, small: Bool) -> CGImage? {
        let key = small ? name + "-small" : name
        if let cached = images[key] { return cached }
        let image = decode(name, small: small)
        images[key] = image
        return image
    }

    #if os(iOS)
    /// Decodes in the background what the first screen is about to draw; together these cost several frames there.
    static func preload(_ names: [String], small: Bool) {
        Task.detached(priority: .userInitiated) {
            for name in names {
                guard let image = decode(name, small: small) else { continue }
                await MainActor.run {
                    let key = small ? name + "-small" : name
                    if images[key] == nil { images[key] = image }
                }
            }
        }
    }
    #endif

    nonisolated private static func decode(_ name: String, small: Bool) -> CGImage? {
        #if os(iOS)
        let folder = name.hasPrefix("home-") ? nil : "companions/plush"
        #else
        let folder = "companions/plush"
        #endif
        guard let url = Bundle.main.url(forResource: name, withExtension: "webp", subdirectory: folder),
              let source = CGImageSourceCreateWithURL(url as CFURL, nil) else { return nil }
        // Motion sheets pack eight cels across, so the thumbnail limit applies to the entire row.
        let maxPixels = name.hasPrefix("motion-") ? (small ? 768 : 1536) : (small ? 144 : 512)
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceThumbnailMaxPixelSize: maxPixels,
            kCGImageSourceShouldCacheImmediately: true,
        ]
        return CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
            ?? CGImageSourceCreateImageAtIndex(source, 0, nil)
    }
}

struct PlushMotion: Equatable {
    var rotation = 0.0, lift = 0.0, stretch = 1.0, gazeX = 0.0, gazeY = 0.0, blink = 1.0, press = 0.0

    static let blinkPeriod = 4.8, blinkCenter = 2.3, blinkRadius = 0.11
    static let idlePeriod = 4.6, thinkingPeriod = 3.7, workingPeriod = 1.5, approvalPeriod = 3.8
    static let launchPeriod = 2.8

    /// Eyes lead the turn. A short blink bridges the two glances.
    static func launch(elapsed: Double) -> Self {
        let t = max(0, elapsed).truncatingRemainder(dividingBy: launchPeriod) / launchPeriod
        func ease(_ start: Double, _ end: Double) -> Double {
            let u = min(1, max(0, (t - start) / (end - start)))
            return u * u * (3 - 2 * u)
        }
        let right = ease(0, 0.13) - ease(0.26, 0.42)
        let left = ease(0.31, 0.45) - ease(0.58, 0.74)
        let tilt = ease(0, 0.21) - ease(0.27, 0.53)
        let turn = ease(0.31, 0.54) - ease(0.59, 0.84)
        let blink = ease(0.29, 0.32) - ease(0.32, 0.36)
        return .init(rotation: 10 * tilt - 8 * turn, lift: 0.035 * tilt + 0.015 * turn,
                     gazeX: 0.24 * right - 0.13 * left, gazeY: -0.24 * right - 0.05 * left,
                     blink: 1 - 0.9 * blink)
    }

    static func sample(state: CompanionState, elapsed: Double, small: Bool) -> Self {
        let t = max(0, elapsed)
        func pulse(_ x: Double, center: Double, width: Double) -> Double {
            let u = max(0, 1 - abs(x - center) / width)
            return u * u * (3 - 2 * u)
        }
        let blink = 1 - 0.91 * pulse(t.truncatingRemainder(dividingBy: blinkPeriod), center: blinkCenter, width: blinkRadius)
        switch state {
        case .idle:
            return .init(stretch: small ? 1 : 1 + 0.015 * sin(t * 2 * .pi / idlePeriod), blink: blink)
        case .thinking:
            let turn = -cos(t * 2 * .pi / thinkingPeriod)
            return .init(rotation: small ? 4 : 1 + 4 * turn, gazeX: 0.12 * turn, gazeY: -0.17, blink: blink)
        case .working:
            let phase = t.truncatingRemainder(dividingBy: workingPeriod) / workingPeriod
            let first = pulse(phase, center: 0.17, width: 0.17)
            let second = pulse(phase, center: 0.62, width: 0.19)
            let press = first + second
            return .init(rotation: -2.4 * first + 1.7 * second, stretch: 1 - (small ? 0.04 : 0.07) * press,
                         gazeY: 0.12, blink: blink, press: press)
        case .approval:
            return .init(rotation: small ? -7 : -8 + 1.5 * cos(t * 2 * .pi / approvalPeriod), blink: blink)
        case .done:
            guard t < 0.92 else { return .init() }
            let phase = t / 0.92
            let jump = pulse(phase, center: 0.42, width: 0.24)
            let press = pulse(phase, center: 0.14, width: 0.12) + pulse(phase, center: 0.66, width: 0.12)
            return .init(rotation: (small ? -4 : -8) * jump, lift: (small ? 0.08 : 0.21) * jump,
                         stretch: 1 - (small ? 0.06 : 0.12) * press, blink: 1 - 0.81 * jump, press: press)
        case .failed:
            return .init(rotation: -6 * sin(6 * .pi * t) * max(0, 1 - t / 0.63), gazeY: 0.15, blink: 0.64)
        case .paused: return .init(stretch: 0.97, blink: 0.54)
        case .offline: return .init(stretch: 0.91, blink: 0.105)
        }
    }
}

struct PlushAvatarBody: View {
    let avatar: PlushAvatar, state: CompanionState, size: CGFloat, animated: Bool
    var onKey = false
    var launchMotion = false
    #if os(iOS)
    var authMood: PlushMotion.AuthMood?
    #endif
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.scenePhase) private var scenePhase
    @State private var started = Date()
    @State private var playing = false
    @State private var hover = CGSize.zero

    private var small: Bool { size <= 48 }
    private var moving: Bool { animated && !reduceMotion && scenePhase == .active }

    var body: some View {
        Group {
            if moving && playing {
                animatedArtwork
            } else {
                artwork(.sample(state: state, elapsed: state == .done ? 1 : 0, small: small))
            }
        }
        .frame(width: size, height: size)
        .task(id: state) {
            started = Date()
            playing = state != .paused && state != .offline
            if state == .done || state == .failed {
                do {
                    try await Task.sleep(for: .milliseconds(state == .done ? 920 : 630))
                    playing = false
                } catch { /* A new state replaced the one-shot motion. */ }
            }
        }
        .onContinuousHover { phase in
            guard onKey else { return }
            switch phase {
            case .active(let point):
                let dx = point.x - size / 2, dy = point.y - size / 2
                let distance = max(size * 0.35, hypot(dx, dy))
                hover = CGSize(width: 0.12 * dx / distance, height: 0.14 * dy / distance)
            case .ended: hover = .zero
            }
        }
    }

    @ViewBuilder private var animatedArtwork: some View {
        #if os(macOS)
        if !onKey, !launchMotion, let loop = MacPlushLoop(avatar: avatar, state: state, size: size) {
            loop.allowsHitTesting(false)
        } else {
            timelineArtwork
        }
        #else
        if !onKey, authMood == nil, let loop = PhonePlushLoop(avatar: avatar, motion: launchMotion ? .launch : .state(state), size: size) {
            loop.allowsHitTesting(false)
        } else {
            timelineArtwork
        }
        #endif
    }

    private var timelineArtwork: some View {
        TimelineView(.animation(minimumInterval: 1.0 / 30)) { context in
            let elapsed = context.date.timeIntervalSince(started)
            #if os(iOS)
            if let authMood {
                artwork(.auth(authMood, avatar: avatar, state: state, elapsed: elapsed))
            } else {
                artwork(launchMotion ? .launch(elapsed: elapsed) : .sample(state: state, elapsed: elapsed, small: small))
            }
            #else
            artwork(launchMotion ? .launch(elapsed: elapsed) : .sample(state: state, elapsed: elapsed, small: small))
            #endif
        }
    }

    private func artwork(_ pose: PlushMotion) -> some View {
        let width = onKey ? size * 0.70 : size
        let face = avatar.face
        let eyes = face.width * width * (size <= 36 ? 1.11 : 1)
        let pointer = moving && state == .idle ? hover : .zero
        let press = onKey ? CGFloat(pose.press) * size * 0.015 : 0
        let gazeX = width * (face.x - 0.5) + eyes * (CGFloat(pose.gazeX) + pointer.width)
        let gazeY = width * (face.y - 0.5) + eyes * 0.61 * (CGFloat(pose.gazeY) + pointer.height)
        return ZStack {
            if onKey, let key = PlushArtwork.image("enter-light", small: false) {
                Image(decorative: key, scale: 1).resizable().scaledToFit().frame(width: size * 0.92)
                    .overlay {
                        Ellipse().fill(.black.opacity(0.35)).blur(radius: size * 0.028)
                            .frame(width: size * 0.47, height: size * 0.10)
                            .rotationEffect(.degrees(-8)).offset(y: -size * 0.035)
                    }
                    .scaleEffect(x: 1, y: 1 - 0.04 * CGFloat(pose.press), anchor: .bottom)
                    .offset(y: size * 0.23 + press)
            }
            ZStack {
                if let coat = PlushArtwork.image(avatar.rawValue, small: small),
                   let mask = PlushArtwork.image(avatar.eyesAssetName, small: small) {
                    Image(decorative: coat, scale: 1).resizable().scaledToFit()
                    Image(decorative: mask, scale: 1).resizable().scaledToFit().frame(width: eyes)
                        .scaleEffect(x: 1, y: CGFloat(pose.blink))
                        .rotationEffect(.degrees(face.tilt))
                        .offset(x: gazeX, y: gazeY)
                } else {
                    Image("NexBotMark").resizable().scaledToFit()
                }
            }
            .frame(width: width, height: width)
            .scaleEffect(x: 1 + (1 - pose.stretch) * 0.5, y: pose.stretch, anchor: .bottom)
            .rotationEffect(.degrees(pose.rotation), anchor: launchMotion ? .center : .bottom)
            .offset(y: (onKey ? -size * 0.07 : 0) - CGFloat(pose.lift) * width + press)
            .saturation(state == .offline ? 0.18 : 1)
            .opacity(state == .offline ? 0.76 : 1)
        }
    }
}

/// Keep the same mascot on screen while the first workspace snapshot loads.
/// The workspace mounts behind it so its startup tasks can proceed immediately.
struct LaunchSurface<Content: View>: View {
    let model: AppModel
    @ViewBuilder let content: () -> Content

    private var starting: Bool {
        switch model.phase {
        case .launching, .resuming: return true
        case .loggedOut: return false
        case .connected:
            if model.needsNickname { return false }
            if model.isResolvingNicknameStatus { return model.nicknameStatusError == nil }
            guard let workspace = model.workspace else { return true }
            #if os(iOS)
            // The saved list is on disk; the first snapshot refreshes it in place.
            if !workspace.bots.isEmpty { return false }
            #endif
            return workspace.connection == .connecting && workspace.state == nil && workspace.notice == nil
        }
    }

    var body: some View {
        #if os(iOS)
        AuthStageView(model: model, starting: starting, content: content)
        #else
        let showMascot = starting
        ZStack {
            content().allowsHitTesting(!showMascot).accessibilityHidden(showMascot)
            if showMascot {
                PlushAvatarBody(avatar: .blue, state: .idle, size: 64, animated: true, launchMotion: true)
                    .accessibilityElement(children: .ignore)
                    .accessibilityLabel("NexBot 正在启动")
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(Theme.canvas)
                    .ignoresSafeArea()
            }
        }
        #endif
    }
}
