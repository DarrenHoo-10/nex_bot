import AppKit
import NexClientKit
import QuartzCore
import SwiftUI

/// Only the artwork's clock is paused. SwiftUI keeps ownership of the backing
/// layer, including its transitions, and of all input and accessibility.
class MacVisibleArtwork: NSView {
    override init(frame: NSRect) {
        super.init(frame: frame)
        layer = CALayer()
        wantsLayer = true
        clipsToBounds = false
        let center = NotificationCenter.default
        for name in [NSApplication.didBecomeActiveNotification, NSApplication.didResignActiveNotification] {
            center.addObserver(self, selector: #selector(visibilityChanged(_:)), name: name, object: NSApp)
        }
    }

    required init?(coder: NSCoder) { nil }
    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        let center = NotificationCenter.default
        center.removeObserver(self, name: NSWindow.didChangeOcclusionStateNotification, object: nil)
        if let window {
            center.addObserver(self, selector: #selector(visibilityChanged(_:)),
                               name: NSWindow.didChangeOcclusionStateNotification, object: window)
        }
        updatePlayback()
    }

    override func viewDidHide() { super.viewDidHide(); setPlaying(false) }
    override func viewDidUnhide() { super.viewDidUnhide(); updatePlayback() }
    @objc private func visibilityChanged(_ notification: Notification) { updatePlayback() }

    func updatePlayback() {
        setPlaying(window?.occlusionState.contains(.visible) == true && NSApp.isActive && !isHiddenOrHasHiddenAncestor)
    }

    func setPlaying(_ active: Bool) {}
}

class MacAgentLoopView: MacVisibleArtwork {
    let stage = CALayer()

    override init(frame: NSRect) {
        super.init(frame: frame)
        stage.speed = 0
        stage.anchorPoint = .zero
        layer?.addSublayer(stage)
    }

    required init?(coder: NSCoder) { nil }

    override func layout() {
        super.layout()
        MacLoop.withoutActions { stage.frame = bounds }
    }

    override func setPlaying(_ active: Bool) {
        guard active != (stage.speed != 0) else { return }
        MacLoop.withoutActions {
            let now = CACurrentMediaTime()
            if active {
                let paused = stage.timeOffset
                stage.speed = 1
                stage.timeOffset = 0
                stage.beginTime = 0
                stage.beginTime = stage.convertTime(now, from: nil) - paused
            } else {
                let paused = stage.convertTime(now, from: nil)
                stage.speed = 0
                stage.timeOffset = paused
            }
        }
    }
}

@MainActor enum MacLoop {
    static func withoutActions(_ body: () -> Void) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        body()
        CATransaction.commit()
    }

    static func frames(_ key: String, duration: Double, offset: Double = 0, repeats: Bool = true,
                       count: Int = 48, value: (Double) -> Any) -> CAKeyframeAnimation {
        let animation = CAKeyframeAnimation(keyPath: key)
        animation.duration = duration
        animation.timeOffset = max(0, offset).truncatingRemainder(dividingBy: duration)
        animation.values = (0...count).map { index in
            // Sample just inside the seam so a symmetric rotating mark never spins backwards.
            value(duration * min(1 - 1e-6, Double(index) / Double(count)))
        }
        if repeats { animation.repeatCount = .infinity }
        return animation
    }
}

/// One stable view per button. Gaze changes never replace an in-flight hop or blink.
struct MacPerchedCompanion: NSViewRepresentable {
    let slot: PlushCompanionSlot
    let size: CGFloat
    let running: Bool
    let epoch: TimeInterval
    let burstStart: TimeInterval?
    let gaze: CGSize

    func makeNSView(context: Context) -> Pet { Pet(frame: .zero) }
    func updateNSView(_ view: Pet, context: Context) {
        view.configure(self, now: Date().timeIntervalSinceReferenceDate)
    }

    final class Pet: MacAgentLoopView {
        let coat = CALayer()
        let eyes = CALayer()
        let sparkle = CALayer()
        private var shown: MacPerchedCompanion?

        override init(frame: NSRect) {
            super.init(frame: frame)
            stage.addSublayer(coat)
            coat.anchorPoint = CGPoint(x: 0.5, y: 0)
            coat.shadowColor = NSColor.black.cgColor
            coat.shadowOpacity = 0.14
            coat.shadowRadius = 2
            coat.shadowOffset = CGSize(width: 0, height: -1.5)
            coat.addSublayer(eyes)
            eyes.contentsGravity = .resizeAspect
            stage.addSublayer(sparkle)
            sparkle.opacity = 0
        }

        required init?(coder: NSCoder) { nil }

        func configure(_ next: MacPerchedCompanion, now: TimeInterval) {
            let changed = shown?.slot != next.slot || shown?.size != next.size || shown?.epoch != next.epoch
            let elapsed = max(0, now - next.epoch)
            MacLoop.withoutActions {
                let avatar = next.slot.avatar
                let size = next.size
                let width = avatar.face.width * size * 1.11
                if changed {
                    coat.removeAllAnimations()
                    eyes.removeAllAnimations()
                    sparkle.removeAllAnimations()
                    coat.contents = PlushArtwork.image(avatar.rawValue, small: true)
                    eyes.contents = PlushArtwork.image(avatar.eyesAssetName, small: true)
                    coat.bounds = CGRect(x: 0, y: 0, width: size, height: size)
                    coat.position = CGPoint(x: size / 2, y: 0)
                    eyes.bounds = CGRect(x: 0, y: 0, width: width, height: width)
                    eyes.transform = CATransform3DMakeRotation(-avatar.face.tilt * .pi / 180, 0, 0, 1)
                    sparkle.contents = nil
                    sparkle.position = CGPoint(x: size / 2, y: size + 4)
                    let blink = MacLoop.frames("transform", duration: PlushMotion.blinkPeriod, offset: elapsed, count: 144) { t in
                        let pose = PlushCompanionPose.sample(slot: next.slot, now: t, running: false, burstStart: nil)
                        return self.eyeTransform(pose)
                    }
                    eyes.add(blink, forKey: "blink")
                }
                if changed || shown?.gaze != next.gaze {
                    eyes.position = CGPoint(x: size * avatar.face.x + width * next.gaze.width,
                                            y: size * (1 - avatar.face.y) - width * 0.61 * next.gaze.height)
                }
                if changed || shown?.running != next.running {
                    let period = next.running ? PlushCompanionPose.hopPeriod : PlushCompanionPose.idlePeriod
                    let motion = MacLoop.frames("transform", duration: period, offset: elapsed) { t in
                        Self.bodyTransform(.sample(slot: next.slot, now: t, running: next.running, burstStart: nil))
                    }
                    coat.add(motion, forKey: "loop")
                }
                if changed || shown?.burstStart != next.burstStart || shown?.running != next.running {
                    if let start = next.burstStart, elapsed - start < 1.1 {
                        jump(next, start: start, elapsed: elapsed)
                    }
                }
                shown = next
            }
        }

        private static func bodyTransform(_ pose: PlushCompanionPose) -> NSValue {
            let lifted = CATransform3DMakeTranslation(0, pose.lift, 0)
            let turned = CATransform3DRotate(lifted, -pose.rotation * .pi / 180, 0, 0, 1)
            return NSValue(caTransform3D: CATransform3DScale(turned, pose.scaleX, pose.scaleY, 1))
        }

        private func eyeTransform(_ pose: PlushCompanionPose) -> NSValue {
            NSValue(caTransform3D: CATransform3DScale(eyes.transform, 1, pose.eyeScaleY, 1))
        }

        // One-shot tracks temporarily override the steady loops. Their local times
        // include the stagger between pets and survive repeated clicks.
        private func jump(_ next: MacPerchedCompanion, start: Double, elapsed: Double) {
            if sparkle.contents == nil {
                let color = next.slot.avatar.tintColor
                let renderer = ImageRenderer(content: Text("✦").font(.system(size: 13, weight: .bold))
                    .foregroundStyle(color).shadow(color: color.opacity(0.45), radius: 3, y: 1).frame(width: 28, height: 28))
                renderer.scale = 3
                sparkle.contents = renderer.cgImage
                sparkle.bounds = CGRect(x: 0, y: 0, width: 28, height: 28)
            }
            let begin = stage.convertTime(CACurrentMediaTime(), from: nil) + max(0, start - elapsed)
            let poses = (0...44).map { index in
                PlushCompanionPose.sample(slot: next.slot, now: start + 1.1 * Double(index) / 44,
                                          running: next.running, burstStart: start)
            }
            func play(_ layer: CALayer, _ path: String, _ values: [Any]) {
                let track = CAKeyframeAnimation(keyPath: path)
                track.beginTime = begin
                track.timeOffset = max(0, elapsed - start)
                track.duration = 1.1
                track.values = values
                layer.add(track, forKey: "burst." + path)
            }
            play(coat, "transform", poses.map { Self.bodyTransform($0) })
            play(eyes, "transform", poses.map { eyeTransform($0) })
            play(sparkle, "opacity", poses.map { $0.sparkleOpacity })
            play(sparkle, "transform", poses.map {
                let lifted = CATransform3DMakeTranslation(0, $0.sparkleLift, 0)
                return NSValue(caTransform3D: CATransform3DScale(lifted, $0.sparkleScale, $0.sparkleScale, 1))
            })
        }
    }
}

/// Rasterize a vector glyph once per size and tint, including the static sidebar copies.
@MainActor enum MacAgentGlyphs {
    private static let cache: NSCache<NSString, CGImage> = {
        let cache = NSCache<NSString, CGImage>()
        cache.countLimit = 64
        return cache
    }()

    static func image(_ asset: String, size: CGFloat, tint: NSColor? = nil) -> CGImage? {
        let key = "\(asset):\(size):\(tint?.description ?? "original")" as NSString
        if let cached = cache.object(forKey: key) { return cached }
        guard let image = NSImage(named: asset), image.size.width > 0, image.size.height > 0 else { return nil }
        let result = bitmap(size: size) { box, context in
            let scale = min(size / image.size.width, size / image.size.height)
            let width = image.size.width * scale, height = image.size.height * scale
            NSGraphicsContext.saveGraphicsState()
            NSGraphicsContext.current = NSGraphicsContext(cgContext: context, flipped: false)
            image.draw(in: CGRect(x: (size - width) / 2, y: (size - height) / 2, width: width, height: height))
            NSGraphicsContext.restoreGraphicsState()
            if let tint {
                context.setBlendMode(.sourceIn)
                context.setFillColor(tint.cgColor)
                context.fill(box)
            }
        }
        if let result { cache.setObject(result, forKey: key) }
        return result
    }

    static func bitmap(size: CGFloat, draw: (CGRect, CGContext) -> Void) -> CGImage? {
        let pixels = Int(ceil(size * 3))
        guard size > 0, let context = CGContext(data: nil, width: pixels, height: pixels, bitsPerComponent: 8,
            bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
        else { return nil }
        context.scaleBy(x: CGFloat(pixels) / size, y: CGFloat(pixels) / size)
        draw(CGRect(x: 0, y: 0, width: size, height: size), context)
        return context.makeImage()
    }
}

struct MacLoopArtwork: NSViewRepresentable {
    struct Pose {
        var scale = 1.0, angle = 0.0, opacity = 1.0
    }

    struct Track {
        let layer: CALayer
        let period: Double
        let pose: (Double) -> Pose
    }

    let id: String
    let size: CGFloat
    let tracks: @MainActor () -> [Track]

    final class Artwork: MacAgentLoopView {
        var id: String?
    }

    func makeNSView(context: Context) -> Artwork { Artwork(frame: .zero) }

    func sizeThatFits(_ proposal: ProposedViewSize, nsView: Artwork, context: Context) -> CGSize? {
        CGSize(width: size, height: size)
    }

    func updateNSView(_ view: Artwork, context: Context) {
        guard view.id != id else { return }
        view.id = id
        MacLoop.withoutActions {
            view.stage.sublayers = nil
            for track in tracks() {
                let layer = track.layer
                layer.position = CGPoint(x: size / 2, y: size / 2)
                view.stage.addSublayer(layer)
                let count = max(12, Int((track.period * 24).rounded()))
                layer.add(MacLoop.frames("transform", duration: track.period, count: count) { t in
                    let pose = track.pose(t)
                    let turn = CATransform3DMakeRotation(-pose.angle * .pi / 180, 0, 0, 1)
                    return NSValue(caTransform3D: CATransform3DScale(turn, pose.scale, pose.scale, 1))
                }, forKey: "pose")
                layer.add(MacLoop.frames("opacity", duration: track.period, count: count) { track.pose($0).opacity },
                          forKey: "opacity")
            }
        }
    }

    static func mark(_ asset: String, color: NSColor, size: CGFloat) -> CALayer {
        let layer = CALayer()
        layer.bounds = CGRect(x: 0, y: 0, width: size, height: size)
        layer.contents = MacAgentGlyphs.image(asset, size: size, tint: color)
        return layer
    }

    static func drawn(size: CGFloat, _ draw: (CGRect, CGContext) -> Void) -> CALayer {
        let layer = CALayer()
        layer.bounds = CGRect(x: 0, y: 0, width: size, height: size)
        layer.contents = MacAgentGlyphs.bitmap(size: size) { box, context in
            context.translateBy(x: 0, y: size)
            context.scaleBy(x: 1, y: -1)
            draw(box, context)
        }
        return layer
    }
}

extension MacLoop {
    static func glow(_ color: NSColor, diameter: CGFloat, radius: CGFloat) -> CAGradientLayer {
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

struct MacPulseRing: NSViewRepresentable {
    let color: Color
    let size: CGFloat
    let maxScale: CGFloat
    let startOpacity: Double

    final class Ring: MacAgentLoopView {
        let stroke = CAShapeLayer()
        var pulseScale: CGFloat?
    }

    func makeNSView(context: Context) -> Ring {
        let view = Ring(frame: .zero)
        view.stage.addSublayer(view.stroke)
        return view
    }

    func updateNSView(_ view: Ring, context: Context) {
        let ring = view.stroke
        MacLoop.withoutActions {
            ring.strokeColor = color.resolve(in: context.environment).cgColor
            guard ring.bounds.width != size || ring.opacity != Float(startOpacity) ||
                view.pulseScale != maxScale else { return }
            view.pulseScale = maxScale
            ring.bounds = CGRect(x: 0, y: 0, width: size, height: size)
            ring.position = CGPoint(x: size / 2, y: size / 2)
            ring.path = CGPath(ellipseIn: ring.bounds, transform: nil)
            ring.fillColor = nil
            ring.lineWidth = 1.5
            ring.opacity = Float(startOpacity)
            let pulse = CABasicAnimation(keyPath: "transform.scale")
            pulse.fromValue = 1
            pulse.toValue = maxScale
            let fade = CABasicAnimation(keyPath: "opacity")
            fade.fromValue = startOpacity
            fade.toValue = 0
            for animation in [pulse, fade] {
                animation.duration = 1.8
                animation.repeatCount = .infinity
                animation.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
            }
            ring.add(pulse, forKey: "pulse")
            ring.add(fade, forKey: "fade")
        }
    }
}

/// Keep the same gradient running when new command text arrives. Only the mask changes.
struct MacShimmerText: NSViewRepresentable {
    let text: String
    let base: Color
    let peak: Color

    func makeNSView(context: Context) -> Line { Line(frame: .zero) }

    func sizeThatFits(_ proposal: ProposedViewSize, nsView: Line, context: Context) -> CGSize? {
        let size = nsView.textSize
        return CGSize(width: min(size.width, max(0, proposal.width ?? size.width)), height: size.height)
    }

    func updateNSView(_ view: Line, context: Context) {
        view.configure(text, base: base.resolve(in: context.environment).cgColor, peak: peak.resolve(in: context.environment).cgColor,
                       scale: context.environment.displayScale)
    }

    final class Line: MacAgentLoopView {
        private let sweep = CAGradientLayer()
        private let maskText = CATextLayer()
        private var shown: String?
        private(set) var textSize = CGSize.zero

        override init(frame: NSRect) {
            super.init(frame: frame)
            maskText.truncationMode = .end
            sweep.startPoint = CGPoint(x: 0, y: 0.5)
            sweep.endPoint = CGPoint(x: 1, y: 0.5)
            stage.mask = maskText
            stage.addSublayer(sweep)
            // One line width of overscan on each side keeps all gradient stops
            // within 0...1 even as the highlight travels outside the glyphs.
            func stops(_ center: Double) -> [NSNumber] {
                [center - 0.24, center, center + 0.24].map { NSNumber(value: (1 + $0) / 3) }
            }
            let animation = CABasicAnimation(keyPath: "locations")
            animation.fromValue = stops(-0.35)
            animation.toValue = stops(1.35)
            animation.duration = 2.4
            animation.repeatCount = .infinity
            sweep.add(animation, forKey: "shimmer")
        }

        required init?(coder: NSCoder) { nil }

        func configure(_ text: String, base: CGColor, peak: CGColor, scale: CGFloat) {
            MacLoop.withoutActions {
                sweep.colors = [base, peak, base]
                maskText.contentsScale = scale
                if shown != text {
                    shown = text
                    let line = NSAttributedString(string: text, attributes: [.font: AppFonts.platformFont(13)])
                    maskText.string = line
                    let size = line.size()
                    textSize = CGSize(width: ceil(size.width), height: ceil(size.height))
                    needsLayout = true
                }
            }
        }

        override func layout() {
            super.layout()
            MacLoop.withoutActions {
                sweep.frame = stage.bounds.insetBy(dx: -stage.bounds.width, dy: 0)
                maskText.frame = stage.bounds
            }
        }
    }
}
