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

/// Pure, testable state reducer for the live computer-preview viewer.
public struct ComputerPreviewState: Sendable, Equatable {
    public static let maxVisibleSteps = 3
    public static let stallThreshold: Double = 6.0
    public static let pointerMarkDuration: Double = ComputerPreviewProtocol.pointerMarkDuration

    public var taskId: String
    public var deviceId: String?
    public var deviceName: String?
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
        app: String? = nil,
        title: String? = nil,
        linkPhase: ComputerPreviewLinkPhase = .connecting,
        viewerStatus: ComputerViewerStatus? = nil,
        reason: String? = nil,
        steps: [ComputerViewerStep] = [],
        hasFrame: Bool = false,
        lastActivityAt: Double? = nil,
        isStopping: Bool = false,
        stopError: String? = nil,
        pointerMark: ComputerPointerMark? = nil,
        awaitingResync: Bool = false
    ) {
        self.taskId = taskId
        self.deviceId = deviceId
        self.deviceName = deviceName
        self.app = app
        self.title = title
        self.linkPhase = linkPhase
        self.viewerStatus = viewerStatus
        self.reason = reason
        self.steps = Array(steps.prefix(Self.maxVisibleSteps))
        self.hasFrame = hasFrame
        self.lastActivityAt = lastActivityAt
        self.isStopping = isStopping
        self.stopError = stopError
        self.pointerMark = pointerMark
        self.awaitingResync = awaitingResync
    }

    public var latestStep: ComputerViewerStep? { steps.first }
    public var earlierSteps: [ComputerViewerStep] { Array(steps.dropFirst()) }
    public var pauseReason: ComputerPreviewPauseReason? { reason.flatMap(ComputerPreviewPauseReason.init(rawValue:)) }
    public var endReason: ComputerViewerEndReason? { reason.flatMap(ComputerViewerEndReason.init(rawValue:)) }
    public var isEnded: Bool { viewerStatus == .ended }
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

    public mutating func apply(linkPhase next: ComputerPreviewLinkPhase, now: Double) {
        if viewerStatus == .ended, next == .reconnecting { return }
        linkPhase = next
        if case .closed(let code) = next, code == ComputerPreviewStream.unauthorizedCode, viewerStatus != .ended {
            viewerStatus = .ended
            reason = ComputerViewerEndReason.sessionLost.rawValue
            isStopping = false
            stopError = nil
            pointerMark = nil
            awaitingResync = false
            return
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
            let previousStatus = viewerStatus
            let wasAwaitingResync = awaitingResync
            let incomingDeviceId = state.deviceId.flatMap { $0.isEmpty ? nil : $0 }
            let incomingDeviceName = state.deviceName.flatMap { $0.isEmpty ? nil : $0 }
            let deviceChanged = incomingDeviceId != nil && deviceId != nil && incomingDeviceId != deviceId
            let shouldResetMedia = deviceChanged || state.status == .waiting || state.status == .unsupported

            viewerStatus = state.status
            reason = state.reason
            awaitingResync = false

            if let id = incomingDeviceId {
                deviceId = id
            }
            if deviceChanged {
                deviceName = incomingDeviceName
            } else if let name = incomingDeviceName {
                deviceName = name
            }

            if shouldResetMedia {
                hasFrame = false
                lastFrameSeq = nil
                frameWidth = nil
                frameHeight = nil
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
}

/// Read-only WebSocket client for `/api/computer/stream?taskId=<id>`.
/// Sends only `{"type":"ping"}` every 15 s, stops reconnecting after receiving `ended` (or 4401),
/// and otherwise backs off from 0.5 s to 5 s while the task is still active.
public actor ComputerPreviewStream {
    public enum Event: Sendable {
        case link(ComputerPreviewLinkPhase)
        case message(ComputerViewerMessage)
        case frame(ComputerViewerFrame)
    }

    public typealias Sleeper = @Sendable (Double) async throws -> Void
    public typealias RequestProvider = @Sendable () async -> URLRequest?
    public typealias SocketFactory = @Sendable (URLRequest) -> any CliSocket
    public typealias ActiveChecker = @Sendable () async -> Bool

    public static let pingInterval = 15.0
    public static let silenceLimit = 35.0
    public static let unauthorizedCode = 4401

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
    private let continuation: AsyncStream<Event>.Continuation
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
        let pair = AsyncStream<Event>.makeStream(bufferingPolicy: .unbounded)
        events = pair.stream
        continuation = pair.continuation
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
        continuation.finish()
    }

    private func setPhase(_ next: ComputerPreviewLinkPhase) {
        guard next != phase else { return }
        phase = next
        continuation.yield(.link(next))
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
            if let frame = ComputerViewerFrame.decode(data) {
                continuation.yield(.frame(frame))
            }
            return false
        case .text(let text):
            guard let parsed = ComputerViewerMessage.parse(Data(text.utf8)) else { return false }
            if case .state(let state) = parsed, state.status == .ended {
                endedByServer = true
                continuation.yield(.message(parsed))
                return true
            }
            continuation.yield(.message(parsed))
            return false
        }
    }
}
