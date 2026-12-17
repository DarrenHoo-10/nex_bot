import Foundation
import AppKit
import ImageIO
import Observation
import NexClientKit

/// Drives the macOS live computer-preview sheet from a `ComputerPreviewStream`.
@MainActor @Observable
final class ComputerPreviewMacModel {
    private(set) var state: ComputerPreviewState
    private(set) var frameImage: NSImage?
    private(set) var isDelayed = false
    var stopError: String? { state.stopError }

    private struct StopTimeoutError: Error {}

    private static let stopRequestTimeoutSeconds = 10.0
    private static let stopConfirmTimeoutSeconds = 8.0

    @ObservationIgnored private let workspace: WorkspaceStore
    @ObservationIgnored private var stream: ComputerPreviewStream?
    @ObservationIgnored private var eventTask: Task<Void, Never>?
    @ObservationIgnored private var stallTask: Task<Void, Never>?
    @ObservationIgnored private var stopTask: Task<Void, Never>?
    @ObservationIgnored private var decoder: LatestFrameDecoder<CGImage>?
    @ObservationIgnored private var decoderGeneration: UInt64 = 0
    @ObservationIgnored private var lastResyncAt: Double = -.infinity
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
        self.now = now
        self.state = ComputerPreviewState(
            taskId: taskID,
            deviceId: deviceID,
            deviceName: deviceName,
            devicePlatform: devicePlatform,
            linkPhase: .connecting
        )
    }

    func currentTime() -> Double {
        now()
    }

    var displayDeviceName: String {
        let name = state.deviceName?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return name.isEmpty ? "电脑" : name
    }

    func connect() {
        guard !state.isEnded, stream == nil else { return }
        state.stopError = nil
        let workspace = self.workspace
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
        Task { await newStream.start() }
    }

    func disconnect(clearFrame: Bool = false) {
        eventTask?.cancel()
        eventTask = nil
        stallTask?.cancel()
        stallTask = nil
        let hadStopTask = stopTask != nil
        stopTask?.cancel()
        stopTask = nil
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
        if hadStopTask, !state.isEnded {
            state.isStopping = false
            state.stopAccepted = false
        }
        if !state.isEnded {
            state.apply(linkPhase: .idle, now: now())
        }
        isDelayed = false
    }

    func requestStop() {
        guard !state.isEnded, !state.isStopping else { return }
        state.isStopping = true
        state.stopAccepted = false
        state.stopError = nil
        let workspace = self.workspace
        let taskID = state.taskId
        let requestTimeout = Self.stopRequestTimeoutSeconds
        let confirmTimeout = Self.stopConfirmTimeoutSeconds
        stopTask?.cancel()
        stopTask = Task { @MainActor [weak self] in
            defer {
                if let self, !Task.isCancelled {
                    self.stopTask = nil
                }
            }
            do {
                try await withThrowingTaskGroup(of: Void.self) { group in
                    group.addTask { @MainActor in
                        try await workspace.cancelTask(taskID)
                    }
                    group.addTask {
                        try await Task.sleep(for: .seconds(requestTimeout))
                        throw StopTimeoutError()
                    }
                    _ = try await group.next()
                    group.cancelAll()
                }
            } catch is CancellationError {
                return
            } catch is StopTimeoutError {
                guard let self, !Task.isCancelled, !self.state.isEnded else { return }
                await self.checkAndReconcileStopStatus(workspace: workspace, accepted: false)
                return
            } catch {
                guard let self, !Task.isCancelled, !self.state.isEnded else { return }
                self.state.isStopping = false
                self.state.stopAccepted = false
                self.state.stopError = (error as? CoreError)?.message ?? error.localizedDescription
                return
            }

            guard let self, !Task.isCancelled, !self.state.isEnded else { return }
            self.state.stopAccepted = true
            do {
                try await Task.sleep(for: .seconds(confirmTimeout))
            } catch {
                return
            }
            guard !Task.isCancelled, !self.state.isEnded else { return }
            await self.checkAndReconcileStopStatus(workspace: workspace, accepted: true)
        }
    }

    private func checkAndReconcileStopStatus(workspace: WorkspaceStore, accepted: Bool) async {
        _ = await workspace.refresh()
        guard !Task.isCancelled, !state.isEnded else { return }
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

    private nonisolated static func decodeJPEG(_ data: Data) -> CGImage? {
        let sourceOptions = [kCGImageSourceShouldCache: false] as CFDictionary
        guard let source = CGImageSourceCreateWithData(data as CFData, sourceOptions) else { return nil }
        let imageOptions = [
            kCGImageSourceShouldCache: true,
            kCGImageSourceShouldCacheImmediately: true,
        ] as CFDictionary
        return CGImageSourceCreateImageAtIndex(source, 0, imageOptions)
    }

    private func makeDecoder(generation: UInt64) -> LatestFrameDecoder<CGImage> {
        LatestFrameDecoder<CGImage>(
            decode: { frame in
                Self.decodeJPEG(frame.jpeg)
            },
            onDecoded: { [weak self] decoded in
                Task { @MainActor [weak self] in
                    guard let self,
                          self.decoderGeneration == generation,
                          self.state.canAcceptDecodedFrame(deviceID: decoded.deviceID),
                          self.decoder?.commit(decoded) == true else { return }
                    let cgImage = decoded.image
                    self.frameImage = NSImage(
                        cgImage: cgImage,
                        size: NSSize(width: cgImage.width, height: cgImage.height)
                    )
                    self.state.apply(frame: decoded.frame, now: self.now())
                    self.isDelayed = false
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

    private func handleDecodeFailure() {
        guard state.viewerStatus == .live else { return }
        frameImage = nil
        state.clearFrame()
        let at = now()
        if at - lastResyncAt >= 2.0 {
            lastResyncAt = at
            if let activeStream = stream {
                Task { await activeStream.requestResync() }
            }
        }
    }

    private func handle(_ event: ComputerPreviewStream.Event) {
        let at = now()
        switch event {
        case .link(let phase):
            state.apply(linkPhase: phase, now: at)
            if phase == .closed(code: ComputerPreviewStream.unauthorizedCode)
                || (state.isEnded && state.endReason == .sessionLost) {
                frameImage = nil
                state.stopError = nil
                isDelayed = false
                disconnect(clearFrame: true)
            } else if phase == .closed(code: ComputerPreviewStream.tryAgainCode) {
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
                stopTask?.cancel()
                stopTask = nil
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
}
