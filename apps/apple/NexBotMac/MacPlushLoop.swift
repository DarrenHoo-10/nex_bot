import AppKit
import NexClientKit
import QuartzCore
import SwiftUI

/// Keep repeating motion on the compositor. A SwiftUI timeline here would
/// schedule layout of the conversation window on every animation frame.
struct MacPlushLoop: NSViewRepresentable, Equatable {
    let avatar: PlushAvatar
    let state: CompanionState
    let size: CGFloat
    let period: TimeInterval
    let coatImage: CGImage
    let eyeImage: CGImage
    let aura: Color?

    init?(avatar: PlushAvatar, state: CompanionState, size: CGFloat, aura: Color? = nil) {
        switch state {
        case .idle: period = PlushMotion.idlePeriod
        case .thinking: period = PlushMotion.thinkingPeriod
        case .working: period = PlushMotion.workingPeriod
        case .approval: period = PlushMotion.approvalPeriod
        case .done, .failed, .paused, .offline: return nil
        }
        guard let coat = PlushArtwork.image(avatar.rawValue, small: size <= 48),
              let eyes = PlushArtwork.image(avatar.eyesAssetName, small: size <= 48) else { return nil }
        coatImage = coat
        eyeImage = eyes
        self.aura = aura
        self.avatar = avatar
        self.state = state
        self.size = size
    }

    func makeNSView(context: Context) -> Portrait { Portrait(frame: .zero) }

    func sizeThatFits(_ proposal: ProposedViewSize, nsView: Portrait, context: Context) -> CGSize? {
        CGSize(width: size, height: size)
    }

    func updateNSView(_ view: Portrait, context: Context) {
        view.configure(self)
    }

    final class Portrait: MacVisibleArtwork {
        private var glow: CALayer?
        private let coat = CALayer()
        private let eyes = CALayer()
        private var portrait: MacPlushLoop?

        override init(frame: NSRect) {
            super.init(frame: frame)
            layer?.addSublayer(coat)
            coat.anchorPoint = CGPoint(x: 0.5, y: 0)
            coat.addSublayer(eyes)
            eyes.contentsGravity = .resizeAspect
        }

        required init?(coder: NSCoder) { nil }

        func configure(_ next: MacPlushLoop) {
            guard next != portrait else { return }
            portrait = next
            let size = next.size
            let small = size <= 48
            let face = next.avatar.face
            let width = face.width * size * (size <= 36 ? 1.11 : 1)
            let pose = PlushMotion.sample(state: next.state, elapsed: 0, small: small)

            CATransaction.begin()
            CATransaction.setDisableActions(true)
            coat.contents = next.coatImage
            eyes.contents = next.eyeImage
            coat.bounds = CGRect(x: 0, y: 0, width: size, height: size)
            coat.position = CGPoint(x: size / 2, y: 0)
            // AppKit's unflipped coordinates run upwards, opposite to SwiftUI.
            eyes.bounds = CGRect(x: 0, y: 0, width: width, height: width)
            eyes.position = CGPoint(x: face.x * size + width * pose.gazeX,
                                    y: (1 - face.y) * size - width * 0.61 * pose.gazeY)
            eyes.transform = CATransform3DMakeRotation(-face.tilt * .pi / 180, 0, 0, 1)
            coat.transform = Self.transform(pose)
            glow?.removeFromSuperlayer()
            glow = next.aura.map { MacLoop.glow(NSColor($0), diameter: size + 8, radius: size * 0.68) }
            if let glow {
                glow.position = CGPoint(x: size / 2, y: size / 2)
                glow.opacity = 0.18
                layer?.insertSublayer(glow, at: 0)
            }
            setPlaying(false)
            updatePlayback()
            CATransaction.commit()
        }

        override func setPlaying(_ playing: Bool) {
            guard playing, let portrait else {
                glow?.removeAllAnimations()
                coat.removeAllAnimations()
                eyes.removeAllAnimations()
                return
            }
            guard eyes.animation(forKey: "blink") == nil else { return }

            // The blink has its own clock, independent of the body loop.
            let center = PlushMotion.blinkCenter
            let radius = PlushMotion.blinkRadius
            let times = [0.0, center - radius, center, center + radius, PlushMotion.blinkPeriod]
            let blink = CAKeyframeAnimation(keyPath: "transform")
            blink.duration = PlushMotion.blinkPeriod
            blink.keyTimes = times.map { NSNumber(value: $0 / blink.duration) }
            blink.values = times.map { time in
                let scale = PlushMotion.sample(state: .idle, elapsed: time, small: true).blink
                return NSValue(caTransform3D: CATransform3DScale(eyes.transform, 1, scale, 1))
            }
            blink.repeatCount = .infinity
            eyes.add(blink, forKey: "blink")

            let small = portrait.size <= 48
            if small && (portrait.state == .idle || portrait.state == .approval) { return }
            // Include both ends so the compositor interpolates through the loop boundary.
            let intervals = 48
            let poses = (0...intervals).map { index in
                let time = portrait.period * Double(index) / Double(intervals)
                return PlushMotion.sample(state: portrait.state, elapsed: time, small: small)
            }
            if !small || portrait.state == .working {
                let body = CAKeyframeAnimation(keyPath: "transform")
                body.duration = portrait.period
                body.values = poses.map { NSValue(caTransform3D: Self.transform($0)) }
                body.repeatCount = .infinity
                coat.add(body, forKey: "body")
            }
            if let glow {
                func breathe(_ path: String, from: CGFloat, to: CGFloat) -> CABasicAnimation {
                    let animation = CABasicAnimation(keyPath: path)
                    animation.fromValue = from
                    animation.toValue = to
                    animation.duration = 1.3
                    animation.autoreverses = true
                    animation.repeatCount = .infinity
                    animation.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
                    return animation
                }
                coat.add(breathe("position.y", from: -0.8, to: 1.6), forKey: "lift")
                coat.add(breathe("transform.scale", from: 0.96, to: 1.03), forKey: "breath")
                glow.add(breathe("transform.scale", from: 0.78, to: 1.22), forKey: "scale")
                glow.add(breathe("opacity", from: 0.10, to: 0.28), forKey: "opacity")
            }
            if portrait.state == .thinking {
                let gaze = CAKeyframeAnimation(keyPath: "position.x")
                gaze.duration = portrait.period
                gaze.values = poses.map { portrait.avatar.face.x * portrait.size + eyes.bounds.width * $0.gazeX }
                gaze.repeatCount = .infinity
                eyes.add(gaze, forKey: "gaze")
            }
        }

        private static func transform(_ pose: PlushMotion) -> CATransform3D {
            let turn = CATransform3DMakeRotation(-pose.rotation * .pi / 180, 0, 0, 1)
            return CATransform3DScale(turn, 1 + (1 - pose.stretch) * 0.5, pose.stretch, 1)
        }
    }
}
