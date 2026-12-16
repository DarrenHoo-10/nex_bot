import Darwin
import Foundation

/// The standalone daemon's Unix-socket server. The default socket directory is maintained at 0700, custom parent
/// directories are validated (owner-only, not group/other-writable) without mutating their permissions, the socket
/// itself is 0600, and only peers with our uid are served.
public final class SocketServer: @unchecked Sendable {
    public static let defaultMaxConnections = 32
    public static let defaultMaxLineBytes = LineBuffer.defaultMaxLineBytes
    public static let defaultMaxInFlightPerConnection = 32
    public static let defaultWriteTimeoutSeconds: TimeInterval = 5.0
    public static let defaultShutdownTimeoutSeconds: TimeInterval = 2.0

    struct SocketIdentity: Equatable {
        let dev: dev_t
        let ino: ino_t
    }

    public let path: String
    private let defaultDirectory: String
    private let maxConnections: Int
    private let maxLineBytes: Int
    private let maxInFlightPerConnection: Int
    private let writeTimeoutSeconds: TimeInterval
    private let requestHandler: @Sendable (String) async -> String

    private let lock = NSLock()
    private var started = false
    private var stopping = false
    private var acceptLoopStarted = false
    private var acceptWakeWriteFD: Int32 = -1
    private var socketIdentity: SocketIdentity?
    private var connections: [UUID: ConnectionSession] = [:]
    private let acceptLoopGroup = DispatchGroup()

    public static var defaultSocketDirectory: String {
        URL(fileURLWithPath: Wire.defaultSocketPath).deletingLastPathComponent().standardizedFileURL.path
    }

    public convenience init(path: String) {
        self.init(
            path: path,
            defaultDirectory: Self.defaultSocketDirectory,
            maxConnections: Self.defaultMaxConnections,
            maxLineBytes: Self.defaultMaxLineBytes,
            maxInFlightPerConnection: Self.defaultMaxInFlightPerConnection,
            writeTimeoutSeconds: Self.defaultWriteTimeoutSeconds,
            requestHandler: { await Wire.handle(line: $0) }
        )
    }

    init(
        path: String,
        defaultDirectory: String = SocketServer.defaultSocketDirectory,
        maxConnections: Int = SocketServer.defaultMaxConnections,
        maxLineBytes: Int = SocketServer.defaultMaxLineBytes,
        maxInFlightPerConnection: Int = SocketServer.defaultMaxInFlightPerConnection,
        writeTimeoutSeconds: TimeInterval = SocketServer.defaultWriteTimeoutSeconds,
        requestHandler: @escaping @Sendable (String) async -> String = { await Wire.handle(line: $0) }
    ) {
        self.path = path
        self.defaultDirectory = defaultDirectory
        self.maxConnections = max(1, maxConnections)
        self.maxLineBytes = max(64, maxLineBytes)
        self.maxInFlightPerConnection = max(1, maxInFlightPerConnection)
        self.writeTimeoutSeconds = max(0.05, writeTimeoutSeconds)
        self.requestHandler = requestHandler
    }

    var activeConnectionCount: Int {
        lock.lock()
        defer { lock.unlock() }
        return connections.count
    }

    static func isDefaultDirectory(_ dir: String, defaultDirectory: String = defaultSocketDirectory) -> Bool {
        let stdDir = URL(fileURLWithPath: dir).standardizedFileURL.path
        let stdDefault = URL(fileURLWithPath: defaultDirectory).standardizedFileURL.path
        if stdDir == stdDefault { return true }
        let canonDir = URL(fileURLWithPath: dir).resolvingSymlinksInPath().standardizedFileURL.path
        let canonDefault = URL(fileURLWithPath: defaultDirectory).resolvingSymlinksInPath().standardizedFileURL.path
        return canonDir == canonDefault
    }

    /// Validates (and for the default directory only, enforces 0700 on) the parent directory of `socketPath`.
    static func prepareDirectory(forSocketPath path: String, defaultDirectory: String = defaultSocketDirectory) throws {
        let dir = (path as NSString).deletingLastPathComponent
        guard !dir.isEmpty else {
            throw ToolError("socket_failed", "invalid socket path: \(path)")
        }
        let myUid = getuid()
        var st = stat()

        if isDefaultDirectory(dir, defaultDirectory: defaultDirectory) {
            if lstat(dir, &st) != 0 {
                guard errno == ENOENT else {
                    throw ToolError("socket_failed", "lstat(\(dir)): \(String(cString: strerror(errno)))")
                }
                do {
                    try FileManager.default.createDirectory(
                        atPath: dir,
                        withIntermediateDirectories: true,
                        attributes: [.posixPermissions: 0o700]
                    )
                } catch {
                    throw ToolError("socket_failed", "createDirectory(\(dir)): \(error.localizedDescription)")
                }
                guard lstat(dir, &st) == 0 else {
                    throw ToolError("socket_failed", "lstat(\(dir)): \(String(cString: strerror(errno)))")
                }
            }
            guard (st.st_mode & S_IFMT) == S_IFDIR else {
                throw ToolError("socket_failed", "default socket directory is not a real directory: \(dir)")
            }
            guard st.st_uid == myUid else {
                throw ToolError("socket_failed", "default socket directory is not owned by current user: \(dir)")
            }
            guard chmod(dir, 0o700) == 0 else {
                throw ToolError("socket_failed", "chmod(\(dir), 0700): \(String(cString: strerror(errno)))")
            }
            guard lstat(dir, &st) == 0,
                  (st.st_mode & S_IFMT) == S_IFDIR,
                  st.st_uid == myUid,
                  (st.st_mode & 0o777) == 0o700
            else {
                throw ToolError("socket_failed", "failed to verify 0700 permissions on default directory: \(dir)")
            }
            return
        }

        // Custom directory: never chmod an existing directory; create missing dirs at 0700 and validate owner + non-group/other-writable.
        if lstat(dir, &st) != 0 {
            guard errno == ENOENT else {
                throw ToolError("socket_failed", "lstat(\(dir)): \(String(cString: strerror(errno)))")
            }
            do {
                try FileManager.default.createDirectory(
                    atPath: dir,
                    withIntermediateDirectories: true,
                    attributes: [.posixPermissions: 0o700]
                )
            } catch {
                throw ToolError("socket_failed", "createDirectory(\(dir)): \(error.localizedDescription)")
            }
            guard lstat(dir, &st) == 0 else {
                throw ToolError("socket_failed", "lstat(\(dir)): \(String(cString: strerror(errno)))")
            }
        }
        guard (st.st_mode & S_IFMT) == S_IFDIR else {
            throw ToolError("socket_failed", "socket parent path is not a real directory: \(dir)")
        }
        guard st.st_uid == myUid else {
            throw ToolError("socket_failed", "socket parent directory must be owned by current user: \(dir)")
        }
        guard (st.st_mode & (S_IWGRP | S_IWOTH)) == 0 else {
            throw ToolError("socket_failed", "socket parent directory must not be writable by group or others: \(dir)")
        }
    }

    static func isRecoverableAcceptError(_ err: Int32) -> Bool {
        switch err {
        case EBADF, EINVAL, ENOTSOCK, EOPNOTSUPP:
            return false
        default:
            return true
        }
    }

    public func start() throws {
        lock.lock()
        if started && !stopping {
            lock.unlock()
            throw ToolError("socket_failed", "socket server already running on \(path)")
        }
        lock.unlock()

        try Self.prepareDirectory(forSocketPath: path, defaultDirectory: defaultDirectory)

        // Inspect existing path without following symlinks: only remove stale sockets owned by current user.
        var existingStat = stat()
        if lstat(path, &existingStat) == 0 {
            guard (existingStat.st_mode & S_IFMT) == S_IFSOCK else {
                throw ToolError("socket_failed", "refusing to overwrite non-socket path: \(path)")
            }
            guard existingStat.st_uid == getuid() else {
                throw ToolError("socket_failed", "refusing to remove socket not owned by current user: \(path)")
            }
            switch SocketClient.probeSocket(path: path) {
            case .alive:
                throw ToolError("socket_in_use", "another nex-computer daemon is serving \(path)")
            case .stale:
                if unlink(path) != 0 && errno != ENOENT {
                    throw ToolError("socket_failed", "unlink(\(path)): \(String(cString: strerror(errno)))")
                }
            case .unavailable(let err):
                if err == EAGAIN || err == EWOULDBLOCK {
                    throw ToolError("socket_in_use", "socket \(path) is busy (\(String(cString: strerror(err))))")
                }
                throw ToolError("socket_failed", "cannot verify stale socket \(path): \(String(cString: strerror(err)))")
            }
        } else if errno != ENOENT {
            throw ToolError("socket_failed", "lstat(\(path)): \(String(cString: strerror(errno)))")
        }

        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else {
            throw ToolError("socket_failed", "socket(): \(String(cString: strerror(errno)))")
        }
        guard Self.setNonBlocking(fd) else {
            let err = errno
            close(fd)
            throw ToolError("socket_failed", "fcntl(O_NONBLOCK): \(String(cString: strerror(err)))")
        }

        var addr = try SocketClient.address(path)
        let bound = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                bind(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard bound == 0 else {
            let err = errno
            close(fd)
            throw ToolError("socket_failed", "bind(\(path)): \(String(cString: strerror(err)))")
        }

        guard chmod(path, 0o600) == 0 else {
            let err = errno
            close(fd)
            Self.unlinkIfOwnedSocket(path: path)
            throw ToolError("socket_failed", "chmod(\(path), 0600): \(String(cString: strerror(err)))")
        }

        var boundStat = stat()
        guard lstat(path, &boundStat) == 0,
              (boundStat.st_mode & S_IFMT) == S_IFSOCK,
              boundStat.st_uid == getuid(),
              (boundStat.st_mode & 0o777) == 0o600
        else {
            close(fd)
            Self.unlinkIfOwnedSocket(path: path)
            throw ToolError("socket_failed", "failed to verify socket identity/permissions at \(path)")
        }
        let identity = SocketIdentity(dev: boundStat.st_dev, ino: boundStat.st_ino)

        guard listen(fd, Int32(max(maxConnections, 16))) == 0 else {
            let err = errno
            close(fd)
            Self.unlinkIfMatches(path: path, expected: identity)
            throw ToolError("socket_failed", "listen(): \(String(cString: strerror(err)))")
        }

        guard let wakePipe = Self.makeWakePipe() else {
            let err = errno
            close(fd)
            Self.unlinkIfMatches(path: path, expected: identity)
            throw ToolError("socket_failed", "pipe(): \(String(cString: strerror(err)))")
        }

        lock.lock()
        started = true
        stopping = false
        acceptLoopStarted = true
        acceptWakeWriteFD = wakePipe.writeFD
        socketIdentity = identity
        lock.unlock()

        acceptLoopGroup.enter()
        let t = Thread { [weak self] in
            self?.acceptLoop(listenFD: fd, wakeReadFD: wakePipe.readFD)
        }
        t.name = "nex-computer.accept"
        t.start()
    }

    /// Backward-compatible stop entry point; delegates to graceful `shutdown(timeout: 2.0)`.
    public func stop() {
        shutdown(timeout: Self.defaultShutdownTimeoutSeconds)
    }

    /// Gracefully stops the socket server:
    /// 1. Stops accepting new connections and requests.
    /// 2. Cancels all in-flight tasks across every active connection.
    /// 3. Waits up to `timeout` seconds (default 2.0s; safe on both main and background threads) for tasks to finish cleanup.
    /// 4. Unlinks the socket file only after verifying its `lstat` device/inode still matches this server instance.
    public func shutdown(timeout: TimeInterval = SocketServer.defaultShutdownTimeoutSeconds) {
        let (active, hadAcceptLoop) = beginShutdownState()
        for conn in active {
            conn.requestShutdown()
        }

        let deadline = Date().addingTimeInterval(max(0, timeout))
        if hadAcceptLoop {
            let acceptDeadline = max(deadline, Date().addingTimeInterval(0.2))
            _ = Self.waitGroup(acceptLoopGroup, until: acceptDeadline)
        }
        for conn in active {
            conn.waitForShutdown(until: deadline)
        }
        cleanupSocket()
    }

    /// Async variant of `shutdown(timeout:)`.
    public func shutdownAsync(timeout: TimeInterval = SocketServer.defaultShutdownTimeoutSeconds) async {
        let (active, hadAcceptLoop) = beginShutdownState()
        for conn in active {
            conn.requestShutdown()
        }

        let deadline = Date().addingTimeInterval(max(0, timeout))
        if hadAcceptLoop {
            let acceptDeadline = max(deadline, Date().addingTimeInterval(0.2))
            await Self.waitGroupAsync(acceptLoopGroup, until: acceptDeadline)
        }
        for conn in active {
            await conn.waitForShutdownAsync(until: deadline)
        }
        cleanupSocket()
    }

    /// Unlinks the socket path only if `lstat` still matches the socket file (S_IFSOCK + dev/inode) created at `start()`.
    /// Safe to call multiple times (e.g. from `shutdown()` and/or an `atexit` hook).
    public func cleanupSocket() {
        lock.lock()
        let identity = socketIdentity
        socketIdentity = nil
        lock.unlock()

        if let identity {
            Self.unlinkIfMatches(path: path, expected: identity)
        }
    }

    private func beginShutdownState() -> (active: [ConnectionSession], hadAcceptLoop: Bool) {
        lock.lock()
        stopping = true
        let active = Array(connections.values)
        let wakeFD = acceptWakeWriteFD
        acceptWakeWriteFD = -1
        let hadAcceptLoop = acceptLoopStarted
        acceptLoopStarted = false
        lock.unlock()

        if wakeFD >= 0 {
            var byte: UInt8 = 1
            _ = Darwin.write(wakeFD, &byte, 1)
            close(wakeFD)
        }
        return (active, hadAcceptLoop)
    }

    private var isStopping: Bool {
        lock.lock()
        defer { lock.unlock() }
        return stopping
    }

    private func removeConnection(_ id: UUID) {
        lock.lock()
        connections.removeValue(forKey: id)
        lock.unlock()
    }

    private func acceptLoop(listenFD: Int32, wakeReadFD: Int32) {
        defer {
            close(listenFD)
            close(wakeReadFD)
            acceptLoopGroup.leave()
        }

        var backoffMs: Int32 = 50
        while !isStopping {
            var fds = [
                pollfd(fd: listenFD, events: Int16(POLLIN), revents: 0),
                pollfd(fd: wakeReadFD, events: Int16(POLLIN), revents: 0),
            ]
            let pr = poll(&fds, 2, -1)
            if pr < 0 {
                let err = errno
                if err == EINTR { continue }
                if isStopping { return }
                Self.sleepInterruptible(wakeReadFD: wakeReadFD, milliseconds: backoffMs)
                backoffMs = min(backoffMs * 2, 500)
                continue
            }
            if (fds[1].revents & Int16(POLLIN | POLLHUP | POLLERR)) != 0 || isStopping {
                return
            }
            if (fds[0].revents & Int16(POLLNVAL)) != 0 {
                return
            }
            guard (fds[0].revents & Int16(POLLIN | POLLERR | POLLHUP)) != 0 else {
                continue
            }

            while !isStopping {
                let client = accept(listenFD, nil, nil)
                if client < 0 {
                    let err = errno
                    if err == EINTR { continue }
                    if err == EAGAIN || err == EWOULDBLOCK || err == ECONNABORTED {
                        backoffMs = 50
                        break
                    }
                    if !Self.isRecoverableAcceptError(err) {
                        return
                    }
                    // Recoverable error (e.g. EMFILE/ENFILE/ENOBUFS/ENOMEM): brief backoff, then keep serving.
                    Self.sleepInterruptible(wakeReadFD: wakeReadFD, milliseconds: backoffMs)
                    backoffMs = min(backoffMs * 2, 500)
                    break
                }
                backoffMs = 50
                handleAcceptedClient(client)
            }
        }
    }

    private func handleAcceptedClient(_ client: Int32) {
        var uid: uid_t = 0
        var gid: gid_t = 0
        guard getpeereid(client, &uid, &gid) == 0, uid == getuid() else {
            close(client)
            return
        }
        // On macOS an accepted socket inherits O_NONBLOCK from the listening socket. Responses are written with
        // blocking writes bounded by SO_SNDTIMEO; a non-blocking fd would fail with EAGAIN as soon as the ~8 KB
        // socket buffer fills and drop every large response.
        let flags = fcntl(client, F_GETFL, 0)
        guard flags >= 0, fcntl(client, F_SETFL, flags & ~O_NONBLOCK) == 0 else {
            close(client)
            return
        }
        var on: Int32 = 1
        setsockopt(client, SOL_SOCKET, SO_NOSIGPIPE, &on, socklen_t(MemoryLayout<Int32>.size))
        var sndTimeout = SocketClient.makeTimeval(writeTimeoutSeconds)
        setsockopt(client, SOL_SOCKET, SO_SNDTIMEO, &sndTimeout, socklen_t(MemoryLayout<timeval>.size))

        lock.lock()
        if stopping || connections.count >= maxConnections {
            lock.unlock()
            close(client)
            return
        }
        guard let session = ConnectionSession(
            inFD: client,
            outFD: client,
            ownsSocketFD: true,
            maxLineBytes: maxLineBytes,
            maxInFlight: maxInFlightPerConnection,
            disconnectGraceSeconds: Self.defaultShutdownTimeoutSeconds,
            handler: requestHandler,
            onClosed: { [weak self] id in self?.removeConnection(id) }
        ) else {
            lock.unlock()
            close(client)
            return
        }
        connections[session.id] = session
        lock.unlock()

        session.start()
    }

    private static func unlinkIfMatches(path: String, expected: SocketIdentity) {
        var st = stat()
        guard lstat(path, &st) == 0 else { return }
        guard (st.st_mode & S_IFMT) == S_IFSOCK,
              st.st_dev == expected.dev,
              st.st_ino == expected.ino
        else {
            return
        }
        _ = unlink(path)
    }

    private static func unlinkIfOwnedSocket(path: String) {
        var st = stat()
        guard lstat(path, &st) == 0 else { return }
        guard (st.st_mode & S_IFMT) == S_IFSOCK, st.st_uid == getuid() else { return }
        _ = unlink(path)
    }

    static func setNonBlocking(_ fd: Int32) -> Bool {
        let flags = fcntl(fd, F_GETFL, 0)
        guard flags >= 0 else { return false }
        return fcntl(fd, F_SETFL, flags | O_NONBLOCK) == 0
    }

    static func makeWakePipe() -> (readFD: Int32, writeFD: Int32)? {
        var fds: [Int32] = [-1, -1]
        guard pipe(&fds) == 0 else { return nil }
        _ = setNonBlocking(fds[0])
        _ = setNonBlocking(fds[1])
        return (fds[0], fds[1])
    }

    private static func sleepInterruptible(wakeReadFD: Int32, milliseconds: Int32) {
        var pfd = pollfd(fd: wakeReadFD, events: Int16(POLLIN), revents: 0)
        _ = poll(&pfd, 1, milliseconds)
    }

    static func waitGroup(_ group: DispatchGroup, until deadline: Date) -> Bool {
        if !Thread.isMainThread {
            let remaining = max(0, deadline.timeIntervalSinceNow)
            return group.wait(timeout: .now() + remaining) == .success
        }
        // Pump the main run loop in short slices so tasks calling `MainActor.run` during cancellation cleanup
        // cannot deadlock if `shutdown()` is invoked on the main thread.
        while true {
            if group.wait(timeout: .now()) == .success {
                return true
            }
            let remaining = deadline.timeIntervalSinceNow
            if remaining <= 0 {
                return group.wait(timeout: .now()) == .success
            }
            CFRunLoopRunInMode(.defaultMode, min(remaining, 0.01), true)
        }
    }

    private static func isGroupEmpty(_ group: DispatchGroup) -> Bool {
        group.wait(timeout: .now()) == .success
    }

    static func waitGroupAsync(_ group: DispatchGroup, until deadline: Date) async {
        if isGroupEmpty(group) { return }
        let remaining = deadline.timeIntervalSinceNow
        if remaining <= 0 { return }
        await withCheckedContinuation { (cont: CheckedContinuation<Void, Never>) in
            let once = AtomicOnce()
            group.notify(queue: DispatchQueue.global(qos: .userInitiated)) {
                if once.tryFire() { cont.resume() }
            }
            DispatchQueue.global(qos: .userInitiated).asyncAfter(deadline: .now() + remaining) {
                if once.tryFire() { cont.resume() }
            }
        }
    }
}

private final class AtomicOnce: @unchecked Sendable {
    private let lock = NSLock()
    private var fired = false

    func tryFire() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if fired { return false }
        fired = true
        return true
    }
}

/// Manages one client connection (Unix socket or stdio): enforces bounded line length and in-flight task count,
/// tracks all in-flight tasks, and cancels them immediately upon EOF, error, or graceful server shutdown.
final class ConnectionSession: @unchecked Sendable {
    let id = UUID()
    private let inFD: Int32
    private let outFD: Int32
    private let ownsSocketFD: Bool
    private let maxLineBytes: Int
    private let maxInFlight: Int
    private let disconnectGraceSeconds: TimeInterval
    private let handler: @Sendable (String) async -> String
    private let writer: LineWriter
    private let onClosed: @Sendable (UUID) -> Void
    private let onNaturalEOF: (@Sendable () -> Void)?

    private let wakeReadFD: Int32
    private let lock = NSLock()
    private var wakeWriteFD: Int32
    private var stopping = false
    private var externalShutdown = false
    private var tasks: [UUID: Task<Void, Never>] = [:]
    /// In-flight request ids (serialized JSON id) to their task, so `{"method":"cancel","params":{"id":…}}` can stop one.
    private var requestTasks: [String: UUID] = [:]
    /// Tasks stopped by a `cancel` request still write their response; tasks stopped by shutdown do not.
    private var cancelledByRequest: Set<UUID> = []
    private let tasksGroup = DispatchGroup()
    private let loopGroup = DispatchGroup()

    init?(
        inFD: Int32,
        outFD: Int32,
        ownsSocketFD: Bool,
        maxLineBytes: Int,
        maxInFlight: Int,
        disconnectGraceSeconds: TimeInterval,
        handler: @escaping @Sendable (String) async -> String,
        onClosed: @escaping @Sendable (UUID) -> Void,
        onNaturalEOF: (@Sendable () -> Void)? = nil
    ) {
        guard let wakePipe = SocketServer.makeWakePipe() else { return nil }
        self.inFD = inFD
        self.outFD = outFD
        self.ownsSocketFD = ownsSocketFD
        self.maxLineBytes = maxLineBytes
        self.maxInFlight = maxInFlight
        self.disconnectGraceSeconds = disconnectGraceSeconds
        self.handler = handler
        self.writer = LineWriter(fd: outFD)
        self.onClosed = onClosed
        self.onNaturalEOF = onNaturalEOF
        self.wakeReadFD = wakePipe.readFD
        self.wakeWriteFD = wakePipe.writeFD
    }

    func start() {
        loopGroup.enter()
        let t = Thread { [self] in
            self.runLoop()
        }
        t.name = ownsSocketFD ? "nex-computer.conn" : "nex-computer.stdio"
        t.start()
    }

    /// Initiates external graceful shutdown: stops accepting new requests, cancels all in-flight tasks,
    /// wakes the read loop, and suppresses `onNaturalEOF`.
    func requestShutdown() {
        let tasksToCancel = markStopping(external: true)
        for task in tasksToCancel {
            task.cancel()
        }
    }

    func waitForShutdown(until deadline: Date) {
        let loopDeadline = max(deadline, Date().addingTimeInterval(0.2))
        _ = SocketServer.waitGroup(loopGroup, until: loopDeadline)
        _ = SocketServer.waitGroup(tasksGroup, until: deadline)
    }

    func waitForShutdownAsync(until deadline: Date) async {
        let loopDeadline = max(deadline, Date().addingTimeInterval(0.2))
        await SocketServer.waitGroupAsync(loopGroup, until: loopDeadline)
        await SocketServer.waitGroupAsync(tasksGroup, until: deadline)
    }

    private var isStopping: Bool {
        lock.lock()
        defer { lock.unlock() }
        return stopping
    }

    private var isExternalShutdown: Bool {
        lock.lock()
        defer { lock.unlock() }
        return externalShutdown
    }

    private func markStopping(external: Bool) -> [Task<Void, Never>] {
        lock.lock()
        stopping = true
        if external { externalShutdown = true }
        let active = Array(tasks.values)
        let wfd = wakeWriteFD
        lock.unlock()

        writer.invalidate()
        if ownsSocketFD {
            _ = Darwin.shutdown(inFD, SHUT_RDWR)
        }
        if wfd >= 0 {
            var byte: UInt8 = 1
            _ = Darwin.write(wfd, &byte, 1)
        }
        return active
    }

    private func abortFromWriteFailure() {
        let active = markStopping(external: false)
        for task in active {
            task.cancel()
        }
    }

    private func taskFinished(_ taskId: UUID) {
        lock.lock()
        tasks.removeValue(forKey: taskId)
        cancelledByRequest.remove(taskId)
        if let key = requestTasks.first(where: { $0.value == taskId })?.key { requestTasks.removeValue(forKey: key) }
        lock.unlock()
        tasksGroup.leave()
    }

    private func wasCancelledByRequest(_ taskId: UUID) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return cancelledByRequest.contains(taskId)
    }

    /// Handles `cancel` inline (it must not queue behind the request it stops). Returns the response line.
    private func cancelRequest(id: JSONValue, target: JSONValue?) -> String {
        guard let target, target != .null else {
            return Wire.errorLine(id: id, code: "invalid_request", message: "cancel needs params.id")
        }
        lock.lock()
        let taskId = requestTasks[target.serialized()]
        let task = taskId.flatMap { tasks[$0] }
        if let taskId, task != nil { cancelledByRequest.insert(taskId) }
        lock.unlock()
        task?.cancel()
        return Wire.resultLine(id: id, ["cancelled": .bool(task != nil)])
    }

    private func dispatchLine(_ line: String) -> Bool {
        lock.lock()
        if stopping {
            lock.unlock()
            return false
        }
        if tasks.count >= maxInFlight {
            lock.unlock()
            let reqId = (try? JSONValue.parse(line))?["id"] ?? .null
            let errResp = Wire.errorLine(
                id: reqId,
                code: "too_many_requests",
                message: "too many in-flight requests on this connection (limit \(maxInFlight))"
            )
            let queued = writer.tryEnqueueWrite(errResp, maxPending: maxInFlight) { [weak self] in
                self?.abortFromWriteFailure()
            }
            return queued
        }

        let request = try? JSONValue.parse(line)
        let requestId = request?["id"] ?? .null
        if request?["method"]?.stringValue == "cancel" {
            lock.unlock()
            let response = cancelRequest(id: requestId, target: request?["params"]?["id"])
            return writer.tryEnqueueWrite(response, maxPending: max(maxInFlight * 2, 16)) { [weak self] in
                self?.abortFromWriteFailure()
            }
        }

        let taskId = UUID()
        if requestId != .null { requestTasks[requestId.serialized()] = taskId }
        tasksGroup.enter()
        let task = Task.detached { [weak self, handler = self.handler] in
            defer {
                self?.taskFinished(taskId)
            }
            if Task.isCancelled && self?.wasCancelledByRequest(taskId) != true { return }
            let response = await handler(line)
            if Task.isCancelled && self?.wasCancelledByRequest(taskId) != true { return }
            guard let self, !self.isStopping else { return }
            let wrote = await self.writer.writeAsync(response, maxPending: max(self.maxInFlight * 2, 16))
            if !wrote {
                self.abortFromWriteFailure()
            }
        }
        tasks[taskId] = task
        lock.unlock()
        return true
    }

    private func runLoop() {
        let lines = LineBuffer()
        var buf = [UInt8](repeating: 0, count: 65536)

        while !isStopping {
            var fds = [
                pollfd(fd: inFD, events: Int16(POLLIN), revents: 0),
                pollfd(fd: wakeReadFD, events: Int16(POLLIN), revents: 0),
            ]
            let pr = poll(&fds, 2, -1)
            if pr < 0 {
                if errno == EINTR { continue }
                break
            }
            if (fds[1].revents & Int16(POLLIN | POLLHUP | POLLERR)) != 0 || isStopping {
                break
            }
            if (fds[0].revents & Int16(POLLNVAL)) != 0 {
                break
            }
            if (fds[0].revents & Int16(POLLIN | POLLHUP | POLLERR)) == 0 {
                continue
            }

            let n = read(inFD, &buf, buf.count)
            if n < 0 {
                if errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK { continue }
                break
            }
            if n == 0 {
                break
            }

            let parsedLines: [String]
            do {
                parsedLines = try lines.appendChecked(Data(buf[0 ..< n]), maxLineBytes: maxLineBytes)
            } catch {
                // Line exceeded maxLineBytes: disconnect immediately and cancel in-flight tasks.
                break
            }

            var keepReading = true
            for line in parsedLines {
                if !dispatchLine(line) {
                    keepReading = false
                    break
                }
            }
            if !keepReading { break }
        }

        // Teardown: cancel all in-flight tasks on this connection.
        let tasksToCancel = markStopping(external: false)
        for task in tasksToCancel {
            task.cancel()
        }

        // For Unix sockets we own the fd: shutdown(SHUT_RDWR) above unblocked any stalled write; drain the write
        // queue before closing fd so no write can ever touch a recycled descriptor.
        if ownsSocketFD {
            writer.drainAsyncQueue()
            close(inFD)
        }

        // Safely close wakeup pipe descriptors.
        lock.lock()
        let wfd = wakeWriteFD
        wakeWriteFD = -1
        lock.unlock()
        if wfd >= 0 { close(wfd) }
        close(wakeReadFD)

        // Signal that the read loop and FD teardown are complete before waiting on cancelling tasks so an external
        // `shutdown(timeout:)` never blocks on a stale per-connection grace wait.
        loopGroup.leave()

        if !isExternalShutdown {
            // Wait up to disconnectGraceSeconds for cancelled tasks to release held input / restore focus.
            _ = tasksGroup.wait(timeout: .now() + max(0, disconnectGraceSeconds))
        }

        onClosed(id)

        if !isExternalShutdown {
            onNaturalEOF?()
        }
    }
}

/// `stdio` mode: the embedded transport NexBot uses. Requests on stdin, responses on stdout; cancels in-flight
/// tasks and waits briefly for cleanup before exiting on EOF (when the parent goes away).
public enum StdioServer {
    private static let lock = NSLock()
    private static var activeSession: ConnectionSession?

    public static func start() {
        Wire.mode = "embedded"
        _ = startSession(inFD: STDIN_FILENO, outFD: STDOUT_FILENO) {
            exit(0)
        }
    }

    @discardableResult
    static func startSession(
        inFD: Int32,
        outFD: Int32,
        maxLineBytes: Int = SocketServer.defaultMaxLineBytes,
        maxInFlight: Int = SocketServer.defaultMaxInFlightPerConnection,
        disconnectGraceSeconds: TimeInterval = SocketServer.defaultShutdownTimeoutSeconds,
        handler: @escaping @Sendable (String) async -> String = { await Wire.handle(line: $0) },
        onEOF: @escaping @Sendable () -> Void
    ) -> ConnectionSession? {
        guard let session = ConnectionSession(
            inFD: inFD,
            outFD: outFD,
            ownsSocketFD: false,
            maxLineBytes: maxLineBytes,
            maxInFlight: maxInFlight,
            disconnectGraceSeconds: disconnectGraceSeconds,
            handler: handler,
            onClosed: { id in
                lock.lock()
                if activeSession?.id == id { activeSession = nil }
                lock.unlock()
            },
            onNaturalEOF: onEOF
        ) else {
            return nil
        }

        lock.lock()
        let previous = activeSession
        activeSession = session
        lock.unlock()
        previous?.requestShutdown()

        session.start()
        return session
    }

    private static func takeActiveSession() -> ConnectionSession? {
        lock.lock()
        defer { lock.unlock() }
        let session = activeSession
        activeSession = nil
        return session
    }

    /// Gracefully stops the active stdio server: stops reading new requests, cancels in-flight tasks,
    /// waits up to `timeout` seconds (default 2.0s; safe on both main and background threads) for cleanup,
    /// and returns without invoking `exit(0)`.
    public static func shutdown(timeout: TimeInterval = SocketServer.defaultShutdownTimeoutSeconds) {
        guard let session = takeActiveSession() else { return }
        session.requestShutdown()
        let deadline = Date().addingTimeInterval(max(0, timeout))
        session.waitForShutdown(until: deadline)
    }

    /// Async variant of `shutdown(timeout:)`.
    public static func shutdownAsync(timeout: TimeInterval = SocketServer.defaultShutdownTimeoutSeconds) async {
        guard let session = takeActiveSession() else { return }
        session.requestShutdown()
        let deadline = Date().addingTimeInterval(max(0, timeout))
        await session.waitForShutdownAsync(until: deadline)
    }
}

/// Minimal blocking client for the CLI and tests.
public enum SocketClient {
    enum SocketProbeResult: Equatable {
        case alive
        case stale
        case unavailable(Int32)
    }

    static func makeTimeval(_ seconds: TimeInterval) -> timeval {
        let clamped = max(seconds, 0.001)
        let sec = Int(clamped)
        let usec = Int32((clamped - Double(sec)) * 1_000_000)
        return timeval(tv_sec: sec, tv_usec: (sec == 0 && usec == 0) ? 1000 : usec)
    }

    static func address(_ path: String) throws -> sockaddr_un {
        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(path.utf8)
        guard bytes.count < MemoryLayout.size(ofValue: addr.sun_path) else {
            throw ToolError("socket_failed", "socket path too long: \(path)")
        }
        withUnsafeMutableBytes(of: &addr.sun_path) { raw in
            for (i, b) in bytes.enumerated() { raw[i] = b }
            raw[bytes.count] = 0
        }
        return addr
    }

    static func probeSocket(path: String) -> SocketProbeResult {
        guard var addr = try? address(path) else { return .unavailable(ENAMETOOLONG) }
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { return .unavailable(errno) }
        let ok = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        if ok == 0 {
            close(fd)
            return .alive
        }
        let err = errno
        close(fd)
        if err == ECONNREFUSED || err == ENOENT {
            return .stale
        }
        return .unavailable(err)
    }

    static func connect(path: String) -> Int32? {
        guard var addr = try? address(path) else { return nil }
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { return nil }
        let ok = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        if ok != 0 {
            close(fd)
            return nil
        }
        var on: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &on, socklen_t(MemoryLayout<Int32>.size))
        return fd
    }

    public static func isAlive(path: String) -> Bool {
        probeSocket(path: path) == .alive
    }

    /// Sends one request and waits for its response line.
    public static func request(path: String, method: String, params: JSONValue? = nil, timeout: TimeInterval = 120) throws -> JSONValue {
        guard let fd = connect(path: path) else {
            throw ToolError("daemon_unreachable", "no nex-computer daemon at \(path)")
        }
        defer { close(fd) }
        var tv = makeTimeval(timeout)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
        var req: [String: JSONValue] = ["id": 1, "method": .string(method)]
        if let params { req["params"] = params }
        guard LineWriter(fd: fd).write(JSONValue.object(req).serialized()) else {
            throw ToolError("daemon_unreachable", "write to \(path) failed")
        }
        let lines = LineBuffer()
        var buf = [UInt8](repeating: 0, count: 65536)
        while true {
            let n = read(fd, &buf, buf.count)
            if n < 0 && errno == EINTR { continue }
            if n <= 0 { throw ToolError("daemon_unreachable", "connection closed before a response") }
            if let line = lines.append(Data(buf[0 ..< n])).first {
                let response = try JSONValue.parse(line)
                if let err = response["error"] {
                    throw ToolError(err["code"]?.stringValue ?? "error", err["message"]?.stringValue ?? "request failed")
                }
                return response["result"] ?? .null
            }
        }
    }
}
