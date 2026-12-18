#if os(iOS)
import XCTest
import SwiftUI
import UIKit
import NexClientKit
@testable import NexRenderFixture

final class ComputerPreviewRenderingTests: XCTestCase {

    private struct DeviceViewport {
        let name: String
        let size: CGSize
        let safeArea: UIEdgeInsets
        let verticalSizeClass: UIUserInterfaceSizeClass
        let horizontalSizeClass: UIUserInterfaceSizeClass

        static let iPhone16ProPortrait = DeviceViewport(
            name: "16pro",
            size: CGSize(width: 393, height: 852),
            safeArea: UIEdgeInsets(top: 59, left: 0, bottom: 34, right: 0),
            verticalSizeClass: .regular,
            horizontalSizeClass: .compact
        )

        static let iPhoneSEPortrait = DeviceViewport(
            name: "se3",
            size: CGSize(width: 375, height: 667),
            safeArea: UIEdgeInsets(top: 0, left: 0, bottom: 0, right: 0),
            verticalSizeClass: .regular,
            horizontalSizeClass: .compact
        )

        static let iPhone16ProLandscape = DeviceViewport(
            name: "16pro-landscape",
            size: CGSize(width: 852, height: 393),
            safeArea: UIEdgeInsets(top: 0, left: 59, bottom: 21, right: 59),
            verticalSizeClass: .compact,
            horizontalSizeClass: .compact
        )
    }

    // MARK: - Entry bar (light & dark)

    @MainActor func testEntryBarLightAndDark() async throws {
        try await snapshot(
            entryBarScene(dark: false),
            name: "computer-pill-light-16pro",
            viewport: .iPhone16ProPortrait,
            dark: false
        )
        try await snapshot(
            entryBarScene(dark: true),
            name: "computer-pill-dark-16pro",
            viewport: .iPhone16ProPortrait,
            dark: true
        )
        try await snapshot(
            entryBarScene(dark: false),
            name: "computer-pill-light-se3",
            viewport: DeviceViewport(
                name: "se3-chat",
                size: CGSize(width: 375, height: 667),
                safeArea: UIEdgeInsets(top: 20, left: 0, bottom: 0, right: 0),
                verticalSizeClass: .regular,
                horizontalSizeClass: .compact
            ),
            dark: false
        )
    }

    // MARK: - Full-screen viewer states (iPhone 16 Pro portrait, iPhone SE 3 portrait, iPhone 16 Pro landscape)

    @MainActor func testViewerLiveAllViewports() async throws {
        try await snapshot(
            ComputerPreviewViewer(demo: .live),
            name: "computer-viewer-live-16pro",
            viewport: .iPhone16ProPortrait,
            dark: true
        )
        try await snapshot(
            ComputerPreviewViewer(demo: .live),
            name: "computer-viewer-live-se3",
            viewport: .iPhoneSEPortrait,
            dark: true
        )
        try await snapshot(
            ComputerPreviewViewer(demo: .landscape),
            name: "computer-viewer-live-landscape-16pro",
            viewport: .iPhone16ProLandscape,
            dark: true
        )
    }

    @MainActor func testViewerPlaceholderAndStatusStates() async throws {
        try await snapshot(
            ComputerPreviewViewer(demo: .connecting),
            name: "computer-viewer-connecting-16pro",
            viewport: .iPhone16ProPortrait,
            dark: true
        )
        try await snapshot(
            ComputerPreviewViewer(demo: .waiting),
            name: "computer-viewer-waiting-16pro",
            viewport: .iPhone16ProPortrait,
            dark: true
        )
        try await snapshot(
            ComputerPreviewViewer(demo: .locked),
            name: "computer-viewer-paused-locked-16pro",
            viewport: .iPhone16ProPortrait,
            dark: true
        )
        try await snapshot(
            ComputerPreviewViewer(demo: .pausedWithFrame),
            name: "computer-viewer-paused-frame-16pro",
            viewport: .iPhone16ProPortrait,
            dark: true
        )
        try await snapshot(
            ComputerPreviewViewer(demo: .unsupported),
            name: "computer-viewer-unsupported-16pro",
            viewport: .iPhone16ProPortrait,
            dark: true
        )
        try await snapshot(
            ComputerPreviewViewer(demo: .ended),
            name: "computer-viewer-ended-cancelled-16pro",
            viewport: .iPhone16ProPortrait,
            dark: true
        )
        try await snapshot(
            ComputerPreviewViewer(demo: .stopping),
            name: "computer-viewer-stopping-16pro",
            viewport: .iPhone16ProPortrait,
            dark: true
        )
        try await snapshot(
            ComputerPreviewViewer(demo: .delayed),
            name: "computer-viewer-delayed-16pro",
            viewport: .iPhone16ProPortrait,
            dark: true
        )
        try await snapshot(
            ComputerPreviewViewer(demo: .ended),
            name: "computer-viewer-ended-cancelled-se3",
            viewport: .iPhoneSEPortrait,
            dark: true
        )
    }

    @MainActor func testViewerPointerPortraitAndLandscape() async throws {
        // Verify coordinate math for aspect-fit image rect with 4pt horizontal padding in portrait & landscape
        let imageSize = ComputerPreviewMockImage.imageSize
        let pointer = ComputerPreviewMockImage.approveButtonPointer

        let portraitContainer = CGSize(width: 393, height: 759)
        let portraitRect = ComputerPreviewViewer.fittedImageRect(containerSize: portraitContainer, imageSize: imageSize)
        XCTAssertEqual(portraitRect.minX, 4, accuracy: 0.01)
        XCTAssertEqual(portraitRect.width, 385, accuracy: 0.01)
        XCTAssertEqual(portraitRect.height, 385 * 420 / 640, accuracy: 0.01)
        let portraitPoint = ComputerPreviewViewer.pointerPosition(x: pointer.x, y: pointer.y, in: portraitRect)
        XCTAssertEqual(portraitPoint.x, 4 + CGFloat(pointer.x) * portraitRect.width, accuracy: 0.01)
        XCTAssertEqual(portraitPoint.y, portraitRect.minY + CGFloat(pointer.y) * portraitRect.height, accuracy: 0.01)

        let landscapeContainer = CGSize(width: 734, height: 372)
        let landscapeRect = ComputerPreviewViewer.fittedImageRect(containerSize: landscapeContainer, imageSize: imageSize)
        let expectedLandscapeWidth: CGFloat = 372 * 640 / 420
        XCTAssertEqual(landscapeRect.height, 372, accuracy: 0.01)
        XCTAssertEqual(landscapeRect.width, expectedLandscapeWidth, accuracy: 0.01)
        XCTAssertEqual(landscapeRect.minX, 4 + (726 - expectedLandscapeWidth) / 2, accuracy: 0.01)
        XCTAssertEqual(landscapeRect.minY, 0, accuracy: 0.01)

        // Verify animation timeline sampling (ripple, reduce motion, dot fade-out)
        let start = try XCTUnwrap(ComputerPointerMarkTimeline.sample(elapsed: 0, reduceMotion: false))
        XCTAssertEqual(try XCTUnwrap(start.rippleDiameter), 12, accuracy: 0.01)
        XCTAssertEqual(start.rippleOpacity, 0.9, accuracy: 0.01)
        XCTAssertEqual(start.dotOpacity, 1.0, accuracy: 0.01)

        let reduced = try XCTUnwrap(ComputerPointerMarkTimeline.sample(elapsed: 0.2, reduceMotion: true))
        XCTAssertNil(reduced.rippleDiameter)
        XCTAssertEqual(reduced.dotOpacity, 1.0, accuracy: 0.01)

        let fadeMid = try XCTUnwrap(ComputerPointerMarkTimeline.sample(elapsed: 1.05, reduceMotion: false))
        XCTAssertNil(fadeMid.rippleDiameter)
        XCTAssertEqual(fadeMid.dotOpacity, 0.5, accuracy: 0.01)
        XCTAssertNil(ComputerPointerMarkTimeline.sample(elapsed: 1.2, reduceMotion: false))

        try await snapshot(
            ComputerPreviewViewer(demo: .pointer),
            name: "computer-viewer-pointer-16pro",
            viewport: .iPhone16ProPortrait,
            dark: true
        )
        try await snapshot(
            ComputerPreviewViewer(demo: .pointer),
            name: "computer-viewer-pointer-landscape-16pro",
            viewport: .iPhone16ProLandscape,
            dark: true
        )
    }

    // MARK: - Scene Helpers

    @MainActor private func entryBarScene(dark: Bool) -> some View {
        ZStack(alignment: .bottom) {
            WorkspaceSurface(kind: .stage)
            VStack(spacing: 12) {
                Spacer(minLength: 0)
                // Representative chat bubbles above the bottom inset bar for visual context
                VStack(spacing: 12) {
                    HStack {
                        Spacer(minLength: 60)
                        Text("帮我在 Safari 里给 PR #418 提交确认评论")
                            .font(.system(size: 15))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 14).padding(.vertical, 10)
                            .background(userBubbleGradient(dark: dark), in: Bubble.user)
                    }
                    HStack {
                        Text("好的，我正在 Mac 上打开 Safari 并为你提交评论。")
                            .font(.system(size: 15))
                            .foregroundStyle(Theme.foreground)
                            .padding(.horizontal, 14).padding(.vertical, 10)
                            .cardSurface(Bubble.assistant(tail: true))
                        Spacer(minLength: 48)
                    }
                }
                .padding(.horizontal, 12)
                Spacer(minLength: 16)
                // Entry bar placed in bottomInsetBar with horizontal padding 12 above composer area
                VStack(spacing: 6) {
                    ComputerPreviewEntryBar(
                        deviceName: "Fan 的 Mac mini",
                        subtitle: "正在操作电脑界面",
                        animateDot: false,
                        onTap: {}
                    )
                    .padding(.horizontal, 12)
                    .padding(.top, 4)

                    // Simulated composer strip for realistic spatial reference
                    HStack(spacing: 10) {
                        Image(systemName: "plus.circle.fill")
                            .font(.system(size: 24))
                            .foregroundStyle(Theme.muted)
                        Text("发消息给工作助手…")
                            .font(.system(size: 14))
                            .foregroundStyle(Theme.muted)
                        Spacer()
                        Image(systemName: "stop.circle.fill")
                            .font(.system(size: 26))
                            .foregroundStyle(Theme.danger)
                    }
                    .padding(.horizontal, 14).padding(.vertical, 10)
                    .glass(RoundedRectangle(cornerRadius: 18, style: .continuous), strong: true, lift: .card)
                    .padding(.horizontal, 12)
                    .padding(.bottom, 8)
                }
            }
        }
        .environment(\.colorScheme, dark ? .dark : .light)
    }

    @MainActor private func snapshot<V: View>(
        _ view: V,
        name: String,
        viewport: DeviceViewport,
        dark: Bool
    ) async throws {
        let insets = EdgeInsets(
            top: viewport.safeArea.top,
            leading: viewport.safeArea.left,
            bottom: viewport.safeArea.bottom,
            trailing: viewport.safeArea.right
        )
        let wrapped = view
            .safeAreaPadding(insets)
            .environment(\.colorScheme, dark ? .dark : .light)
            .environment(\.verticalSizeClass, viewport.verticalSizeClass == .compact ? .compact : .regular)
            .environment(\.horizontalSizeClass, viewport.horizontalSizeClass == .compact ? .compact : .regular)

        let host = UIHostingController(rootView: wrapped)
        host.safeAreaRegions = []
        host.overrideUserInterfaceStyle = dark ? .dark : .light
        host.traitOverrides.verticalSizeClass = viewport.verticalSizeClass
        host.traitOverrides.horizontalSizeClass = viewport.horizontalSizeClass

        let window = UIWindow(frame: CGRect(origin: .zero, size: viewport.size))
        window.overrideUserInterfaceStyle = dark ? .dark : .light
        window.rootViewController = host
        window.makeKeyAndVisible()
        defer { window.isHidden = true }

        host.view.frame = window.bounds
        host.view.setNeedsLayout()
        host.view.layoutIfNeeded()
        try await Task.sleep(for: .milliseconds(250))
        host.view.layoutIfNeeded()

        let format = UIGraphicsImageRendererFormat()
        format.scale = 2
        let image = UIGraphicsImageRenderer(bounds: host.view.bounds, format: format).image { _ in
            host.view.drawHierarchy(in: host.view.bounds, afterScreenUpdates: true)
        }
        XCTAssertEqual(image.size.width, viewport.size.width, accuracy: 1.0)
        XCTAssertEqual(image.size.height, viewport.size.height, accuracy: 1.0)

        let attachment = XCTAttachment(image: image)
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
    }
}
#endif
