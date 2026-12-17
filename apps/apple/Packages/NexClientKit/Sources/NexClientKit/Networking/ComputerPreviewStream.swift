import Foundation

/// Connection phase of the read-only computer-preview WebSocket.
public enum ComputerPreviewLinkPhase: Sendable, Equatable {
    case idle
    case connecting
    case open
    case reconnecting
    case closed(code: Int)
}

/// Pointer marker recorded when a live `done` step carries valid normalized pointer coordinates.
public struct ComputerPointerMark: Sendable, Equatable, Hashable {
    public var x: Double
    public var y: Double
    public var callId: String
    public var receivedAt: Double

    public init(x: Double, y: Double, callId: String, receivedAt: Double) {
        self.x = x
        self.y = y
        self.callId = callId
        self.receivedAt = receivedAt
    }
}

/// Platform-aware title and optional detail shown when the preview cannot display a live frame.
public struct ComputerPreviewPlaceholderCopy: Sendable, Equatable {
    public let title: String
    public let detail: String?

    public init(title: String, detail: String? = nil) {
        self.title = title
        self.detail = detail
    }
}

/// Pure, testable state reducer for the live computer-preview viewer.
public struct ComputerPreviewState: Sendable, Equatable {
    public static let maxVisibleSteps = 3
    public static let stallThreshold: Double = 6.0
    public static let pointerMarkDuration: Double = ComputerPreviewProtocol.pointerMarkDuration

    public var taskId: String
    public var deviceId: String?
    public var deviceName: String?
    public var devicePlatform: String?
    public var app: String?
    public var title: String?
    public var linkPhase: ComputerPreviewLinkPhase = .connecting
    public var viewerStatus: ComputerViewerStatus?
    public var reason: String?
    /// Most recent steps (up to ``maxVisibleSteps``), ordered newest first.
    public var steps: [ComputerViewerStep] = []
    public var lastFrameSeq: UInt32?
    public var frameWidth: Int?
    public var frameHeight: Int?
    public var hasFrame = false
    /// Local timestamp (seconds) of the last frame/tick (or entering `live`), for 6 s stall detection.
    public var lastActivityAt: Double?
    /// Last `capturedAt` reported by the device (ms or s as sent by Core).
    public var lastCapturedAt: Double?
    public var isStopping = false
    public var stopAccepted = false
    /// Most recent error returned by `/api/cancel`, cleared when retrying, reconnecting, or ending.
    public var stopError: String?
    /// Most recent click/pointer marker from a finished live step, timestamped in local seconds.
    public var pointerMark: ComputerPointerMark?
    /// True after disconnecting or entering reconnect once a status was already known, until the server sends fresh state/media.
    public var awaitingResync = false

    public init(
        taskId: String,
        deviceId: String? = nil,
        deviceName: String? = nil,
        devicePlatform: String? = nil,
        app: String? = nil,
        title: String? = nil,
        linkPhase: ComputerPreviewLinkPhase = .connecting,
        viewerStatus: ComputerViewerStatus? = nil,
        reason: String? = nil,
        steps: [ComputerViewerStep] = [],
        hasFrame: Bool = false,
        lastActivityAt: Double? = nil,
        isStopping: Bool = false,
        stopAccepted: Bool = false,
        stopError: String? = nil,
        pointerMark: ComputerPointerMark? = nil,
        awaitingResync: Bool = false
    ) {
        self.taskId = taskId
        self.deviceId = deviceId
        self.deviceName = deviceName
        self.devicePlatform = WorkspaceState.normalizeComputerDevicePlatform(devicePlatform)
        self.app = app
        self.title = title
        self.linkPhase = linkPhase
        self.viewerStatus = viewerStatus
        self.reason = reason
        self.steps = Array(steps.prefix(Self.maxVisibleSteps))
        self.hasFrame = hasFrame
        self.lastActivityAt = lastActivityAt
        self.isStopping = isStopping
        self.stopAccepted = stopAccepted
        self.stopError = stopError
        self.pointerMark = pointerMark
        self.awaitingResync = awaitingResync
    }

    public var latestStep: ComputerViewerStep? { steps.first }
    public var earlierSteps: [ComputerViewerStep] { Array(steps.dropFirst()) }
    public var pauseReason: ComputerPreviewPauseReason? { reason.flatMap(ComputerPreviewPauseReason.init(rawValue:)) }
    public var endReason: ComputerViewerEndReason? { reason.flatMap(ComputerViewerEndReason.init(rawValue:)) }
    public var isEnded: Bool { viewerStatus == .ended }
    /// True when the displayed frame must be completely hidden with an opaque mask rather than dimmed through.
    public var isPrivacyProtected: Bool {
        (viewerStatus == .ended && endReason == .sessionLost)
            || (viewerStatus == .paused && (pauseReason == .screenLocked || pauseReason == .permission))
    }
    public var hasStopError: Bool { !(stopError?.isEmpty ?? true) }
    /// True when landscape auto-hide must stay suspended so ended / stopping / stop-error controls remain visible.
    public var keepsChromePinned: Bool { isEnded || isStopping || hasStopError }

    /// True while the status pill should show spinning "重连中" instead of a stale status (such as "实时").
    public var showsReconnectingStatus: Bool {
        guard !isEnded else { return false }
        if linkPhase == .reconnecting { return true }
        if viewerStatus != nil, linkPhase == .idle || linkPhase == .connecting || awaitingResync {
            return true
        }
        return false
    }

    /// True when no server state has arrived yet and the link is establishing or retrying.
    public var isInitialConnecting: Bool {
        viewerStatus == nil && (linkPhase == .connecting || linkPhase == .reconnecting)
    }

    /// True when a frame decoded asynchronously for `deviceID` is still valid to display.
    public func canAcceptDecodedFrame(deviceID: String?) -> Bool {
        viewerStatus == .live && self.deviceId == deviceID
    }

    public var shouldReconnect: Bool {
        if viewerStatus == .ended { return false }
        if case .closed(let code) = linkPhase, code == ComputerPreviewStream.unauthorizedCode { return false }
        return true
    }

    /// Formatted "{app} · {title}", omitting empty or repeated parts; nil when both are blank.
    public var windowSubtitle: String? {
        let a = app?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let t = title?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if !a.isEmpty && !t.isEmpty { return a == t ? a : "\(a) · \(t)" }
        if !a.isEmpty { return a }
        if !t.isEmpty { return t }
        return nil
    }

    /// True when the stream is live & connected, yet neither a new frame nor a tick has arrived for >= 6 s.
    public func isDelayed(now: Double) -> Bool {
        guard linkPhase == .open, viewerStatus == .live, let lastActivityAt else { return false }
        return now - lastActivityAt >= Self.stallThreshold
    }

    /// True while `pointerMark` is set on a live stream and `now` lies within `[receivedAt, receivedAt + pointerMarkDuration)`.
    public func isPointerMarkVisible(now: Double) -> Bool {
        guard viewerStatus == .live, let mark = pointerMark else { return false }
        return now >= mark.receivedAt && now < mark.receivedAt + Self.pointerMarkDuration
    }

    /// Clears frame metadata and any active pointer mark.
    public mutating func clearFrame() {
        hasFrame = false
        lastFrameSeq = nil
        frameWidth = nil
        frameHeight = nil
        pointerMark = nil
    }

    private mutating func scrubSession() {
        viewerStatus = .ended
        reason = ComputerViewerEndReason.sessionLost.rawValue
        deviceId = nil
        deviceName = nil
        devicePlatform = nil
        app = nil
        title = nil
        steps = []
        clearFrame()
        lastActivityAt = nil
        lastCapturedAt = nil
        isStopping = false
        stopAccepted = false
        stopError = nil
        awaitingResync = false
    }

    public mutating func apply(linkPhase next: ComputerPreviewLinkPhase, now: Double) {
        if viewerStatus == .ended, next == .reconnecting { return }
        linkPhase = next
        if case .closed(let code) = next {
            if code == ComputerPreviewStream.unauthorizedCode {
                if !isEnded || endReason == .sessionLost {
                    scrubSession()
                }
                return
            }
            if code == ComputerPreviewStream.tryAgainCode {
                if !isEnded {
                    clearFrame()
                    app = nil
                    title = nil
                    awaitingResync = true
                }
                return
            }
        }
        if !isEnded, viewerStatus != nil, next == .idle || next == .reconnecting {
            awaitingResync = true
        }
        if next == .open, viewerStatus == .live {
            lastActivityAt = now
        }
    }

    public mutating func apply(_ message: ComputerViewerMessage, now: Double) {
        switch message {
        case .state(let state):
            if state.status == .ended, state.endReason == .sessionLost {
                scrubSession()
                return
            }
            let previousStatus = viewerStatus
            let wasAwaitingResync = awaitingResync
            let incomingDeviceId = state.deviceId.flatMap { $0.isEmpty ? nil : $0 }
            let incomingDeviceName = state.deviceName.flatMap { $0.isEmpty ? nil : $0 }
            let incomingDevicePlatform = WorkspaceState.normalizeComputerDevicePlatform(state.devicePlatform)

            if state.status == .waiting, incomingDeviceId == nil {
                deviceId = nil
                deviceName = nil
                devicePlatform = nil
                app = nil
                title = nil
                clearFrame()
                lastActivityAt = nil
                viewerStatus = .waiting
                reason = state.reason
                awaitingResync = false
                return
            }

            let deviceChanged = incomingDeviceId != nil && deviceId != nil && incomingDeviceId != deviceId
            let isPrivacyPause = state.status == .paused
                && (state.pauseReason == .screenLocked || state.pauseReason == .permission)
            let shouldResetMedia = deviceChanged || state.status == .waiting || state.status == .unsupported || isPrivacyPause

            viewerStatus = state.status
            reason = state.reason
            awaitingResync = false

            if let id = incomingDeviceId {
                deviceId = id
            }
            if deviceChanged {
                deviceName = incomingDeviceName
                devicePlatform = incomingDevicePlatform
            } else {
                if let name = incomingDeviceName {
                    deviceName = name
                }
                devicePlatform = incomingDevicePlatform ?? devicePlatform
            }

            if shouldResetMedia {
                clearFrame()
            }

            if state.status == .live {
                app = state.app
                title = state.title
                if previousStatus != .live || deviceChanged || wasAwaitingResync || lastActivityAt == nil {
                    lastActivityAt = now
                }
            } else if shouldResetMedia {
                app = nil
                title = nil
                lastActivityAt = nil
            } else {
                if let a = state.app { app = a }
                if let t = state.title { title = t }
            }

            if state.status == .ended {
                isStopping = false
                stopAccepted = false
                stopError = nil
            }
            if deviceChanged || state.status != .live {
                pointerMark = nil
            }
        case .step(let step):
            upsertStep(step)
            if viewerStatus == .live, step.status == .done, let pointer = step.pointer, pointer.isValid {
                pointerMark = ComputerPointerMark(
                    x: pointer.x,
                    y: pointer.y,
                    callId: step.callId,
                    receivedAt: now
                )
            }
        case .tick(let capturedAt):
            awaitingResync = false
            lastActivityAt = now
            lastCapturedAt = capturedAt
        case .pong:
            break
        }
    }

    public mutating func apply(frame: ComputerViewerFrame, now: Double) {
        guard viewerStatus == .live else { return }
        awaitingResync = false
        hasFrame = true
        lastFrameSeq = frame.seq
        frameWidth = Int(frame.width)
        frameHeight = Int(frame.height)
        lastActivityAt = now
        lastCapturedAt = frame.capturedAt
    }

    private mutating func upsertStep(_ step: ComputerViewerStep) {
        if let index = steps.firstIndex(where: { $0.callId == step.callId }) {
            steps[index] = step
        } else {
            // Insert at front so equal timestamps keep the latest-arrived step first under stable sort.
            steps.insert(step, at: 0)
        }
        steps.sort { lhs, rhs in
            lhs.at > rhs.at
        }
        if steps.count > Self.maxVisibleSteps {
            steps = Array(steps.prefix(Self.maxVisibleSteps))
        }
    }
    /// Platform-aware placeholder copy for a paused preview reason.
    public static func placeholderCopy(for reason: ComputerPreviewPauseReason, platform: String?) -> ComputerPreviewPlaceholderCopy {
        let normalized = WorkspaceState.normalizeComputerDevicePlatform(platform)
        switch reason {
        case .screenLocked:
            let title: String = switch normalized {
            case "macos": "Mac 已锁屏"
            case "windows": "Windows 已锁屏"
            case "linux": "Linux 已锁屏"
            default: "设备已锁屏"
            }
            return ComputerPreviewPlaceholderCopy(title: title, detail: "解锁后画面会自动恢复。")
        case .permission:
            switch normalized {
            case "macos":
                return ComputerPreviewPlaceholderCopy(
                    title: "Mac 未开启录屏权限",
                    detail: "在 Mac 的系统设置中给 NexBot 开启「录屏与系统录音」。"
                )
            case "windows":
                return ComputerPreviewPlaceholderCopy(
                    title: "Windows 无法获取画面权限",
                    detail: "请确认应用权限与当前桌面会话。"
                )
            case "linux":
                return ComputerPreviewPlaceholderCopy(
                    title: "Linux 未开启录屏权限",
                    detail: "请在系统设置中授予画面权限。"
                )
            default:
                return ComputerPreviewPlaceholderCopy(
                    title: "设备未开启录屏权限",
                    detail: "请在设备系统设置中授予画面权限。"
                )
            }
        case .windowHidden:
            return ComputerPreviewPlaceholderCopy(title: "窗口不可见", detail: "窗口被最小化或在其他桌面。")
        case .windowGone:
            return ComputerPreviewPlaceholderCopy(title: "窗口已关闭", detail: "等待 bot 打开或选中下一个窗口。")
        case .desktopScope:
            return ComputerPreviewPlaceholderCopy(title: "桌面级操作不显示画面", detail: "为保护隐私，只显示 bot 正在操作的那个窗口。")
        case .captureFailed:
            return ComputerPreviewPlaceholderCopy(title: "暂时无法获取画面", detail: "稍后会自动重试。")
        case .noWindow:
            return ComputerPreviewPlaceholderCopy(title: "等待 bot 选中窗口", detail: "bot 开始操作某个窗口后，这里会显示它的实时画面。")
        }
    }

    /// Platform-aware placeholder copy when the target device does not support live preview.
    public static func unsupportedCopy(platform: String?) -> ComputerPreviewPlaceholderCopy {
        switch WorkspaceState.normalizeComputerDevicePlatform(platform) {
        case "macos":
            return ComputerPreviewPlaceholderCopy(
                title: "这台设备暂不支持实时画面",
                detail: "请把 Mac 上的 NexBot 更新到最新版本。"
            )
        case "windows":
            return ComputerPreviewPlaceholderCopy(
                title: "此设备暂不支持实时画面",
                detail: "请把 Windows 上的 NexBot 更新到最新版本。"
            )
        default:
            return ComputerPreviewPlaceholderCopy(
                title: "此设备暂不支持实时画面",
                detail: "仍可查看操作步骤。"
            )
        }
    }
}

/// Thread-safe FIFO control queue paired with a single-slot latest-frame buffer.
private final class BoundedPreviewChannel: @unchecked Sendable {
    private static let maxControlEvents = 512

    private enum PopResult {
        case event(ComputerPreviewStream.Event)
        case finished
        case empty
    }

    private struct State {
        var controls: [ComputerPreviewStream.Event] = []
        var latestFrame: ComputerViewerFrame?
        var waiter: CheckedContinuation<ComputerPreviewStream.Event?, Never>?
        var finished = false
        var waiterToken: UInt64 = 0
        var cancelledToken: UInt64 = 0
    }

    private let lock = NSLock()
    private var state = State()

    func pushFrame(_ frame: ComputerViewerFrame) {
        let waiter: CheckedContinuation<ComputerPreviewStream.Event?, Never>? = lock.withLock {
            guard !state.finished else { return nil }
            if let existing = state.waiter, state.controls.isEmpty {
                state.waiter = nil
                return existing
            }
            state.latestFrame = frame
            return nil
        }
        waiter?.resume(returning: .frame(frame))
    }

    func pushControl(_ event: ComputerPreviewStream.Event) {
        let dropsFrame: Bool
        switch event {
        case .link(.closed), .link(.reconnecting), .link(.idle):
            dropsFrame = true
        case .message(.state(let stateMsg)) where stateMsg.status != .live:
            dropsFrame = true
        default:
            dropsFrame = false
        }

        let waiter: CheckedContinuation<ComputerPreviewStream.Event?, Never>? = lock.withLock {
            guard !state.finished else { return nil }
            if dropsFrame {
                state.latestFrame = nil
            }
            if let existing = state.waiter {
                state.waiter = nil
                return existing
            }
            if state.controls.count >= Self.maxControlEvents {
                if let tickIndex = state.controls.firstIndex(where: {
                    if case .message(.tick) = $0 { return true }
                    return false
                }) {
                    state.controls.remove(at: tickIndex)
                } else if let evictIndex = state.controls.firstIndex(where: {
                    !Self.isProtectedControl($0)
                }) {
                    state.controls.remove(at: evictIndex)
                } else if !Self.isProtectedControl(event) {
                    return nil
                }
            }
            state.controls.append(event)
            return nil
        }
        waiter?.resume(returning: event)
    }

    func finish() {
        let waiter: CheckedContinuation<ComputerPreviewStream.Event?, Never>? = lock.withLock {
            state.finished = true
            state.latestFrame = nil
            let existing = state.waiter
            state.waiter = nil
            return existing
        }
        waiter?.resume(returning: nil)
    }

    func next() async -> ComputerPreviewStream.Event? {
        switch popImmediate() {
        case .event(let event): return event
        case .finished: return nil
        case .empty: break
        }
        let token = allocateWaiterToken()
        return await withTaskCancellationHandler {
            await withCheckedContinuation { (continuation: CheckedContinuation<ComputerPreviewStream.Event?, Never>) in
                switch registerWaiter(continuation, token: token) {
                case .event(let event): continuation.resume(returning: event)
                case .finished: continuation.resume(returning: nil)
                case .empty: break
                }
            }
        } onCancel: {
            self.cancelWaiter(token: token)
        }
    }

    private static func isProtectedControl(_ event: ComputerPreviewStream.Event) -> Bool {
        switch event {
        case .link, .message(.state): true
        default: false
        }
    }

    private func popImmediate() -> PopResult {
        lock.withLock {
            if Task.isCancelled { return .finished }
            if !state.controls.isEmpty { return .event(state.controls.removeFirst()) }
            if let frame = state.latestFrame {
                state.latestFrame = nil
                return .event(.frame(frame))
            }
            if state.finished { return .finished }
            return .empty
        }
    }

    private func allocateWaiterToken() -> UInt64 {
        lock.withLock {
            state.waiterToken &+= 1
            return state.waiterToken
        }
    }

    private func registerWaiter(
        _ continuation: CheckedContinuation<ComputerPreviewStream.Event?, Never>,
        token: UInt64
    ) -> PopResult {
        lock.withLock {
            if Task.isCancelled || state.cancelledToken == token { return .finished }
            if !state.controls.isEmpty { return .event(state.controls.removeFirst()) }
            if let frame = state.latestFrame {
                state.latestFrame = nil
                return .event(.frame(frame))
            }
            if state.finished { return .finished }
            state.waiter = continuation
            return .empty
        }
    }

    private func cancelWaiter(token: UInt64) {
        let waiter: CheckedContinuation<ComputerPreviewStream.Event?, Never>? = lock.withLock {
            state.cancelledToken = token
            guard state.waiterToken == token, let existing = state.waiter else { return nil }
            state.waiter = nil
            return existing
        }
        waiter?.resume(returning: nil)
    }
}

/// Read-only WebSocket client for `/api/computer/stream?taskId=<id>`.
/// Sends only `{"type":"ping"}` every 15 s (and `{"type":"resync"}` on decode recovery), stops reconnecting after receiving `ended` (or 4401),
/// and otherwise backs off from 0.5 s to 5 s while the task is still active.
public actor ComputerPreviewStream {
    public enum Event: Sendable {
        case link(ComputerPreviewLinkPhase)
        case message(ComputerViewerMessage)
        case frame(ComputerViewerFrame)
        case frameInvalid
    }

    public typealias Sleeper = @Sendable (Double) async throws -> Void
    public typealias RequestProvider = @Sendable () async -> URLRequest?
    public typealias SocketFactory = @Sendable (URLRequest) -> any CliSocket
    public typealias ActiveChecker = @Sendable () async -> Bool

    public static let pingInterval = 15.0
    public static let silenceLimit = 35.0
    public static let unauthorizedCode = 4401
    public static let tryAgainCode = 1013

    private static let clockOrigin = ContinuousClock.now

    /// Monotonic timestamp in seconds backed by `ContinuousClock`, immune to wall-clock adjustments.
    public static func monotonicNow() -> Double {
        let elapsed = clockOrigin.duration(to: .now)
        return Double(elapsed.components.seconds) + Double(elapsed.components.attoseconds) / 1e18
    }

    /// Reconnect delay for 0-based `attempt`: 0.5 s doubling up to 5 s (plus up to 15% jitter, clamped to 0.5...5 s).
    public static func reconnectDelay(attempt: Int, random: Double = 0) -> Double {
        let base = min(5.0, 0.5 * pow(2.0, Double(max(0, min(attempt, 10)))))
        let jittered = base * (1 + 0.15 * max(0, min(1, random)))
        return min(5.0, max(0.5, jittered))
    }

    public nonisolated let events: AsyncStream<Event>
    private let channel: BoundedPreviewChannel
    private let requestProvider: RequestProvider
    private let makeSocket: SocketFactory
    private let shouldReconnect: ActiveChecker
    private let sleep: Sleeper
    private let random: @Sendable () -> Double
    private let now: @Sendable () -> Double

    private var phase: ComputerPreviewLinkPhase = .idle
    private var runTask: Task<Void, Never>?
    private var socket: (any CliSocket)?
    private var generation = 0
    private var attempt = 0
    private var lastRx = 0.0
    private var endedByServer = false

    public init(
        requestProvider: @escaping RequestProvider,
        makeSocket: @escaping SocketFactory = { URLSessionCliSocket(request: $0) },
        shouldReconnect: @escaping ActiveChecker = { true },
        sleep: @escaping Sleeper = { try await Task.sleep(for: .seconds($0)) },
        random: @escaping @Sendable () -> Double = { Double.random(in: 0..<1) },
        now: @escaping @Sendable () -> Double = { ComputerPreviewStream.monotonicNow() }
    ) {
        let channel = BoundedPreviewChannel()
        self.channel = channel
        self.events = AsyncStream(
            unfolding: { await channel.next() },
            onCancel: { channel.finish() }
        )
        self.requestProvider = requestProvider
        self.makeSocket = makeSocket
        self.shouldReconnect = shouldReconnect
        self.sleep = sleep
        self.random = random
        self.now = now
    }

    /// Convenience initializer bound to a `CoreClient` provider (reads the latest bearer token on each connect).
    public init(
        client: @escaping @Sendable () async -> CoreClient,
        taskID: String,
        shouldReconnect: @escaping ActiveChecker = { true }
    ) {
        self.init(
            requestProvider: { await client().computerStreamRequest(taskID: taskID) },
            shouldReconnect: shouldReconnect
        )
    }

    public func currentPhase() -> ComputerPreviewLinkPhase { phase }
    public func hasEnded() -> Bool { endedByServer }

    public func start() {
        guard runTask == nil, !endedByServer else { return }
        attempt = 0
        generation += 1
        let mine = generation
        runTask = Task { await self.run(generation: mine) }
    }

    public func stop() {
        generation += 1
        runTask?.cancel()
        runTask = nil
        socket?.cancel()
        socket = nil
        if !endedByServer {
            setPhase(.idle)
        }
    }

    public func finish() {
        stop()
        channel.finish()
    }

    /// Requests a fresh frame/state resync on the active socket when connected.
    public func requestResync() async {
        guard phase == .open, !endedByServer, let socket else { return }
        socket.send(.text(ComputerPreviewProtocol.resyncMessage))
    }

    private func setPhase(_ next: ComputerPreviewLinkPhase) {
        guard next != phase else { return }
        phase = next
        channel.pushControl(.link(next))
    }

    private func run(generation mine: Int) async {
        var everOpened = false
        while !Task.isCancelled, generation == mine, !endedByServer {
            guard let request = await requestProvider() else {
                setPhase(.closed(code: Self.unauthorizedCode))
                break
            }
            guard !Task.isCancelled, generation == mine, !endedByServer else { break }
            setPhase(everOpened || attempt > 0 ? .reconnecting : .connecting)
            let socket = makeSocket(request)
            self.socket = socket
            socket.resume()
            var failed = false
            do { try await socket.opened() } catch { failed = true }
            guard !Task.isCancelled, generation == mine else { socket.cancel(); break }
            if !failed {
                everOpened = true
                lastRx = now()
                setPhase(.open)
                let pinger = Task { await self.pingLoop(socket: socket, generation: mine) }
                let silenceWatcher = Task { await self.silenceLoop(socket: socket, generation: mine) }
                defer {
                    pinger.cancel()
                    silenceWatcher.cancel()
                }
                await receiveLoop(socket: socket, generation: mine)
            }
            let code = socket.closeCode
            socket.cancel()
            if self.socket === socket { self.socket = nil }
            guard !Task.isCancelled, generation == mine else { break }
            if endedByServer {
                setPhase(.closed(code: code))
                break
            }
            if code == Self.unauthorizedCode {
                setPhase(.closed(code: code))
                break
            }
            guard await shouldReconnect() else {
                setPhase(.closed(code: code))
                break
            }
            guard !Task.isCancelled, generation == mine, !endedByServer else { break }
            if code == Self.tryAgainCode {
                setPhase(.closed(code: Self.tryAgainCode))
            }
            setPhase(.reconnecting)
            let delay = Self.reconnectDelay(attempt: attempt, random: random())
            attempt += 1
            do { try await sleep(delay) } catch { break }
        }
        if generation == mine { runTask = nil }
    }

    private func receiveLoop(socket: any CliSocket, generation mine: Int) async {
        while !Task.isCancelled, generation == mine {
            let message: CliSocketMessage
            do { message = try await socket.receive() } catch { return }
            guard generation == mine else { return }
            lastRx = now()
            attempt = 0
            if handle(message) { return }
        }
    }

    private func pingLoop(socket: any CliSocket, generation mine: Int) async {
        while !Task.isCancelled, generation == mine {
            do { try await sleep(Self.pingInterval) } catch { return }
            guard !Task.isCancelled, generation == mine, phase == .open, !endedByServer, self.socket === socket else { return }
            socket.send(.text(ComputerPreviewProtocol.pingMessage))
        }
    }

    private func silenceLoop(socket: any CliSocket, generation mine: Int) async {
        while !Task.isCancelled, generation == mine, phase == .open, !endedByServer, self.socket === socket {
            let remaining = Self.silenceLimit - (now() - lastRx)
            if remaining <= 0 {
                socket.cancel()
                return
            }
            do { try await sleep(remaining) } catch { return }
            guard !Task.isCancelled, generation == mine, phase == .open, !endedByServer, self.socket === socket else { return }
            if now() - lastRx >= Self.silenceLimit {
                socket.cancel()
                return
            }
        }
    }

    /// Returns true if the message terminated the stream (`state` with `status == .ended`).
    private func handle(_ message: CliSocketMessage) -> Bool {
        switch message {
        case .data(let data):
            guard data.first == ComputerPreviewProtocol.frameKind else { return false }
            if let frame = ComputerViewerFrame.decode(data) {
                channel.pushFrame(frame)
            } else {
                channel.pushControl(.frameInvalid)
            }
            return false
        case .text(let text):
            guard let parsed = ComputerViewerMessage.parse(Data(text.utf8)) else { return false }
            if case .state(let state) = parsed, state.status == .ended {
                endedByServer = true
                channel.pushControl(.message(parsed))
                return true
            }
            channel.pushControl(.message(parsed))
            return false
        }
    }
}
