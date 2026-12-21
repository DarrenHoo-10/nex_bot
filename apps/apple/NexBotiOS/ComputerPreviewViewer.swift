import SwiftUI
import UIKit
import NexClientKit

/// Full-screen read-only live viewer for a bot operating the user's computer (`WS /api/computer/stream`).
struct ComputerPreviewViewer: View {
    @State private var model: ComputerPreviewModel
    let onDismiss: () -> Void

    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.verticalSizeClass) private var verticalSizeClass
    @State private var chromeVisible = true
    @State private var autoHideTask: Task<Void, Never>?
    @State private var isPrivacyHidden = false

    init(
        workspace: WorkspaceStore,
        taskID: String,
        deviceID: String?,
        deviceName: String,
        devicePlatform: String? = nil,
        onDismiss: @escaping () -> Void
    ) {
        _model = State(initialValue: ComputerPreviewModel(
            workspace: workspace,
            taskID: taskID,
            deviceID: deviceID,
            deviceName: deviceName,
            devicePlatform: devicePlatform
        ))
        self.onDismiss = onDismiss
    }

    init(demo preset: ComputerPreviewDemoPreset, onDismiss: @escaping () -> Void = {}) {
        _model = State(initialValue: ComputerPreviewModel(demo: preset))
        self.onDismiss = onDismiss
    }

    private var isCompactHeight: Bool {
        model.forceCompactChrome || verticalSizeClass == .compact
    }

    private var keepsChromePinned: Bool {
        model.state.keepsChromePinned
    }

    private var showsChrome: Bool {
        !isCompactHeight || chromeVisible || keepsChromePinned
    }

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            stageLayer
            chromeOverlay
        }
        .statusBarHidden()
        .environment(\.colorScheme, .dark)
        .preferredColorScheme(.dark)
        .onAppear {
            if !model.isDemo {
                if scenePhase == .background || scenePhase == .inactive {
                    isPrivacyHidden = true
                } else {
                    isPrivacyHidden = false
                    model.connect()
                }
            }
            if isCompactHeight && !keepsChromePinned {
                scheduleAutoHide()
            }
        }
        .onDisappear {
            cancelAutoHide()
            model.disconnect(clearFrame: true)
        }
        .onChange(of: scenePhase) { _, phase in
            guard !model.isDemo else { return }
            switch phase {
            case .active:
                isPrivacyHidden = false
                if !model.state.isEnded { model.connect() }
            case .inactive:
                isPrivacyHidden = true
            case .background:
                isPrivacyHidden = true
                model.disconnect(clearFrame: true)
            @unknown default:
                isPrivacyHidden = true
            }
        }
        .onChange(of: isCompactHeight) { _, compact in
            if compact {
                chromeVisible = true
                if !keepsChromePinned { scheduleAutoHide() }
            } else {
                cancelAutoHide()
                chromeVisible = true
            }
        }
        // DEBUG `computer-stop`: same as tapping 「停止」 (fixture runs cannot tap the simulator).
        .debugCommand { name, _ in if name == "computer-stop" { triggerStop() } }
        .onChange(of: keepsChromePinned) { _, pinned in
            if pinned {
                cancelAutoHide()
                withAnimation(.easeInOut(duration: 0.2)) { chromeVisible = true }
            } else if isCompactHeight && chromeVisible {
                scheduleAutoHide()
            }
        }
    }

    // MARK: - Stage (Read-only frame + placeholder)

    static let frameHorizontalPadding: CGFloat = ComputerPreviewGeometry.defaultHorizontalPadding

    /// Computes the aspect-fit image rect inside `containerSize` after deducting `horizontalPadding` on both sides.
    static func fittedImageRect(
        containerSize: CGSize,
        imageSize: CGSize,
        horizontalPadding: CGFloat = frameHorizontalPadding
    ) -> CGRect {
        ComputerPreviewGeometry.fittedImageRect(
            containerSize: containerSize,
            imageSize: imageSize,
            horizontalPadding: horizontalPadding
        )
    }

    /// Maps normalized frame coordinates (0...1) into the container coordinate space using the fitted image rect.
    static func pointerPosition(x: Double, y: Double, in imageRect: CGRect) -> CGPoint {
        ComputerPreviewGeometry.pointerPosition(x: x, y: y, in: imageRect)
    }

    private var hidesFrameForPrivacy: Bool {
        isPrivacyHidden || model.state.isPrivacyProtected
    }

    private var stageLayer: some View {
        ZStack {
            if !hidesFrameForPrivacy, let image = model.frameImage {
                GeometryReader { geo in
                    let imageRect = Self.fittedImageRect(
                        containerSize: geo.size,
                        imageSize: image.size,
                        horizontalPadding: Self.frameHorizontalPadding
                    )
                    ZStack(alignment: .topLeading) {
                        let frameShape = RoundedRectangle(cornerRadius: 6, style: .continuous)
                        Image(uiImage: image)
                            .resizable()
                            .aspectRatio(contentMode: .fit)
                            .clipShape(frameShape)
                            .overlay {
                                frameShape.strokeBorder(.white.opacity(0.08), lineWidth: 1)
                            }
                            .transaction { $0.animation = nil }
                            .padding(.horizontal, Self.frameHorizontalPadding)
                            .frame(width: geo.size.width, height: geo.size.height, alignment: .center)

                        if !shouldDimFrame, let mark = model.state.pointerMark, imageRect.width > 0, imageRect.height > 0 {
                            let point = Self.pointerPosition(x: mark.x, y: mark.y, in: imageRect)
                            ComputerPointerMarkView(
                                mark: mark,
                                frozen: model.freezePointerMark,
                                currentTime: { model.currentTime() }
                            )
                            .id(mark.callId)
                            .position(point)
                            .transaction { $0.animation = nil }
                        }
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)

                if shouldDimFrame {
                    Color.black.opacity(0.6).ignoresSafeArea()
                    if let spec = placeholderSpec {
                        placeholderView(spec, showDetail: false)
                    }
                }
            } else if hidesFrameForPrivacy {
                Color.black.ignoresSafeArea()
                if !isPrivacyHidden, let spec = placeholderSpec {
                    placeholderView(spec, showDetail: true)
                }
            } else if let spec = placeholderSpec {
                placeholderView(spec, showDetail: true)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .contentShape(Rectangle())
        .onTapGesture {
            guard isCompactHeight, !keepsChromePinned else { return }
            withAnimation(.easeInOut(duration: 0.2)) {
                chromeVisible.toggle()
            }
            if chromeVisible {
                scheduleAutoHide()
            } else {
                cancelAutoHide()
            }
        }
    }

    private var shouldDimFrame: Bool {
        switch model.state.viewerStatus {
        case .paused, .ended, .unsupported: true
        default: false
        }
    }

    // MARK: - Top & Bottom Overlays

    private var chromeOverlay: some View {
        ZStack {
            // Top & bottom gradient backdrops ignore safe area and do not intercept touches
            VStack(spacing: 0) {
                LinearGradient(colors: [.black.opacity(0.7), .clear], startPoint: .top, endPoint: .bottom)
                    .frame(height: 120)
                Spacer(minLength: 0)
                LinearGradient(colors: [.clear, .black.opacity(0.75)], startPoint: .top, endPoint: .bottom)
                    .frame(height: 180)
            }
            .ignoresSafeArea()
            .allowsHitTesting(false)

            VStack(spacing: 0) {
                topBar
                Spacer(minLength: 0)
                bottomBar
            }
        }
        .opacity(showsChrome ? 1 : 0)
        .allowsHitTesting(showsChrome)
        .animation(.easeInOut(duration: 0.2), value: showsChrome)
    }

    private var topBar: some View {
        HStack(spacing: 12) {
            Button(action: dismissViewer) {
                Image(systemName: "xmark")
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(.white)
                    .frame(width: 36, height: 36)
                    .background(.black.opacity(0.55), in: Circle())
                    .overlay {
                        Circle().strokeBorder(.white.opacity(0.12), lineWidth: 1)
                    }
                    .contentShape(Circle())
            }
            .plainActionFeedback()
            .accessibilityLabel("关闭")

            VStack(alignment: .leading, spacing: 2) {
                Text(model.displayDeviceName)
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(.white)
                    .lineLimit(1)
                    .truncationMode(.tail)
                if let subtitle = model.state.windowSubtitle {
                    Text(subtitle)
                        .font(.system(size: 12))
                        .foregroundStyle(.white.opacity(0.7))
                        .lineLimit(1)
                        .truncationMode(.tail)
                }
            }
            .shadow(color: .black.opacity(0.45), radius: 2, y: 1)
            .frame(maxWidth: .infinity, alignment: .leading)

            statusCapsule
        }
        .padding(.horizontal, 16)
        .padding(.top, 8)
    }

    private var statusCapsule: some View {
        let badge = statusPillSpec
        return HStack(spacing: 6) {
            if badge.spinning {
                ProgressView()
                    .controlSize(.mini)
                    .tint(.white)
            } else {
                Circle()
                    .fill(badge.dotColor)
                    .frame(width: 7, height: 7)
            }
            Text(badge.label)
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(.white)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 5)
        .background(.black.opacity(0.55), in: Capsule())
        .fixedSize()
        .accessibilityElement(children: .combine)
    }

    private var bottomBar: some View {
        Group {
            if isCompactHeight {
                // Landscape: steps on the left, a fixed-width button on the right, so the picture stays visible.
                HStack(alignment: .bottom, spacing: 16) {
                    VStack(alignment: .leading, spacing: 8) {
                        if !model.state.steps.isEmpty {
                            stepsSection
                        }
                        stopErrorText
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    actionButton
                        .frame(width: 220)
                }
            } else {
                VStack(alignment: .leading, spacing: 12) {
                    if !model.state.steps.isEmpty {
                        stepsSection
                    }
                    stopErrorText
                    actionButton
                }
            }
        }
        .padding(.horizontal, 16)
        .padding(.bottom, 12)
    }

    @ViewBuilder
    private var stopErrorText: some View {
        if let error = model.stopError, !error.isEmpty {
            Text(error)
                .font(.system(size: 12))
                .foregroundStyle(Theme.danger)
                .lineLimit(2)
        }
    }

    private var stepsSection: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let latest = model.state.latestStep {
                HStack(alignment: .top, spacing: 8) {
                    stepIcon(latest.status, size: 14)
                        .frame(width: 16, height: 18, alignment: .center)
                    Text(latest.text)
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(.white)
                        .lineLimit(2)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            ForEach(model.state.earlierSteps.prefix(2)) { step in
                HStack(alignment: .center, spacing: 7) {
                    stepIcon(step.status, size: 12)
                        .frame(width: 16, height: 16, alignment: .center)
                    Text(step.text)
                        .font(.system(size: 13))
                        .foregroundStyle(.white.opacity(0.55))
                        .lineLimit(1)
                        .truncationMode(.tail)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder
    private func stepIcon(_ status: ComputerViewerStepStatus, size: CGFloat) -> some View {
        switch status {
        case .running:
            ProgressView()
                .controlSize(size >= 14 ? .small : .mini)
                .tint(.white)
                .scaleEffect(size >= 14 ? 0.78 : 0.72)
        case .done:
            Image(systemName: "checkmark.circle.fill")
                .font(.system(size: size, weight: .semibold))
                .foregroundStyle(Theme.success)
        case .failed:
            Image(systemName: "xmark.circle.fill")
                .font(.system(size: size, weight: .semibold))
                .foregroundStyle(Theme.danger)
        case .unknown:
            Image(systemName: "questionmark.circle")
                .font(.system(size: size, weight: .semibold))
                .foregroundStyle(Theme.approval)
        }
    }

    @ViewBuilder
    private var actionButton: some View {
        if model.state.isEnded {
            Button(action: dismissViewer) {
                Text("关闭")
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundStyle(.white)
                    .frame(maxWidth: .infinity)
                    .frame(height: 48)
                    .background(.white.opacity(0.16), in: Capsule())
                    .contentShape(Capsule())
            }
            .buttonStyle(ViewerCapsulePressStyle())
            .accessibilityLabel("关闭")
        } else {
            Button(action: triggerStop) {
                HStack(spacing: 8) {
                    if model.state.isStopping {
                        ProgressView()
                            .controlSize(.small)
                            .tint(Theme.onDanger)
                        Text(model.state.stopAccepted ? "已请求停止…" : "正在停止…")
                            .font(.system(size: 16, weight: .semibold))
                    } else {
                        Image(systemName: "stop.fill")
                            .font(.system(size: 13, weight: .semibold))
                        Text("停止")
                            .font(.system(size: 16, weight: .semibold))
                    }
                }
                .foregroundStyle(Theme.onDanger)
                .frame(maxWidth: .infinity)
                .frame(height: 48)
                .background(Theme.danger.opacity(model.state.isStopping ? 0.85 : 1), in: Capsule())
                .contentShape(Capsule())
            }
            .buttonStyle(ViewerCapsulePressStyle())
            .disabled(model.state.isStopping)
            .accessibilityLabel(model.state.stopAccepted ? "已请求停止" : (model.state.isStopping ? "正在停止" : "停止这次操作"))
        }
    }

    // MARK: - Placeholder & Status Mapping

    private struct StatusPillSpec {
        let spinning: Bool
        let dotColor: Color
        let label: String
    }

    private var statusPillSpec: StatusPillSpec {
        if model.state.showsReconnectingStatus {
            return StatusPillSpec(spinning: true, dotColor: .clear, label: "重连中")
        }
        switch model.state.viewerStatus {
        case .live:
            if model.isDelayed {
                return StatusPillSpec(spinning: false, dotColor: Theme.approval, label: "画面延迟")
            }
            return StatusPillSpec(spinning: false, dotColor: Theme.success, label: "实时")
        case .paused:
            return StatusPillSpec(spinning: false, dotColor: Theme.approval, label: "已暂停")
        case .unsupported:
            return StatusPillSpec(spinning: false, dotColor: .white.opacity(0.6), label: "不支持")
        case .ended:
            return StatusPillSpec(spinning: false, dotColor: .white.opacity(0.5), label: "已结束")
        case .waiting, nil:
            return StatusPillSpec(spinning: false, dotColor: .white.opacity(0.6), label: "等待画面")
        }
    }

    private struct PlaceholderSpec {
        let spinning: Bool
        let symbol: String?
        let title: String
        let detail: String?
    }

    private var placeholderSpec: PlaceholderSpec? {
        if model.state.isInitialConnecting {
            return PlaceholderSpec(spinning: true, symbol: nil, title: "正在连接画面…", detail: nil)
        }
        switch model.state.viewerStatus {
        case .live:
            if model.frameImage == nil {
                return PlaceholderSpec(
                    spinning: false,
                    symbol: "rectangle.dashed",
                    title: "等待 bot 选中窗口",
                    detail: "bot 开始操作某个窗口后，这里会显示它的实时画面。"
                )
            }
            return nil
        case .waiting, nil:
            return PlaceholderSpec(
                spinning: false,
                symbol: "rectangle.dashed",
                title: "等待 bot 选中窗口",
                detail: "bot 开始操作某个窗口后，这里会显示它的实时画面。"
            )
        case .paused:
            let reason = model.state.pauseReason ?? .noWindow
            let copy = ComputerPreviewState.placeholderCopy(for: reason, platform: model.state.devicePlatform)
            let symbol: String = switch reason {
            case .screenLocked: "lock.fill"
            case .windowHidden: "eye.slash"
            case .windowGone: "macwindow"
            case .desktopScope: "display"
            case .permission, .captureFailed: "exclamationmark.triangle"
            case .noWindow: "rectangle.dashed"
            }
            return PlaceholderSpec(spinning: false, symbol: symbol, title: copy.title, detail: copy.detail)
        case .unsupported:
            let copy = ComputerPreviewState.unsupportedCopy(platform: model.state.devicePlatform)
            return PlaceholderSpec(
                spinning: false,
                symbol: "display.trianglebadge.exclamationmark",
                title: copy.title,
                detail: copy.detail
            )
        case .ended:
            switch model.state.endReason {
            case .cancelled:
                return PlaceholderSpec(spinning: false, symbol: "stop.circle", title: "已停止", detail: nil)
            case .failed:
                return PlaceholderSpec(spinning: false, symbol: "exclamationmark.triangle", title: "任务出错已结束", detail: nil)
            case .deviceOffline:
                return PlaceholderSpec(spinning: false, symbol: "wifi.slash", title: "设备已离线", detail: nil)
            case .sessionLost:
                return PlaceholderSpec(spinning: false, symbol: "person.crop.circle.badge.xmark", title: "登录已失效", detail: nil)
            case .notFound:
                return PlaceholderSpec(spinning: false, symbol: "questionmark.circle", title: "找不到这个任务", detail: nil)
            case .finished, nil:
                return PlaceholderSpec(spinning: false, symbol: "checkmark.circle", title: "操作已结束", detail: nil)
            }
        }
    }

    private func placeholderView(_ spec: PlaceholderSpec, showDetail: Bool) -> some View {
        VStack(spacing: 12) {
            if spec.spinning {
                ProgressView()
                    .controlSize(.large)
                    .tint(.white)
            } else if let symbol = spec.symbol {
                Image(systemName: symbol)
                    .font(.system(size: 34))
                    .foregroundStyle(.white.opacity(0.5))
            }
            Text(spec.title)
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(.white)
                .multilineTextAlignment(.center)
                .frame(maxWidth: 280)
            if showDetail, let detail = spec.detail {
                Text(detail)
                    .font(.system(size: 13))
                    .foregroundStyle(.white.opacity(0.6))
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: 280)
            }
        }
        .padding(.horizontal, 24)
    }

    // MARK: - Actions & Landscape Auto-Hide

    private func dismissViewer() {
        cancelAutoHide()
        model.disconnect(clearFrame: true)
        onDismiss()
    }

    private func triggerStop() {
        cancelAutoHide()
        chromeVisible = true
        model.requestStop()
    }

    private func cancelAutoHide() {
        autoHideTask?.cancel()
        autoHideTask = nil
    }

    private func scheduleAutoHide() {
        cancelAutoHide()
        guard isCompactHeight, !keepsChromePinned else { return }
        autoHideTask = Task {
            try? await Task.sleep(for: .seconds(4))
            guard !Task.isCancelled else { return }
            await MainActor.run {
                guard isCompactHeight, !keepsChromePinned else { return }
                withAnimation(.easeInOut(duration: 0.2)) {
                    chromeVisible = false
                }
            }
        }
    }
}

private struct ViewerCapsulePressStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .opacity(configuration.isPressed ? 0.85 : 1)
    }
}
