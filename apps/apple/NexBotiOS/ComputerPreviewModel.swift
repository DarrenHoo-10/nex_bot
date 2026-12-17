import SwiftUI
import UIKit
import Observation
import NexClientKit

/// Presentation item for opening the full-screen computer preview viewer from `ChatView`.
struct ComputerPreviewSessionTarget: Identifiable, Equatable {
    enum Mode: Equatable {
        case live(taskID: String, deviceID: String?, deviceName: String, devicePlatform: String? = nil)
        case demo(ComputerPreviewDemoPreset)
    }

    let id: String
    let mode: Mode

    static func live(taskID: String, deviceID: String?, deviceName: String, devicePlatform: String? = nil) -> Self {
        Self(
            id: "live:\(taskID)",
            mode: .live(taskID: taskID, deviceID: deviceID, deviceName: deviceName, devicePlatform: devicePlatform)
        )
    }

    static func demo(_ preset: ComputerPreviewDemoPreset) -> Self {
        Self(id: "demo:\(preset.rawValue):\(UUID().uuidString)", mode: .demo(preset))
    }
}

/// Local demo presets used by DEBUG `computer-demo <state>` and RenderiOS snapshot tests.
enum ComputerPreviewDemoPreset: String, CaseIterable, Equatable, Sendable {
    case live
    case connecting
    case waiting
    case locked
    case pausedWithFrame = "paused-frame"
    case unsupported
    case ended
    case stopping
    case landscape
    case delayed
    case pointer

    static func fromCommandArgument(_ raw: String) -> ComputerPreviewDemoPreset {
        let key = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        switch key {
        case "", "live": return .live
        case "connecting": return .connecting
        case "waiting": return .waiting
        case "locked": return .locked
        case "paused-frame", "paused_frame", "paused": return .pausedWithFrame
        case "unsupported": return .unsupported
        case "ended": return .ended
        case "stopping": return .stopping
        case "landscape": return .landscape
        case "delayed": return .delayed
        case "pointer": return .pointer
        default: return .live
        }
    }
}

/// Drives the full-screen computer-preview viewer from either a live `ComputerPreviewStream` or a local demo preset.
@MainActor @Observable
final class ComputerPreviewModel {
    private(set) var state: ComputerPreviewState
    private(set) var frameImage: UIImage?
    private(set) var isDelayed = false
    var stopError: String? { state.stopError }
    let isDemo: Bool
    let forceCompactChrome: Bool
    let freezePointerMark: Bool

    private static let stopRequestTimeoutSeconds = 10.0
    private static let stopConfirmTimeoutSeconds = 8.0

    @ObservationIgnored private let workspace: WorkspaceStore?
    @ObservationIgnored private var stream: ComputerPreviewStream?
    @ObservationIgnored private var eventTask: Task<Void, Never>?
    @ObservationIgnored private var stallTask: Task<Void, Never>?
    @ObservationIgnored private var resyncTask: Task<Void, Never>?
    @ObservationIgnored private var stopWatchTask: Task<Void, Never>?
    @ObservationIgnored private var stopConfirmTask: Task<Void, Never>?
    @ObservationIgnored private var stopAttemptID: UInt64 = 0
    @ObservationIgnored private var isDisconnected = false
    @ObservationIgnored private var decoder: LatestFrameDecoder<UIImage>?
    @ObservationIgnored private var decoderGeneration: UInt64 = 0
    @ObservationIgnored private var resyncBackoff = ComputerPreviewResyncBackoff()
    @ObservationIgnored private let now: @Sendable () -> Double

    init(
        workspace: WorkspaceStore,
        taskID: String,
        deviceID: String?,
        deviceName: String,
        devicePlatform: String? = nil,
        now: @escaping @Sendable () -> Double = { ComputerPreviewStream.monotonicNow() }
    ) {
        self.workspace = workspace
        self.isDemo = false
        self.forceCompactChrome = false
        self.freezePointerMark = false
        self.now = now
        self.state = ComputerPreviewState(
            taskId: taskID,
            deviceId: deviceID,
            deviceName: deviceName,
            devicePlatform: devicePlatform,
            linkPhase: .connecting
        )
    }

    init(
        demo preset: ComputerPreviewDemoPreset,
        now: @escaping @Sendable () -> Double = { ComputerPreviewStream.monotonicNow() }
    ) {
        self.workspace = nil
        self.isDemo = true
        self.forceCompactChrome = (preset == .landscape)
        self.freezePointerMark = (preset == .pointer)
        self.now = now
        let built = Self.makeDemo(preset: preset, now: now())
        self.state = built.state
        self.frameImage = built.image
        self.isDelayed = built.delayed
    }

    func currentTime() -> Double {
        now()
    }

    var displayDeviceName: String {
        let name = state.deviceName?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return name.isEmpty ? "电脑" : name
    }

    func connect() {
        guard !isDemo, !state.isEnded, stream == nil, let workspace else { return }
        isDisconnected = false
        state.stopError = nil
        let taskID = state.taskId
        state.apply(linkPhase: .connecting, now: now())
        isDelayed = false

        let newStream = ComputerPreviewStream(
            client: { @MainActor in workspace.client },
            taskID: taskID,
            shouldReconnect: { @MainActor [weak self, weak workspace] in
                guard let self, !self.state.isEnded else { return false }
                guard let task = workspace?.state?.tasks.first(where: { $0.id == taskID }) else { return true }
                if !task.isUnfinished || ["succeeded", "failed", "cancelled"].contains(task.status) {
                    let reason: ComputerViewerEndReason = switch task.status {
                    case "cancelled": .cancelled
                    case "failed": .failed
                    default: .finished
                    }
                    self.state.apply(.state(ComputerViewerStateMessage(
                        taskId: taskID,
                        status: .ended,
                        reason: reason.rawValue
                    )), now: self.now())
                    self.isDelayed = false
                    return false
                }
                return true
            }
        )
        stream = newStream

        resetDecoder()

        eventTask = Task { [weak self] in
            for await event in newStream.events {
                guard let self, !Task.isCancelled else { break }
                self.handle(event)
            }
        }
        stallTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(1))
                guard let self, !Task.isCancelled else { break }
                self.refreshDelay()
            }
        }
        if let pendingStop = ComputerPreviewStopCoordinator.shared.inFlightTask(for: taskID) {
            state.isStopping = true
            state.stopAccepted = false
            state.stopError = nil
            watchStopRequest(pendingStop, workspace: workspace)
        }
        Task { await newStream.start() }
    }

    func disconnect(clearFrame: Bool = false) {
        guard !isDemo else { return }
        isDisconnected = true
        eventTask?.cancel()
        eventTask = nil
        stallTask?.cancel()
        stallTask = nil
        cancelResync()
        let hadStopWatch = stopWatchTask != nil || stopConfirmTask != nil
        cancelStopWatchers()
        decoderGeneration &+= 1
        decoder?.cancel()
        decoder = nil
        let activeStream = stream
        stream = nil
        if let activeStream {
            Task { await activeStream.finish() }
        }
        if clearFrame {
            frameImage = nil
            state.clearFrame()
        }
        if hadStopWatch, !state.isEnded {
            state.isStopping = false
            state.stopAccepted = false
        }
        if !state.isEnded {
            state.apply(linkPhase: .idle, now: now())
        }
        isDelayed = false
    }

    func requestStop() {
        guard !isDemo, !isDisconnected, !state.isEnded, !state.isStopping, let workspace else { return }
        state.isStopping = true
        state.stopAccepted = false
        state.stopError = nil
        let taskID = state.taskId
        let stopRequest = ComputerPreviewStopCoordinator.shared.enqueue(taskID: taskID) { @MainActor in
            try await workspace.cancelTask(taskID)
        }
        watchStopRequest(stopRequest, workspace: workspace)
    }

    private func cancelStopWatchers() {
        stopAttemptID &+= 1
        stopWatchTask?.cancel()
        stopWatchTask = nil
        stopConfirmTask?.cancel()
        stopConfirmTask = nil
    }

    private func watchStopRequest(
        _ stopRequest: Task<Result<Void, Error>, Never>,
        workspace: WorkspaceStore
    ) {
        cancelStopWatchers()
        let attemptID = stopAttemptID
        let requestTimeout = Self.stopRequestTimeoutSeconds

        stopWatchTask = Task { @MainActor [weak self] in
            defer {
                if let self, self.stopAttemptID == attemptID {
                    self.stopWatchTask = nil
                }
            }
            do {
                try await Task.sleep(for: .seconds(requestTimeout))
            } catch {
                return
            }
            guard let self,
                  !Task.isCancelled,
                  !self.isDisconnected,
                  !self.state.isEnded,
                  self.stopAttemptID == attemptID else { return }
            await self.checkAndReconcileStopStatus(workspace: workspace, accepted: false)
        }

        // Observe completion without awaiting inside a task group so timeout/disconnect never blocks or cancels the HTTP request.
        Task { @MainActor [weak self] in
            let result = await stopRequest.value
            guard let self,
                  !self.isDisconnected,
                  !self.state.isEnded,
                  self.stopAttemptID == attemptID else { return }
            self.handleStopRequestResult(result, workspace: workspace)
        }
    }

    private func handleStopRequestResult(_ result: Result<Void, Error>, workspace: WorkspaceStore) {
        cancelStopWatchers()
        switch result {
        case .success:
            state.isStopping = true
            state.stopAccepted = true
            state.stopError = nil
            startStopConfirmTask(workspace: workspace)
        case .failure(let error):
            state.isStopping = false
            state.stopAccepted = false
            state.stopError = (error as? CoreError)?.message ?? error.localizedDescription
        }
    }

    private func startStopConfirmTask(workspace: WorkspaceStore) {
        stopConfirmTask?.cancel()
        let confirmTimeout = Self.stopConfirmTimeoutSeconds
        let attemptID = stopAttemptID
        stopConfirmTask = Task { @MainActor [weak self] in
            defer {
                if let self, self.stopAttemptID == attemptID {
                    self.stopConfirmTask = nil
                }
            }
            do {
                try await Task.sleep(for: .seconds(confirmTimeout))
            } catch {
                return
            }
            guard let self,
                  !Task.isCancelled,
                  !self.isDisconnected,
                  !self.state.isEnded,
                  self.stopAttemptID == attemptID else { return }
            await self.checkAndReconcileStopStatus(workspace: workspace, accepted: true)
        }
    }

    private func checkAndReconcileStopStatus(workspace: WorkspaceStore, accepted: Bool) async {
        _ = await workspace.refresh()
        guard !Task.isCancelled, !isDisconnected, !state.isEnded else { return }
        let taskID = state.taskId
        if let task = workspace.state?.tasks.first(where: { $0.id == taskID }),
           !task.isUnfinished || ["succeeded", "failed", "cancelled"].contains(task.status) {
            let reason: ComputerViewerEndReason = switch task.status {
            case "cancelled": .cancelled
            case "failed": .failed
            default: .finished
            }
            state.apply(.state(ComputerViewerStateMessage(
                taskId: taskID,
                status: .ended,
                reason: reason.rawValue
            )), now: now())
            isDelayed = false
            disconnect()
            return
        }
        state.isStopping = false
        state.stopAccepted = false
        state.stopError = accepted
            ? "已发送停止请求，设备尚未确认停止，可重试。"
            : "停止请求超时，请重试"
    }

    private func makeDecoder(generation: UInt64) -> LatestFrameDecoder<UIImage> {
        LatestFrameDecoder<UIImage>(
            decode: { frame in
                guard let raw = UIImage(data: frame.jpeg) else { return nil }
                return raw.preparingForDisplay() ?? raw
            },
            onDecoded: { [weak self] decoded in
                Task { @MainActor [weak self] in
                    guard let self,
                          self.decoderGeneration == generation,
                          self.state.canAcceptDecodedFrame(deviceID: decoded.deviceID),
                          self.decoder?.commit(decoded) == true else { return }
                    self.frameImage = decoded.image
                    self.state.apply(frame: decoded.frame, now: self.now())
                    self.isDelayed = false
                    self.cancelResync()
                }
            },
            onDecodeFailed: { [weak self] in
                Task { @MainActor [weak self] in
                    guard let self, self.decoderGeneration == generation else { return }
                    self.handleDecodeFailure()
                }
            }
        )
    }

    private func resetDecoder() {
        decoderGeneration &+= 1
        decoder?.cancel()
        decoder = state.isEnded ? nil : makeDecoder(generation: decoderGeneration)
    }

    private func cancelResync() {
        resyncTask?.cancel()
        resyncTask = nil
        resyncBackoff.reset()
    }

    private func handleDecodeFailure() {
        guard !isDisconnected, state.viewerStatus == .live else { return }
        frameImage = nil
        state.clearFrame()
        switch resyncBackoff.recordFailure(now: now()) {
        case .sendNow:
            resyncTask?.cancel()
            resyncTask = nil
            if let activeStream = stream {
                Task { await activeStream.requestResync() }
            }
        case .scheduleAfter(let remaining):
            guard resyncTask == nil else { return }
            resyncTask = Task { @MainActor [weak self] in
                do {
                    try await Task.sleep(for: .seconds(remaining))
                } catch {
                    return
                }
                guard let self, !Task.isCancelled else { return }
                guard !self.isDisconnected,
                      !self.state.isEnded,
                      self.state.viewerStatus == .live,
                      self.resyncBackoff.resyncPending else {
                    self.resyncTask = nil
                    self.resyncBackoff.reset()
                    return
                }
                self.resyncTask = nil
                guard self.resyncBackoff.consumePendingResync(now: self.now()) else { return }
                await self.stream?.requestResync()
            }
        case .alreadyScheduled:
            break
        }
    }

    private func handle(_ event: ComputerPreviewStream.Event) {
        let at = now()
        switch event {
        case .link(let phase):
            state.apply(linkPhase: phase, now: at)
            if phase == .closed(code: ComputerPreviewStream.unauthorizedCode)
                || (state.isEnded && state.endReason == .sessionLost) {
                cancelResync()
                frameImage = nil
                state.stopError = nil
                isDelayed = false
                disconnect(clearFrame: true)
            } else if phase == .closed(code: ComputerPreviewStream.tryAgainCode)
                || phase == .closed(code: ComputerPreviewStream.overflowCode) {
                frameImage = nil
                if !state.isEnded {
                    resetDecoder()
                    refreshDelay()
                }
            } else if state.isEnded {
                isDelayed = false
                disconnect()
            } else {
                refreshDelay()
            }
        case .message(let message):
            var clearsFrame = false
            var cancelsDecode = false
            if case .state(let msg) = message {
                let incomingDeviceId = msg.deviceId.flatMap { $0.isEmpty ? nil : $0 }
                let deviceChanged = incomingDeviceId != nil && state.deviceId != nil && incomingDeviceId != state.deviceId
                let isSessionLost = msg.status == .ended && msg.endReason == .sessionLost
                let isPrivacyPause = msg.status == .paused
                    && (msg.pauseReason == .screenLocked || msg.pauseReason == .permission)
                clearsFrame = deviceChanged || msg.status == .waiting || msg.status == .unsupported || isSessionLost || isPrivacyPause
                cancelsDecode = clearsFrame || msg.status == .paused || msg.status == .ended
            }
            state.apply(message, now: at)
            if clearsFrame {
                frameImage = nil
                if !state.isEnded {
                    resetDecoder()
                }
            }
            if state.isEnded {
                cancelStopWatchers()
                cancelResync()
                state.stopError = nil
                isDelayed = false
                disconnect(clearFrame: clearsFrame)
            } else {
                if cancelsDecode && !clearsFrame {
                    resetDecoder()
                }
                refreshDelay()
            }
        case .frame(let frame):
            guard state.viewerStatus == .live else { return }
            // Mark activity immediately on receipt so decode latency never triggers a false stall.
            state.lastActivityAt = at
            isDelayed = false
            decoder?.enqueue(frame, deviceID: state.deviceId)
        case .frameInvalid:
            handleDecodeFailure()
        }
    }

    private func refreshDelay() {
        let next = state.isDelayed(now: now())
        if next != isDelayed {
            isDelayed = next
        }
    }

    // MARK: - Demo & Snapshot Presets

    private static func makeDemo(preset: ComputerPreviewDemoPreset, now: Double) -> (state: ComputerPreviewState, image: UIImage?, delayed: Bool) {
        let device = "Fan 的 Mac mini"
        let sampleSteps = [
            ComputerViewerStep(callId: "c3", text: "点击按钮「提交评论」", status: .running, at: 300),
            ComputerViewerStep(callId: "c2", text: "输入文本「已确认 PR 改动，可以合并」", status: .done, at: 200),
            ComputerViewerStep(callId: "c1", text: "滚动页面至底部评论输入框", status: .done, at: 100),
        ]
        switch preset {
        case .live, .landscape:
            return (
                ComputerPreviewState(
                    taskId: "demo-live",
                    deviceId: "dev-mac-mini",
                    deviceName: device,
                    app: "Safari",
                    title: "Pull Request #418 · nexbot",
                    linkPhase: .open,
                    viewerStatus: .live,
                    steps: sampleSteps,
                    hasFrame: true,
                    lastActivityAt: now
                ),
                ComputerPreviewMockImage.windowImage(),
                false
            )
        case .delayed:
            return (
                ComputerPreviewState(
                    taskId: "demo-delayed",
                    deviceId: "dev-mac-mini",
                    deviceName: device,
                    app: "Safari",
                    title: "Pull Request #418 · nexbot",
                    linkPhase: .open,
                    viewerStatus: .live,
                    steps: sampleSteps,
                    hasFrame: true,
                    lastActivityAt: now - 10
                ),
                ComputerPreviewMockImage.windowImage(),
                true
            )
        case .connecting:
            return (
                ComputerPreviewState(
                    taskId: "demo-connecting",
                    deviceId: "dev-mac-mini",
                    deviceName: device,
                    linkPhase: .connecting,
                    viewerStatus: nil
                ),
                nil,
                false
            )
        case .waiting:
            return (
                ComputerPreviewState(
                    taskId: "demo-waiting",
                    deviceId: "dev-mac-mini",
                    deviceName: device,
                    linkPhase: .open,
                    viewerStatus: .waiting
                ),
                nil,
                false
            )
        case .locked:
            return (
                ComputerPreviewState(
                    taskId: "demo-locked",
                    deviceId: "dev-mac-mini",
                    deviceName: device,
                    devicePlatform: "macos",
                    linkPhase: .open,
                    viewerStatus: .paused,
                    reason: ComputerPreviewPauseReason.screenLocked.rawValue
                ),
                nil,
                false
            )
        case .pausedWithFrame:
            return (
                ComputerPreviewState(
                    taskId: "demo-paused-frame",
                    deviceId: "dev-mac-mini",
                    deviceName: device,
                    app: "Safari",
                    title: "Pull Request #418 · nexbot",
                    linkPhase: .open,
                    viewerStatus: .paused,
                    reason: ComputerPreviewPauseReason.windowHidden.rawValue,
                    steps: Array(sampleSteps.dropFirst()),
                    hasFrame: true,
                    lastActivityAt: now
                ),
                ComputerPreviewMockImage.windowImage(),
                false
            )
        case .unsupported:
            return (
                ComputerPreviewState(
                    taskId: "demo-unsupported",
                    deviceId: "dev-mac-mini",
                    deviceName: device,
                    devicePlatform: "macos",
                    linkPhase: .open,
                    viewerStatus: .unsupported
                ),
                nil,
                false
            )
        case .ended:
            return (
                ComputerPreviewState(
                    taskId: "demo-ended",
                    deviceId: "dev-mac-mini",
                    deviceName: device,
                    app: "Safari",
                    title: "Pull Request #418 · nexbot",
                    linkPhase: .open,
                    viewerStatus: .ended,
                    reason: ComputerViewerEndReason.cancelled.rawValue,
                    steps: [
                        ComputerViewerStep(callId: "c3", text: "点击按钮「提交评论」", status: .unknown, at: 300),
                        ComputerViewerStep(callId: "c2", text: "输入文本「已确认 PR 改动，可以合并」", status: .done, at: 200),
                        ComputerViewerStep(callId: "c1", text: "滚动页面至底部评论输入框", status: .done, at: 100),
                    ],
                    hasFrame: true,
                    lastActivityAt: now
                ),
                ComputerPreviewMockImage.windowImage(),
                false
            )
        case .stopping:
            return (
                ComputerPreviewState(
                    taskId: "demo-stopping",
                    deviceId: "dev-mac-mini",
                    deviceName: device,
                    app: "Safari",
                    title: "Pull Request #418 · nexbot",
                    linkPhase: .open,
                    viewerStatus: .live,
                    steps: sampleSteps,
                    hasFrame: true,
                    lastActivityAt: now,
                    isStopping: true
                ),
                ComputerPreviewMockImage.windowImage(),
                false
            )
        case .pointer:
            let pointer = ComputerPreviewMockImage.approveButtonPointer
            let pointerSteps = [
                ComputerViewerStep(callId: "c3", text: "点击按钮「通过审批」", status: .done, at: 300, pointer: pointer),
                ComputerViewerStep(callId: "c2", text: "输入文本「已确认 PR 改动，可以合并」", status: .done, at: 200),
                ComputerViewerStep(callId: "c1", text: "滚动页面至顶部检查项", status: .done, at: 100),
            ]
            return (
                ComputerPreviewState(
                    taskId: "demo-pointer",
                    deviceId: "dev-mac-mini",
                    deviceName: device,
                    app: "Safari",
                    title: "Pull Request #418 · nexbot",
                    linkPhase: .open,
                    viewerStatus: .live,
                    steps: pointerSteps,
                    hasFrame: true,
                    lastActivityAt: now,
                    pointerMark: ComputerPointerMark(
                        x: pointer.x,
                        y: pointer.y,
                        callId: "c3",
                        receivedAt: now
                    )
                ),
                ComputerPreviewMockImage.windowImage(),
                false
            )
        }
    }
}

/// Renders a 640×420 synthetic macOS window frame with `UIGraphicsImageRenderer` for DEBUG demos and snapshot tests.
enum ComputerPreviewMockImage {
    static let imageSize = CGSize(width: 640, height: 420)
    /// Prominent action button in the main PR card, unobstructed in both portrait and landscape viewports.
    static let approveButtonRect = CGRect(x: 516, y: 94, width: 88, height: 28)
    static let approveButtonPointer = ComputerViewerPointer(
        x: Double(approveButtonRect.midX / imageSize.width),
        y: Double(approveButtonRect.midY / imageSize.height)
    )

    static func windowImage() -> UIImage {
        let size = imageSize
        let format = UIGraphicsImageRendererFormat()
        format.scale = 2
        format.opaque = true
        let renderer = UIGraphicsImageRenderer(size: size, format: format)
        return renderer.image { ctx in
            let cg = ctx.cgContext

            // Base window surface
            UIColor(red: 0.96, green: 0.97, blue: 0.99, alpha: 1).setFill()
            cg.fill(CGRect(origin: .zero, size: size))

            // macOS titlebar
            let titleRect = CGRect(x: 0, y: 0, width: size.width, height: 38)
            UIColor(red: 0.92, green: 0.94, blue: 0.97, alpha: 1).setFill()
            cg.fill(titleRect)
            UIColor(red: 0.82, green: 0.86, blue: 0.92, alpha: 1).setFill()
            cg.fill(CGRect(x: 0, y: 37.5, width: size.width, height: 0.5))

            // Traffic lights
            let dots: [(CGFloat, UIColor)] = [
                (16, UIColor(red: 1.0, green: 0.37, blue: 0.34, alpha: 1)),
                (34, UIColor(red: 1.0, green: 0.74, blue: 0.18, alpha: 1)),
                (52, UIColor(red: 0.15, green: 0.79, blue: 0.25, alpha: 1)),
            ]
            for (x, color) in dots {
                color.setFill()
                cg.fillEllipse(in: CGRect(x: x, y: 13, width: 12, height: 12))
            }

            // Address bar pill
            let addressRect = CGRect(x: 170, y: 7, width: 300, height: 24)
            UIColor.white.setFill()
            UIBezierPath(roundedRect: addressRect, cornerRadius: 6).fill()
            let addrAttrs: [NSAttributedString.Key: Any] = [
                .font: UIFont.systemFont(ofSize: 11, weight: .medium),
                .foregroundColor: UIColor(red: 0.35, green: 0.42, blue: 0.52, alpha: 1),
            ]
            ("github.com/nexbot/pull/418" as NSString).draw(
                in: CGRect(x: 242, y: 12, width: 190, height: 16),
                withAttributes: addrAttrs
            )

            // Left sidebar
            let sidebarRect = CGRect(x: 0, y: 38, width: 152, height: size.height - 38)
            UIColor(red: 0.94, green: 0.96, blue: 0.99, alpha: 1).setFill()
            cg.fill(sidebarRect)
            UIColor(red: 0.86, green: 0.89, blue: 0.94, alpha: 1).setFill()
            cg.fill(CGRect(x: 151.5, y: 38, width: 0.5, height: size.height - 38))

            let navItems = ["概览", "文件变更 (6)", "检查项 ✓", "评论 (3)"]
            for (index, title) in navItems.enumerated() {
                let y = CGFloat(56 + index * 32)
                if index == 3 {
                    UIColor(red: 0.21, green: 0.41, blue: 0.91, alpha: 0.12).setFill()
                    UIBezierPath(roundedRect: CGRect(x: 10, y: y - 4, width: 132, height: 26), cornerRadius: 6).fill()
                }
                let attrs: [NSAttributedString.Key: Any] = [
                    .font: UIFont.systemFont(ofSize: 12, weight: index == 3 ? .semibold : .regular),
                    .foregroundColor: index == 3
                        ? UIColor(red: 0.21, green: 0.41, blue: 0.91, alpha: 1)
                        : UIColor(red: 0.28, green: 0.34, blue: 0.44, alpha: 1),
                ]
                (title as NSString).draw(at: CGPoint(x: 20, y: y), withAttributes: attrs)
            }

            // Main content card
            let cardRect = CGRect(x: 172, y: 56, width: 448, height: 172)
            UIColor.white.setFill()
            let cardPath = UIBezierPath(roundedRect: cardRect, cornerRadius: 10)
            cardPath.fill()
            UIColor(red: 0.86, green: 0.89, blue: 0.94, alpha: 1).setStroke()
            cardPath.lineWidth = 1
            cardPath.stroke()

            let headingAttrs: [NSAttributedString.Key: Any] = [
                .font: UIFont.systemFont(ofSize: 15, weight: .semibold),
                .foregroundColor: UIColor(red: 0.08, green: 0.12, blue: 0.18, alpha: 1),
            ]
            ("feat(ios): 添加 Mac 实时画面观察窗口" as NSString).draw(at: CGPoint(x: 190, y: 72), withAttributes: headingAttrs)

            // Green status badge
            let badgeRect = CGRect(x: 190, y: 98, width: 78, height: 22)
            UIColor(red: 0.09, green: 0.64, blue: 0.29, alpha: 0.14).setFill()
            UIBezierPath(roundedRect: badgeRect, cornerRadius: 11).fill()
            let badgeAttrs: [NSAttributedString.Key: Any] = [
                .font: UIFont.systemFont(ofSize: 11, weight: .semibold),
                .foregroundColor: UIColor(red: 0.09, green: 0.55, blue: 0.24, alpha: 1),
            ]
            ("全部检查通过" as NSString).draw(at: CGPoint(x: 198, y: 102), withAttributes: badgeAttrs)

            // Secondary action button in main PR card (target of the pointer demo preset)
            UIColor(red: 0.09, green: 0.62, blue: 0.34, alpha: 1).setFill()
            UIBezierPath(roundedRect: approveButtonRect, cornerRadius: 7).fill()
            let approveAttrs: [NSAttributedString.Key: Any] = [
                .font: UIFont.systemFont(ofSize: 12, weight: .semibold),
                .foregroundColor: UIColor.white,
            ]
            let approveTitle = "通过审批" as NSString
            let approveTitleSize = approveTitle.size(withAttributes: approveAttrs)
            approveTitle.draw(
                at: CGPoint(
                    x: approveButtonRect.midX - approveTitleSize.width / 2,
                    y: approveButtonRect.midY - approveTitleSize.height / 2
                ),
                withAttributes: approveAttrs
            )

            // Code diff bars
            let lines: [(CGFloat, UIColor)] = [
                (380, UIColor(red: 0.90, green: 0.97, blue: 0.92, alpha: 1)),
                (340, UIColor(red: 0.90, green: 0.97, blue: 0.92, alpha: 1)),
                (290, UIColor(red: 0.94, green: 0.96, blue: 0.98, alpha: 1)),
                (360, UIColor(red: 0.94, green: 0.96, blue: 0.98, alpha: 1)),
            ]
            for (idx, item) in lines.enumerated() {
                item.1.setFill()
                UIBezierPath(roundedRect: CGRect(x: 190, y: CGFloat(132 + idx * 20), width: item.0, height: 12), cornerRadius: 3).fill()
            }

            // Comment box card
            let boxRect = CGRect(x: 172, y: 244, width: 448, height: 152)
            UIColor.white.setFill()
            let boxPath = UIBezierPath(roundedRect: boxRect, cornerRadius: 10)
            boxPath.fill()
            UIColor(red: 0.86, green: 0.89, blue: 0.94, alpha: 1).setStroke()
            boxPath.lineWidth = 1
            boxPath.stroke()

            let inputRect = CGRect(x: 188, y: 260, width: 416, height: 74)
            UIColor(red: 0.97, green: 0.98, blue: 1.0, alpha: 1).setFill()
            let inputPath = UIBezierPath(roundedRect: inputRect, cornerRadius: 8)
            inputPath.fill()
            UIColor(red: 0.82, green: 0.86, blue: 0.93, alpha: 1).setStroke()
            inputPath.lineWidth = 1
            inputPath.stroke()

            let bodyAttrs: [NSAttributedString.Key: Any] = [
                .font: UIFont.systemFont(ofSize: 13),
                .foregroundColor: UIColor(red: 0.14, green: 0.18, blue: 0.25, alpha: 1),
            ]
            ("已确认 PR 改动，单元测试和渲染截图全部通过，可以合并。" as NSString).draw(
                in: CGRect(x: 200, y: 274, width: 392, height: 48),
                withAttributes: bodyAttrs
            )

            // Highlighted primary button being clicked by bot
            let buttonRect = CGRect(x: 508, y: 348, width: 96, height: 32)
            UIColor(red: 0.21, green: 0.41, blue: 0.91, alpha: 1).setFill()
            UIBezierPath(roundedRect: buttonRect, cornerRadius: 8).fill()
            // Focus ring around the target button
            UIColor(red: 0.21, green: 0.41, blue: 0.91, alpha: 0.35).setStroke()
            let ring = UIBezierPath(roundedRect: buttonRect.insetBy(dx: -3, dy: -3), cornerRadius: 11)
            ring.lineWidth = 2.5
            ring.stroke()

            let btnAttrs: [NSAttributedString.Key: Any] = [
                .font: UIFont.systemFont(ofSize: 13, weight: .semibold),
                .foregroundColor: UIColor.white,
            ]
            ("提交评论" as NSString).draw(at: CGPoint(x: 530, y: 356), withAttributes: btnAttrs)
        }
    }
}
