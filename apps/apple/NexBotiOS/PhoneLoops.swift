import NexClientKit
import QuartzCore
import SwiftUI
import UIKit

// Repeating motion for the phone. A `TimelineView`, or a frame index in `@State`, re-evaluates SwiftUI on the main
// thread for every frame, so one moving portrait competes with scrolling and typing for as long as it is on screen.
// These views hand the whole loop to Core Animation once; the render server plays it without waking the app.
// `MacPlushLoop` is the Mac counterpart.

/// Hosts layers whose loops run in the render server. Loops exist only while the view is in a window, so a covered
/// page, a hidden tab and a recycled row cost nothing.
class PhoneLoopView: UIView {
    override init(frame: CGRect) {
        super.init(frame: frame)
        isUserInteractionEnabled = false
        isAccessibilityElement = false
    }

    required init?(coder: NSCoder) { nil }

    /// Adds the loops of the current content. Called when content changes and on entering a window.
    func startLoops() {}

    func stopLoops() {
        func stop(_ layer: CALayer) {
            layer.removeAllAnimations()
            layer.sublayers?.forEach(stop)
        }
        // The backing layer's own animations belong to SwiftUI.
        layer.sublayers?.forEach(stop)
    }

    final func restartLoops() {
        stopLoops()
        if window != nil { startLoops() }
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        restartLoops()
    }
}

@MainActor enum PhoneLoop {
    /// Samples one period of `value` (seconds in). The last sample sits just before the period ends, so a step that is
    /// equal by symmetry (a six-petal mark turning 60°) starts over without spinning back.
    static func keyframes(_ keyPath: String, period: Double, elapsed: Double = 0, times: [Double]? = nil,
                          frames: Int = 48, value: (Double) -> Any) -> CAKeyframeAnimation {
        let times = times ?? (0...frames).map { period * Double($0) / Double(frames) }
        let animation = CAKeyframeAnimation(keyPath: keyPath)
        animation.duration = period
        animation.keyTimes = times.map { NSNumber(value: $0 / period) }
        animation.values = times.map { value(min($0, period * (1 - 1e-6))) }
        animation.timeOffset = max(0, elapsed).truncatingRemainder(dividingBy: period)
        return repeating(animation)
    }

    static func repeating<Animation: CAAnimation>(_ animation: Animation, fps: Float = 30) -> Animation {
        animation.repeatCount = .infinity
        // Survive a trip to the background; `PhoneLoopView` removes loops that leave the window.
        animation.isRemovedOnCompletion = false
        animation.preferredFrameRateRange = CAFrameRateRange(minimum: min(20, fps), maximum: 60, preferred: fps)
        return animation
    }

    static func withoutActions(_ change: () -> Void) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        change()
        CATransaction.commit()
    }

    /// SwiftUI's `RadialGradient(colors: [color, .clear], endRadius:)` inside a circle.
    static func glow(_ color: UIColor, diameter: CGFloat, radius: CGFloat) -> CAGradientLayer {
        let glow = CAGradientLayer()
        glow.type = .radial
        glow.bounds = CGRect(x: 0, y: 0, width: diameter, height: diameter)
        glow.cornerRadius = diameter / 2
        glow.masksToBounds = true
        glow.colors = [color.cgColor, color.withAlphaComponent(0).cgColor]
        glow.startPoint = CGPoint(x: 0.5, y: 0.5)
        glow.endPoint = CGPoint(x: 0.5 + radius / diameter, y: 0.5 + radius / diameter)
        return glow
    }
}

// MARK: - Plush companions

/// The repeating plush motions of `PlushAvatarBody` and the composer companions.
struct PhonePlushLoop: UIViewRepresentable {
    enum Motion: Equatable {
        case state(CompanionState)
        case launch
        /// A composer companion. `epoch` keeps its place in the loop when the short hop after a tap ends.
        case perched(PlushCompanionSlot, running: Bool, epoch: TimeInterval)
    }

    struct Content: Equatable {
        let avatar: PlushAvatar
        let motion: Motion
        let size: CGFloat
        /// Breathes with a soft glow of this colour behind the portrait, as the thinking indicator does.
        let aura: Color?
    }

    let content: Content
    private let coat: CGImage
    private let eyes: CGImage

    /// Nil for one-shot and still states, which SwiftUI keeps drawing.
    init?(avatar: PlushAvatar, motion: Motion, size: CGFloat, aura: Color? = nil) {
        if case .state(let state) = motion, Self.period(of: state) == nil { return nil }
        guard let coat = PlushArtwork.image(avatar.rawValue, small: size <= 48),
              let eyes = PlushArtwork.image(avatar.eyesAssetName, small: size <= 48) else { return nil }
        content = Content(avatar: avatar, motion: motion, size: size, aura: aura)
        self.coat = coat
        self.eyes = eyes
    }

    static func period(of state: CompanionState) -> Double? {
        switch state {
        case .idle: PlushMotion.idlePeriod
        case .thinking: PlushMotion.thinkingPeriod
        case .working: PlushMotion.workingPeriod
        case .approval: PlushMotion.approvalPeriod
        case .done, .failed, .paused, .offline: nil
        }
    }

    func makeUIView(context: Context) -> Portrait { Portrait(frame: .zero) }

    func updateUIView(_ view: Portrait, context: Context) {
        view.configure(content, coat: coat, eyes: eyes)
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: Portrait, context: Context) -> CGSize? {
        CGSize(width: content.size, height: content.size)
    }

    final class Portrait: PhoneLoopView {
        /// One moment of the body, in points.
        private struct Pose: Equatable {
            var rotation = 0.0, lift = 0.0, scaleX = 1.0, scaleY = 1.0, gaze = CGPoint.zero, blink = 1.0

            var transform: CATransform3D {
                let moved = CATransform3DMakeTranslation(0, -lift, 0)
                return CATransform3DScale(CATransform3DRotate(moved, rotation * .pi / 180, 0, 0, 1), scaleX, scaleY, 1)
            }
        }

        private static let blinkTimes: [Double] = {
            let center = PlushMotion.blinkCenter, radius = PlushMotion.blinkRadius
            return [0, center - radius, center - radius / 2, center, center + radius / 2, center + radius, PlushMotion.blinkPeriod]
        }()

        private let breath = CALayer()
        private let coat = CALayer()
        private let eyes = CALayer()
        private var glow: CAGradientLayer?
        private(set) var content: Content?

        override init(frame: CGRect) {
            super.init(frame: frame)
            layer.addSublayer(breath)
            breath.addSublayer(coat)
            coat.addSublayer(eyes)
            coat.contentsGravity = .resizeAspect
            eyes.contentsGravity = .resizeAspect
        }

        required init?(coder: NSCoder) { nil }

        private func eyeWidth(_ content: Content) -> CGFloat {
            content.avatar.face.width * content.size * (content.size <= 36 ? 1.11 : 1)
        }

        private func pose(_ content: Content, at time: Double) -> Pose {
            let width = eyeWidth(content)
            func resolve(_ motion: PlushMotion) -> Pose {
                Pose(rotation: motion.rotation, lift: motion.lift * content.size,
                     scaleX: 1 + (1 - motion.stretch) * 0.5, scaleY: motion.stretch,
                     gaze: CGPoint(x: width * motion.gazeX, y: width * 0.61 * motion.gazeY), blink: motion.blink)
            }
            switch content.motion {
            case .state(let state): return resolve(.sample(state: state, elapsed: time, small: content.size <= 48))
            case .launch: return resolve(.launch(elapsed: time))
            case .perched(let slot, let running, _):
                let pose = PlushCompanionPose.sample(slot: slot, now: time, running: running, burstStart: nil)
                return Pose(rotation: pose.rotation, lift: pose.lift, scaleX: pose.scaleX, scaleY: pose.scaleY)
            }
        }

        func configure(_ next: Content, coat coatImage: CGImage, eyes eyeImage: CGImage) {
            guard next != content else { return }
            content = next
            let size = next.size, width = eyeWidth(next), face = next.avatar.face
            let rest = pose(next, at: 0)
            PhoneLoop.withoutActions {
                let box = CGRect(x: 0, y: 0, width: size, height: size)
                breath.bounds = box
                breath.position = CGPoint(x: size / 2, y: size / 2)
                coat.contents = coatImage
                coat.bounds = box
                // The body stands on its base; only the launch turn pivots around the middle.
                coat.anchorPoint = CGPoint(x: 0.5, y: next.motion == .launch ? 0.5 : 1)
                coat.position = CGPoint(x: size / 2, y: size * coat.anchorPoint.y)
                coat.transform = rest.transform
                eyes.contents = eyeImage
                eyes.bounds = CGRect(x: 0, y: 0, width: width, height: width)
                eyes.position = CGPoint(x: face.x * size + rest.gaze.x, y: face.y * size + rest.gaze.y)
                eyes.transform = CATransform3DMakeRotation(face.tilt * .pi / 180, 0, 0, 1)

                glow?.removeFromSuperlayer()
                glow = next.aura.map { PhoneLoop.glow(UIColor($0), diameter: size + 8, radius: size * 0.68) }
                if let glow {
                    glow.position = breath.position
                    glow.opacity = 0.10
                    layer.insertSublayer(glow, at: 0)
                }
            }
            restartLoops()
        }

        override func startLoops() {
            guard let content else { return }
            let bodyPeriod: Double, bodyElapsed: Double, blinkElapsed: Double
            switch content.motion {
            case .state(let state): (bodyPeriod, bodyElapsed, blinkElapsed) = (PhonePlushLoop.period(of: state) ?? 1, 0, 0)
            case .launch: (bodyPeriod, bodyElapsed, blinkElapsed) = (PlushMotion.launchPeriod, 0, 0)
            case .perched(let slot, let running, let epoch):
                let elapsed = max(0, Date().timeIntervalSinceReferenceDate - epoch)
                bodyPeriod = running ? PlushCompanionPose.hopPeriod : PlushCompanionPose.idlePeriod
                (bodyElapsed, blinkElapsed) = (elapsed, elapsed + slot.blinkPhase)
            }

            let tilt = CATransform3DMakeRotation(content.avatar.face.tilt * .pi / 180, 0, 0, 1)
            if content.motion == .launch {
                eyes.add(PhoneLoop.keyframes("transform", period: bodyPeriod, frames: 84) { [self] time in
                    NSValue(caTransform3D: CATransform3DScale(tilt, 1, pose(content, at: time).blink, 1))
                }, forKey: "blink")
            } else {
                // The blink has its own clock, independent of the body loop.
                eyes.add(PhoneLoop.keyframes("transform", period: PlushMotion.blinkPeriod, elapsed: blinkElapsed, times: Self.blinkTimes) { time in
                    let blink = PlushMotion.sample(state: .idle, elapsed: time, small: true).blink
                    return NSValue(caTransform3D: CATransform3DScale(tilt, 1, blink, 1))
                }, forKey: "blink")
            }

            let frames = content.motion == .launch ? 84 : 48
            let poses = (0..<frames).map { pose(content, at: bodyPeriod * Double($0) / Double(frames)) }
            // Small idle and waiting portraits only blink.
            if poses.contains(where: { !CATransform3DEqualToTransform($0.transform, poses[0].transform) }) {
                coat.add(PhoneLoop.keyframes("transform", period: bodyPeriod, elapsed: bodyElapsed, frames: frames) { [self] time in
                    NSValue(caTransform3D: pose(content, at: time).transform)
                }, forKey: "body")
            }
            if poses.contains(where: { $0.gaze != poses[0].gaze }) {
                let face = content.avatar.face
                eyes.add(PhoneLoop.keyframes("position", period: bodyPeriod, elapsed: bodyElapsed, frames: frames) { [self] time in
                    let gaze = pose(content, at: time).gaze
                    return NSValue(cgPoint: CGPoint(x: face.x * content.size + gaze.x, y: face.y * content.size + gaze.y))
                }, forKey: "gaze")
            }

            guard let glow else { return }
            func breathe(_ keyPath: String, from: Any, to: Any) -> CABasicAnimation {
                let animation = CABasicAnimation(keyPath: keyPath)
                animation.fromValue = from
                animation.toValue = to
                animation.duration = 1.3
                animation.autoreverses = true
                animation.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
                return PhoneLoop.repeating(animation)
            }
            func risen(_ scale: CGFloat, _ y: CGFloat) -> NSValue {
                NSValue(caTransform3D: CATransform3DScale(CATransform3DMakeTranslation(0, y, 0), scale, scale, 1))
            }
            breath.add(breathe("transform", from: risen(0.96, 0.8), to: risen(1.03, -1.6)), forKey: "breath")
            glow.add(breathe("transform.scale", from: 0.78, to: 1.22), forKey: "scale")
            glow.add(breathe("opacity", from: 0.10, to: 0.28), forKey: "opacity")
        }
    }
}

// MARK: - Account portrait

/// Plays the 48-cel account portrait (8 × 6 sheet, 50 ms a cel, then a 4 s rest) by moving `contentsRect`.
struct PhonePortraitLoop: UIViewRepresentable {
    let preset: UserAvatarPreset
    let size: CGFloat
    private let sheet: CGImage

    init?(preset: UserAvatarPreset, size: CGFloat) {
        guard let sheet = PlushArtwork.image("motion-" + preset.rawValue, small: size <= 48) else { return nil }
        self.preset = preset
        self.size = size
        self.sheet = sheet
    }

    func makeUIView(context: Context) -> Portrait { Portrait(frame: .zero) }

    func updateUIView(_ view: Portrait, context: Context) { view.configure(preset, sheet: sheet, size: size) }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: Portrait, context: Context) -> CGSize? {
        CGSize(width: size, height: size)
    }

    final class Portrait: PhoneLoopView {
        static let cels = 48, columns = 8, rows = 6
        static let celDuration = 0.05, rest = 4.0
        static var period: Double { Double(cels) * celDuration + rest }

        private let portrait = CALayer()
        private var shown: (preset: UserAvatarPreset, size: CGFloat)?

        override init(frame: CGRect) {
            super.init(frame: frame)
            layer.addSublayer(portrait)
        }

        required init?(coder: NSCoder) { nil }

        static func cel(_ index: Int) -> CGRect {
            CGRect(x: CGFloat(index % columns) / CGFloat(columns), y: CGFloat(index / columns) / CGFloat(rows),
                   width: 1 / CGFloat(columns), height: 1 / CGFloat(rows))
        }

        func configure(_ preset: UserAvatarPreset, sheet: CGImage, size: CGFloat) {
            guard shown?.preset != preset || shown?.size != size else { return }
            shown = (preset, size)
            PhoneLoop.withoutActions {
                portrait.contents = sheet
                portrait.contentsRect = Self.cel(0)
                portrait.frame = CGRect(x: 0, y: 0, width: size, height: size)
            }
            restartLoops()
        }

        override func startLoops() {
            guard shown != nil else { return }
            let animation = CAKeyframeAnimation(keyPath: "contentsRect")
            animation.calculationMode = .discrete
            animation.duration = Self.period
            // The first cel returns for the rest. Discrete keyframes need one more time than values.
            animation.values = ((0..<Self.cels) + [0]).map { NSValue(cgRect: Self.cel($0)) }
            animation.keyTimes = ((0...Self.cels).map { Double($0) * Self.celDuration / Self.period } + [1]).map { NSNumber(value: $0) }
            portrait.add(PhoneLoop.repeating(animation, fps: 20), forKey: "cels")
        }
    }
}

// MARK: - Drawn artwork

/// Still artwork posed by a loop: the engines' working marks and the running step's ring.
struct PhoneLoopArtwork: UIViewRepresentable {
    struct Pose {
        var scale = 1.0, angle = 0.0, opacity = 1.0
    }

    struct Track {
        let layer: CALayer
        let period: Double
        let pose: (Double) -> Pose
    }

    /// Everything the drawing depends on. Equal ids keep the running loop.
    let id: String
    let size: CGFloat
    let tracks: @MainActor () -> [Track]

    func makeUIView(context: Context) -> Artwork { Artwork(frame: .zero) }

    func updateUIView(_ view: Artwork, context: Context) {
        guard view.id != id else { return }
        view.id = id
        view.show(tracks(), size: size)
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: Artwork, context: Context) -> CGSize? {
        CGSize(width: size, height: size)
    }

    final class Artwork: PhoneLoopView {
        var id: String?
        private var tracks: [Track] = []

        func show(_ next: [Track], size: CGFloat) {
            PhoneLoop.withoutActions {
                tracks.forEach { $0.layer.removeFromSuperlayer() }
                tracks = next
                for track in next {
                    track.layer.position = CGPoint(x: size / 2, y: size / 2)
                    layer.addSublayer(track.layer)
                }
            }
            restartLoops()
        }

        override func startLoops() {
            for track in tracks {
                // 24 fps, as the marks were drawn.
                let frames = max(12, Int((track.period * 24).rounded()))
                track.layer.add(PhoneLoop.keyframes("transform", period: track.period, frames: frames) { time in
                    let pose = track.pose(time)
                    let turned = CATransform3DMakeRotation(pose.angle * .pi / 180, 0, 0, 1)
                    return NSValue(caTransform3D: CATransform3DScale(turned, pose.scale, pose.scale, 1))
                }, forKey: "pose")
                track.layer.add(PhoneLoop.keyframes("opacity", period: track.period, frames: frames) { track.pose($0).opacity }, forKey: "opacity")
            }
        }
    }

    /// A bitmap layer drawn once at the screen's scale.
    static func drawn(size: CGFloat, _ draw: (CGRect, CGContext) -> Void) -> CALayer {
        let box = CGRect(x: 0, y: 0, width: size, height: size)
        let format = UIGraphicsImageRendererFormat.preferred()
        format.opaque = false
        let image = UIGraphicsImageRenderer(size: box.size, format: format).image { draw(box, $0.cgContext) }
        let layer = CALayer()
        layer.bounds = box
        layer.contents = image.cgImage
        layer.contentsScale = format.scale
        return layer
    }

    /// A template asset in one colour, fitted into a square.
    static func mark(_ asset: String, color: UIColor, size: CGFloat) -> CALayer {
        drawn(size: size) { box, _ in
            guard let image = UIImage(named: asset)?.withTintColor(color, renderingMode: .alwaysOriginal),
                  image.size.width > 0, image.size.height > 0 else { return }
            let scale = min(box.width / image.size.width, box.height / image.size.height)
            let fitted = CGSize(width: image.size.width * scale, height: image.size.height * scale)
            image.draw(in: CGRect(x: box.midX - fitted.width / 2, y: box.midY - fitted.height / 2, width: fitted.width, height: fitted.height))
        }
    }
}

// MARK: - Working label

/// One line of text with a highlight sweeping through it: a moving gradient seen through the glyphs.
struct PhoneShimmerText: UIViewRepresentable {
    let text: String
    let base: Color
    let peak: Color
    @Environment(\.colorScheme) private var scheme

    func makeUIView(context: Context) -> Line { Line(frame: .zero) }

    func updateUIView(_ view: Line, context: Context) {
        view.configure(text: text, base: base, peak: peak, dark: scheme == .dark)
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: Line, context: Context) -> CGSize? {
        let fit = uiView.textSize
        return CGSize(width: min(fit.width, max(0, proposal.width ?? fit.width)), height: fit.height)
    }

    final class Line: PhoneLoopView {
        private static let period = 2.4
        private let glyphs = UILabel()
        private let sweep = CAGradientLayer()
        private var shown: (text: String, base: Color, peak: Color, dark: Bool)?
        private(set) var textSize = CGSize.zero

        override init(frame: CGRect) {
            super.init(frame: frame)
            glyphs.font = AppFonts.platformFont(13)
            glyphs.numberOfLines = 1
            glyphs.lineBreakMode = .byTruncatingTail
            sweep.startPoint = CGPoint(x: 0, y: 0.5)
            sweep.endPoint = CGPoint(x: 1, y: 0.5)
            sweep.mask = glyphs.layer
            layer.addSublayer(sweep)
        }

        required init?(coder: NSCoder) { nil }

        func configure(text: String, base: Color, peak: Color, dark: Bool) {
            if shown?.text != text {
                glyphs.text = text
                let fit = glyphs.sizeThatFits(CGSize(width: CGFloat.greatestFiniteMagnitude, height: .greatestFiniteMagnitude))
                textSize = CGSize(width: ceil(fit.width), height: ceil(fit.height))
                setNeedsLayout()
            }
            if shown?.base != base || shown?.peak != peak || shown?.dark != dark {
                let traits = UITraitCollection(userInterfaceStyle: dark ? .dark : .light)
                let edge = UIColor(base).resolvedColor(with: traits).cgColor, middle = UIColor(peak).resolvedColor(with: traits).cgColor
                PhoneLoop.withoutActions { sweep.colors = [edge, middle, edge] }
            }
            let starting = shown == nil
            shown = (text, base, peak, dark)
            if starting { restartLoops() }
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            PhoneLoop.withoutActions {
                sweep.frame = bounds
                // A mask view is outside the hierarchy, so it does not inherit the screen's scale.
                glyphs.contentScaleFactor = max(1, traitCollection.displayScale)
                glyphs.frame = bounds
            }
        }

        private static func locations(_ center: Double) -> [NSNumber] {
            [center - 0.24, center, center + 0.24].map { NSNumber(value: $0) }
        }

        override func startLoops() {
            let animation = CABasicAnimation(keyPath: "locations")
            animation.fromValue = Self.locations(-0.35)
            animation.toValue = Self.locations(1.35)
            animation.duration = Self.period
            sweep.add(PhoneLoop.repeating(animation, fps: 24), forKey: "sweep")
        }
    }
}
