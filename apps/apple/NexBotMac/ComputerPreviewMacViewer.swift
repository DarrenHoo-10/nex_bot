import SwiftUI
import AppKit
import NexClientKit

/// Presentation item for opening the live computer-preview sheet from `ConversationView`.
struct ComputerPreviewMacTarget: Identifiable, Equatable {
    let taskID: String
    let deviceID: String
    let deviceName: String
    let devicePlatform: String?
    var id: String { taskID }
}

/// Read-only live viewer sheet for a bot operating a computer (`WS /api/computer/stream`).
struct ComputerPreviewMacViewer: View {
    @State private var model: ComputerPreviewMacModel
    let onDismiss: () -> Void

    @Environment(\.scenePhase) private var scenePhase
    @State private var isPrivacyHidden = false

    private static let frameHorizontalPadding: CGFloat = 12

    init(
        workspace: WorkspaceStore,
        taskID: String,
        deviceID: String,
        deviceName: String,
        devicePlatform: String? = nil,
        onDismiss: @escaping () -> Void
    ) {
        _model = State(initialValue: ComputerPreviewMacModel(
            workspace: workspace,
            taskID: taskID,
            deviceID: deviceID,
            deviceName: deviceName,
            devicePlatform: devicePlatform
        ))
        self.onDismiss = onDismiss
    }

    private var hidesFrameForPrivacy: Bool {
        isPrivacyHidden || model.state.isPrivacyProtected
    }

    private var shouldDimFrame: Bool {
        switch model.state.viewerStatus {
        case .paused, .ended, .unsupported: true
        default: false
        }
    }

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            VStack(spacing: 0) {
                topBar
                stageLayer
                bottomBar
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .environment(\.colorScheme, .dark)
        .preferredColorScheme(.dark)
        .onAppear {
            if scenePhase == .background {
                isPrivacyHidden = true
            } else {
                isPrivacyHidden = false
                model.connect()
            }
        }
        .onDisappear {
            model.disconnect(clearFrame: true)
        }
        .onChange(of: scenePhase) { _, phase in
            // Keep watching while inactive on macOS (e.g. clicking another window); only hide/disconnect in background.
            switch phase {
            case .active:
                isPrivacyHidden = false
                if !model.state.isEnded { model.connect() }
            case .background:
                isPrivacyHidden = true
                model.disconnect(clearFrame: true)
            default:
                break
            }
        }
        .onExitCommand { dismissViewer() }
    }

    private var topBar: some View {
        HStack(spacing: 12) {
            Button(action: dismissViewer) {
                Image(systemName: "xmark")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(.white)
                    .frame(width: 30, height: 30)
                    .background(.white.opacity(0.12), in: Circle())
                    .overlay {
                        Circle().strokeBorder(.white.opacity(0.12), lineWidth: 1)
                    }
                    .contentShape(Circle())
            }
            .buttonStyle(TonePressStyle(.icon))
            .focusEffectDisabled()
            .help("关闭")
            .accessibilityLabel("关闭")

            VStack(alignment: .leading, spacing: 2) {
                Text(model.displayDeviceName)
                    .font(.system(size: 14, weight: .semibold))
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
            .frame(maxWidth: .infinity, alignment: .leading)

            statusCapsule
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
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
        .background(.white.opacity(0.12), in: Capsule())
        .fixedSize()
        .accessibilityElement(children: .combine)
    }

    private var stageLayer: some View {
        ZStack {
            if !hidesFrameForPrivacy, let image = model.frameImage {
                GeometryReader { geo in
                    let imageRect = ComputerPreviewGeometry.fittedImageRect(
                        containerSize: geo.size,
                        imageSize: image.size,
                        horizontalPadding: Self.frameHorizontalPadding
                    )
                    ZStack(alignment: .topLeading) {
                        let frameShape = RoundedRectangle(cornerRadius: 6, style: .continuous)
                        Image(nsImage: image)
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
                            let point = ComputerPreviewGeometry.pointerPosition(x: mark.x, y: mark.y, in: imageRect)
                            ComputerPointerMarkView(
                                mark: mark,
                                frozen: false,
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
                    Color.black.opacity(0.6)
                    if let spec = placeholderSpec {
                        placeholderView(spec, showDetail: false)
                    }
                }
            } else if hidesFrameForPrivacy {
                Color.black
                if !isPrivacyHidden, let spec = placeholderSpec {
                    placeholderView(spec, showDetail: true)
                }
            } else if let spec = placeholderSpec {
                placeholderView(spec, showDetail: true)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var bottomBar: some View {
        HStack(alignment: .bottom, spacing: 16) {
            VStack(alignment: .leading, spacing: 6) {
                if !model.state.steps.isEmpty {
                    stepsSection
                }
                if let error = model.stopError, !error.isEmpty {
                    Text(error)
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.danger)
                        .lineLimit(2)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            actionButton
                .frame(width: 148)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
    }

    private var stepsSection: some View {
        VStack(alignment: .leading, spacing: 5) {
            if let latest = model.state.latestStep {
                HStack(alignment: .top, spacing: 8) {
                    stepIcon(latest.status, size: 13)
                        .frame(width: 16, height: 17, alignment: .center)
                    Text(latest.text)
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(.white)
                        .lineLimit(2)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            ForEach(model.state.earlierSteps.prefix(2)) { step in
                HStack(alignment: .center, spacing: 7) {
                    stepIcon(step.status, size: 11)
                        .frame(width: 16, height: 15, alignment: .center)
                    Text(step.text)
                        .font(.system(size: 12))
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
                .controlSize(.mini)
                .tint(.white)
                .scaleEffect(size >= 13 ? 0.78 : 0.7)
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
                    .font(.system(size: 13.5, weight: .semibold))
                    .foregroundStyle(.white)
                    .frame(maxWidth: .infinity)
                    .frame(height: 36)
                    .background(.white.opacity(0.16), in: Capsule())
                    .contentShape(Capsule())
            }
            .buttonStyle(MacViewerCapsulePressStyle())
            .focusEffectDisabled()
            .accessibilityLabel("关闭")
        } else {
            Button(action: { model.requestStop() }) {
                HStack(spacing: 6) {
                    if model.state.isStopping {
                        ProgressView()
                            .controlSize(.mini)
                            .tint(Theme.onDanger)
                        Text(model.state.stopAccepted ? "已请求停止…" : "正在停止…")
                            .font(.system(size: 13.5, weight: .semibold))
                    } else {
                        Image(systemName: "stop.fill")
                            .font(.system(size: 11, weight: .semibold))
                        Text("停止")
                            .font(.system(size: 13.5, weight: .semibold))
                    }
                }
                .foregroundStyle(Theme.onDanger)
                .frame(maxWidth: .infinity)
                .frame(height: 36)
                .background(Theme.danger.opacity(model.state.isStopping ? 0.85 : 1), in: Capsule())
                .contentShape(Capsule())
            }
            .buttonStyle(MacViewerCapsulePressStyle())
            .focusEffectDisabled()
            .disabled(model.state.isStopping)
            .accessibilityLabel(model.state.stopAccepted ? "已请求停止" : (model.state.isStopping ? "正在停止" : "停止这次操作"))
        }
    }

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
                .frame(maxWidth: 320)
            if showDetail, let detail = spec.detail {
                Text(detail)
                    .font(.system(size: 13))
                    .foregroundStyle(.white.opacity(0.6))
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: 320)
            }
        }
        .padding(.horizontal, 24)
    }

    private func dismissViewer() {
        model.disconnect(clearFrame: true)
        onDismiss()
    }
}

private struct MacViewerCapsulePressStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .opacity(configuration.isPressed ? 0.85 : 1)
    }
}
