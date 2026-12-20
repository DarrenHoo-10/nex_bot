import Foundation
import SwiftUI
import NexClientKit

/// Aspect-fit geometry helpers shared by the iOS and macOS computer-preview viewers.
enum ComputerPreviewGeometry {
    static let defaultHorizontalPadding: CGFloat = 4

    /// Computes the aspect-fit image rect inside `containerSize` after deducting `horizontalPadding` on both sides.
    static func fittedImageRect(
        containerSize: CGSize,
        imageSize: CGSize,
        horizontalPadding: CGFloat = defaultHorizontalPadding
    ) -> CGRect {
        let availableWidth = max(0, containerSize.width - horizontalPadding * 2)
        let availableHeight = max(0, containerSize.height)
        guard availableWidth > 0, availableHeight > 0, imageSize.width > 0, imageSize.height > 0 else {
            return .zero
        }
        let scale = min(availableWidth / imageSize.width, availableHeight / imageSize.height)
        let fittedWidth = imageSize.width * scale
        let fittedHeight = imageSize.height * scale
        let originX = horizontalPadding + (availableWidth - fittedWidth) / 2
        let originY = (availableHeight - fittedHeight) / 2
        return CGRect(x: originX, y: originY, width: fittedWidth, height: fittedHeight)
    }

    /// Maps normalized frame coordinates (0...1) into the container coordinate space using the fitted image rect.
    static func pointerPosition(x: Double, y: Double, in imageRect: CGRect) -> CGPoint {
        CGPoint(
            x: imageRect.minX + CGFloat(x) * imageRect.width,
            y: imageRect.minY + CGFloat(y) * imageRect.height
        )
    }
}

struct ComputerPointerMarkSample: Equatable {
    let rippleDiameter: CGFloat?
    let rippleOpacity: Double
    let dotOpacity: Double
}

enum ComputerPointerMarkTimeline {
    static let dotDiameter: CGFloat = 12
    static let rippleEndDiameter: CGFloat = 48
    static let rippleDuration: Double = 0.6
    static let fadeOutDuration: Double = 0.3
    static let totalDuration: Double = ComputerPreviewState.pointerMarkDuration
    static let frozenRippleDiameter: CGFloat = 30
    static let frozenRippleOpacity: Double = 0.5

    static func frozenSample(reduceMotion: Bool) -> ComputerPointerMarkSample {
        ComputerPointerMarkSample(
            rippleDiameter: reduceMotion ? nil : frozenRippleDiameter,
            rippleOpacity: reduceMotion ? 0 : frozenRippleOpacity,
            dotOpacity: 1
        )
    }

    static func sample(elapsed: Double, reduceMotion: Bool) -> ComputerPointerMarkSample? {
        guard elapsed >= 0, elapsed < totalDuration else { return nil }

        let rippleDiameter: CGFloat?
        let rippleOpacity: Double
        if !reduceMotion, elapsed < rippleDuration {
            let progress = max(0, min(1, elapsed / rippleDuration))
            let eased = 1 - pow(1 - progress, 3)
            rippleDiameter = dotDiameter + (rippleEndDiameter - dotDiameter) * CGFloat(eased)
            rippleOpacity = 0.9 * (1 - eased)
        } else {
            rippleDiameter = nil
            rippleOpacity = 0
        }

        let fadeStart = totalDuration - fadeOutDuration
        let dotOpacity: Double
        if elapsed <= fadeStart {
            dotOpacity = 1
        } else {
            let fadeProgress = max(0, min(1, (elapsed - fadeStart) / fadeOutDuration))
            dotOpacity = 1 - fadeProgress
        }

        return ComputerPointerMarkSample(
            rippleDiameter: rippleDiameter,
            rippleOpacity: rippleOpacity,
            dotOpacity: dotOpacity
        )
    }
}

struct ComputerPointerMarkView: View {
    let mark: ComputerPointerMark
    let frozen: Bool
    let currentTime: @MainActor () -> Double

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var expired = false

    private static let accent = Color(hex: 0x4D6BFE)

    var body: some View {
        Group {
            if frozen {
                render(ComputerPointerMarkTimeline.frozenSample(reduceMotion: reduceMotion))
            } else if !expired {
                TimelineView(.animation) { _ in
                    let elapsed = currentTime() - mark.receivedAt
                    if let sample = ComputerPointerMarkTimeline.sample(elapsed: elapsed, reduceMotion: reduceMotion) {
                        render(sample)
                    } else {
                        Color.clear
                            .frame(
                                width: ComputerPointerMarkTimeline.rippleEndDiameter,
                                height: ComputerPointerMarkTimeline.rippleEndDiameter
                            )
                    }
                }
            }
        }
        .task(id: mark) {
            guard !frozen else { return }
            expired = false
            let remaining = ComputerPointerMarkTimeline.totalDuration - max(0, currentTime() - mark.receivedAt)
            guard remaining > 0 else {
                expired = true
                return
            }
            try? await Task.sleep(for: .seconds(remaining))
            guard !Task.isCancelled else { return }
            expired = true
        }
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }

    private func render(_ sample: ComputerPointerMarkSample) -> some View {
        ZStack {
            if let rippleDiameter = sample.rippleDiameter, sample.rippleOpacity > 0 {
                Circle()
                    .stroke(Self.accent, lineWidth: 2)
                    .frame(width: rippleDiameter, height: rippleDiameter)
                    .opacity(sample.rippleOpacity)
            }
            centerDot
                .opacity(sample.dotOpacity)
        }
        .frame(
            width: ComputerPointerMarkTimeline.rippleEndDiameter,
            height: ComputerPointerMarkTimeline.rippleEndDiameter
        )
    }

    private var centerDot: some View {
        ZStack {
            Circle()
                .fill(Self.accent)
                .frame(
                    width: ComputerPointerMarkTimeline.dotDiameter,
                    height: ComputerPointerMarkTimeline.dotDiameter
                )
                .overlay {
                    Circle()
                        .strokeBorder(.white, lineWidth: 2)
                }
            Circle()
                .stroke(.black.opacity(0.25), lineWidth: 1)
                .frame(
                    width: ComputerPointerMarkTimeline.dotDiameter + 1,
                    height: ComputerPointerMarkTimeline.dotDiameter + 1
                )
        }
    }
}
