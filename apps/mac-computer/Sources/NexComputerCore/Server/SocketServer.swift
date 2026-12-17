import Darwin
import Foundation

/// The standalone daemon's Unix-socket server. The default socket directory is maintained at 0700, custom parent
/// directories are validated (owner-only, not group/other-writable) without mutating their permissions, the socket
/// itself is 0600, and only peers with our uid are served.
public final class SocketServer: @unchecked Sendable {
    public static let defaultMaxConnections = 32
    public static let defaultMaxLineBytes = LineBuffer.defaultMaxLineBytes
    public static let defaultMaxInFlightPerConnection = 32
    /// Dedicated small cap for concurrent/queued `cancel` control requests per connection so
    /// emergency stop works even when normal request slots are full, while preventing cancel flooding.
    public static let defaultMaxInFlightCancelsPerConnection = 8
    public static let defaultWriteTimeoutSeconds: TimeInterval = 5.0
    public static let defaultShutdownTimeoutSeconds: TimeInterval = 2.0

    typealias ParsedRequestHandler = @Sendable (_ line: String, _ parsedRequest: JSONValue?, _ requestId: JSONValue) async -> String

    struct SocketIdentity: Equatable {
        let dev: dev_t
        let ino: ino_t
    }

    public let path: String
    private let defaultDirectory: String
    private let maxConnections: Int
    private let maxLineBytes: Int
    private let maxInFlightPerConnection: Int
    private let maxInFlightCancelsPerConnection: Int
    private let writeTimeoutSeconds: TimeInterval
    private let requestHandler: ParsedRequestHandler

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
            maxInFlightCancelsPerConnection: Self.defaultMaxInFlightCancelsPerConnection,
            writeTimeoutSeconds: Self.defaultWriteTimeoutSeconds,
            parsedRequestHandler: { line, parsed, requestId in
                await Wire.handle(line: line, parsedRequest: parsed, requestId: requestId)
            }
        )
    }

    convenience init(
        path: String,
        defaultDirectory: String = SocketServer.defaultSocketDirectory,
        maxConnections: Int = SocketServer.defaultMaxConnections,
        maxLineBytes: Int = SocketServer.defaultMaxLineBytes,
        maxInFlightPerConnection: Int = SocketServer.defaultMaxInFlightPerConnection,
        maxInFlightCancelsPerConnection: Int = SocketServer.defaultMaxInFlightCancelsPerConnection,
        writeTimeoutSeconds: TimeInterval = SocketServer.defaultWriteTimeoutSeconds,
        requestHandler: @escaping @Sendable (String) async -> String
    ) {
        self.init(
            path: path,
            defaultDirectory: defaultDirectory,
            maxConnections: maxConnections,
            maxLineBytes: maxLineBytes,
            maxInFlightPerConnection: maxInFlightPerConnection,
            maxInFlightCancelsPerConnection: maxInFlightCancelsPerConnection,
            writeTimeoutSeconds: writeTimeoutSeconds,
            parsedRequestHandler: { line, _, _ in
                await requestHandler(line)
            }
        )
    }

    init(
        path: String,
        defaultDirectory: String = SocketServer.defaultSocketDirectory,
        maxConnections: Int = SocketServer.defaultMaxConnections,
        maxLineBytes: Int = SocketServer.defaultMaxLineBytes,
        maxInFlightPerConnection: Int = SocketServer.defaultMaxInFlightPerConnection,
        maxInFlightCancelsPerConnection: Int = SocketServer.defaultMaxInFlightCancelsPerConnection,
        writeTimeoutSeconds: TimeInterval = SocketServer.defaultWriteTimeoutSeconds,
        parsedRequestHandler: @escaping ParsedRequestHandler = { line, parsed, requestId in
            await Wire.handle(line: line, parsedRequest: parsed, requestId: requestId)
        }
    ) {
        self.path = path
        self.defaultDirectory = defaultDirectory
        self.maxConnections = max(1, maxConnections)
        self.maxLineBytes = max(64, maxLineBytes)
        self.maxInFlightPerConnection = max(1, maxInFlightPerConnection)
        self.maxInFlightCancelsPerConnection = max(1, maxInFlightCancelsPerConnection)
        self.writeTimeoutSeconds = max(0.05, writeTimeoutSeconds)
        self.requestHandler = parsedRequestHandler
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

    static func startLockPath(forSocketPath path: String) -> String {
        path + ".lock"
    }

    /// Acquires an exclusive process-level `flock` inside the already-validated socket directory.
    /// The lock file is never unlinked so all concurrent contenders synchronize on the same inode.
    static func acquireStartLock(forSocketPath path: String) throws -> Int32 {
        let lockPath = startLockPath(forSocketPath: path)
        let fd = open(lockPath, O_CREAT | O_RDWR | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else {
            throw ToolError("socket_failed", "open lock \(lockPath): \(String(cString: strerror(errno)))")
        }
        var st = stat()
        guard fstat(fd, &st) == 0,
              (st.st_mode & S_IFMT) == S_IFREG,
              st.st_uid == getuid()
        else {
            close(fd)
            throw ToolError("socket_failed", "invalid startup lock file at \(lockPath)")
        }
        if (st.st_mode & 0o777) != 0o600 {
            guard fchmod(fd, 0o600) == 0 else {
                let err = errno
                close(fd)
                throw ToolError("socket_failed", "fchmod(\(lockPath), 0600): \(String(cString: strerror(err)))")
            }
        }
        while flock(fd, LOCK_EX) != 0 {
            let err = errno
            if err == EINTR { continue }
            close(fd)
            throw ToolError("socket_failed", "flock(\(lockPath)): \(String(cString: strerror(err)))")
        }
        return fd
    }

    static func releaseStartLock(_ fd: Int32) {
        _ = flock(fd, LOCK_UN)
        close(fd)
    }

    /// Re-verifies dev/inode/owner/type via `lstat` immediately before unlinking a stale socket.
    static func unlinkStaleSocket(path: String, expected: SocketIdentity) throws {
        var recheck = stat()
        if lstat(path, &recheck) != 0 {
            if errno == ENOENT { return }
            throw ToolError("socket_failed", "lstat(\(path)): \(String(cString: strerror(errno)))")
        }
        guard (recheck.st_mode & S_IFMT) == S_IFSOCK,
              recheck.st_uid == getuid(),
              recheck.st_dev == expected.dev,
              recheck.st_ino == expected.ino
        else {
            throw ToolError("socket_in_use", "socket at \(path) changed before stale cleanup")
        }
        if unlink(path) != 0 && errno != ENOENT {
            throw ToolError("socket_failed", "unlink(\(path)): \(String(cString: strerror(errno)))")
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
        var addr = try SocketClient.address(path)

        // Hold an exclusive flock across probe -> stale unlink -> bind -> chmod -> listen so concurrent
        // daemon launches never unlink another instance's freshly bound socket.
        let startLockFD = try Self.acquireStartLock(forSocketPath: path)
        defer { Self.releaseStartLock(startLockFD) }

        lock.lock()
        if started && !stopping {
            lock.unlock()
            throw ToolError("socket_failed", "socket server already running on \(path)")
        }
        lock.unlock()

        // Inspect existing path without following symlinks: only remove stale sockets owned by current user.
        var existingStat = stat()
        if lstat(path, &existingStat) == 0 {
            guard (existingStat.st_mode & S_IFMT) == S_IFSOCK else {
                throw ToolError("socket_failed", "refusing to overwrite non-socket path: \(path)")
            }
            guard existingStat.st_uid == getuid() else {
                throw ToolError("socket_failed", "refusing to remove socket not owned by current user: \(path)")
            }
            let existingIdentity = SocketIdentity(dev: existingStat.st_dev, ino: existingStat.st_ino)
            switch SocketClient.probeSocket(path: path) {
            case .alive:
                throw ToolError("socket_in_use", "another nex-computer daemon is serving \(path)")
            case .stale:
                try Self.unlinkStaleSocket(path: path, expected: existingIdentity)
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
        var listenFDOwned = false
        defer {
            if !listenFDOwned {
                close(fd)
            }
        }
        guard Self.setNonBlocking(fd) else {
            let err = errno
            throw ToolError("socket_failed", "fcntl(O_NONBLOCK): \(String(cString: strerror(err)))")
        }

        let bound = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                bind(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard bound == 0 else {
            let err = errno
            throw ToolError("socket_failed", "bind(\(path)): \(String(cString: strerror(err)))")
        }

        guard chmod(path, 0o600) == 0 else {
            let err = errno
            Self.unlinkIfOwnedSocket(path: path)
            throw ToolError("socket_failed", "chmod(\(path), 0600): \(String(cString: strerror(err)))")
        }

        var boundStat = stat()
        guard lstat(path, &boundStat) == 0,
              (boundStat.st_mode & S_IFMT) == S_IFSOCK,
              boundStat.st_uid == getuid(),
              (boundStat.st_mode & 0o777) == 0o600
        else {
            Self.unlinkIfOwnedSocket(path: path)
            throw ToolError("socket_failed", "failed to verify socket identity/permissions at \(path)")
        }
        let identity = SocketIdentity(dev: boundStat.st_dev, ino: boundStat.st_ino)

        guard listen(fd, Int32(max(maxConnections, 16))) == 0 else {
            let err = errno
            Self.unlinkIfMatches(path: path, expected: identity)
            throw ToolError("socket_failed", "listen(): \(String(cString: strerror(err)))")
        }

        guard let wakePipe = Self.makeWakePipe() else {
            let err = errno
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
        listenFDOwned = true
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
            maxInFlightCancels: maxInFlightCancelsPerConnection,
            disconnectGraceSeconds: Self.defaultShutdownTimeoutSeconds,
            parsedHandler: requestHandler,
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
    enum RequestPhase: Equatable {
        case queued
        case running
        case completed
    }

    private struct RequestEntry {
        let taskId: UUID
        let requestIdKey: String?
        var task: Task<Void, Never>?
        var phase: RequestPhase
        var cancelledByRequest: Bool
    }

    private enum StartDecision {
        case run
        case cancelledBeforeStart
        case drop
    }

    let id = UUID()
    private let inFD: Int32
    private let outFD: Int32
    private let ownsSocketFD: Bool
    private let maxLineBytes: Int
    private let maxInFlight: Int
    private let maxInFlightCancels: Int
    private let disconnectGraceSeconds: TimeInterval
    private let handler: SocketServer.ParsedRequestHandler
    private let writer: LineWriter
    private let onClosed: @Sendable (UUID) -> Void
    private let onNaturalEOF: (@Sendable () -> Void)?
    private let beforeTaskStart: (@Sendable (JSONValue) async -> Void)?
    private let beforeWriteResponse: (@Sendable (JSONValue) async -> Void)?
    private let socketShutdownOp: @Sendable (Int32) -> Void
    private let socketCloseOp: @Sendable (Int32) -> Void

    private let wakeReadFD: Int32
    private let lock = NSLock()
    private let fdLock = NSLock()
    private var activeSocketFD: Int32?
    private var didShutdownSocket = false
    private var wakeWriteFD: Int32
    private var stopping = false
    private var externalShutdown = false
    private var inFlightCancels = 0
    private var entries: [UUID: RequestEntry] = [:]
    /// In-flight request ids (serialized JSON id) to their task entry until response write finishes.
    private var requestTasks: [String: UUID] = [:]
    /// In-flight control request ids (serialized JSON id) tracked until their response write finishes.
    private var inFlightControlRequestIds: Set<String> = []
    private let tasksGroup = DispatchGroup()
    private let loopGroup = DispatchGroup()

    convenience init?(
        inFD: Int32,
        outFD: Int32,
        ownsSocketFD: Bool,
        maxLineBytes: Int,
        maxInFlight: Int,
        maxInFlightCancels: Int = SocketServer.defaultMaxInFlightCancelsPerConnection,
        disconnectGraceSeconds: TimeInterval,
        handler: @escaping @Sendable (String) async -> String,
        onClosed: @escaping @Sendable (UUID) -> Void,
        onNaturalEOF: (@Sendable () -> Void)? = nil
    ) {
        self.init(
            inFD: inFD,
            outFD: outFD,
            ownsSocketFD: ownsSocketFD,
            maxLineBytes: maxLineBytes,
            maxInFlight: maxInFlight,
            maxInFlightCancels: maxInFlightCancels,
            disconnectGraceSeconds: disconnectGraceSeconds,
            parsedHandler: { line, _, _ in await handler(line) },
            onClosed: onClosed,
            onNaturalEOF: onNaturalEOF
        )
    }

    init?(
        inFD: Int32,
        outFD: Int32,
        ownsSocketFD: Bool,
        maxLineBytes: Int,
        maxInFlight: Int,
        maxInFlightCancels: Int = SocketServer.defaultMaxInFlightCancelsPerConnection,
        disconnectGraceSeconds: TimeInterval,
        parsedHandler: @escaping SocketServer.ParsedRequestHandler,
        onClosed: @escaping @Sendable (UUID) -> Void,
        onNaturalEOF: (@Sendable () -> Void)? = nil,
        beforeTaskStart: (@Sendable (JSONValue) async -> Void)? = nil,
        beforeWriteResponse: (@Sendable (JSONValue) async -> Void)? = nil,
        socketShutdownOp: @escaping @Sendable (Int32) -> Void = { _ = Darwin.shutdown($0, SHUT_RDWR) },
        socketCloseOp: @escaping @Sendable (Int32) -> Void = { _ = Darwin.close($0) }
    ) {
        guard let wakePipe = SocketServer.makeWakePipe() else { return nil }
        self.inFD = inFD
        self.outFD = outFD
        self.ownsSocketFD = ownsSocketFD
        self.maxLineBytes = maxLineBytes
        self.maxInFlight = max(1, maxInFlight)
        self.maxInFlightCancels = max(1, maxInFlightCancels)
        self.disconnectGraceSeconds = disconnectGraceSeconds
        self.handler = parsedHandler
        self.writer = LineWriter(fd: outFD)
        self.onClosed = onClosed
        self.onNaturalEOF = onNaturalEOF
        self.beforeTaskStart = beforeTaskStart
        self.beforeWriteResponse = beforeWriteResponse
        self.socketShutdownOp = socketShutdownOp
        self.socketCloseOp = socketCloseOp
        self.wakeReadFD = wakePipe.readFD
        self.wakeWriteFD = wakePipe.writeFD
        self.activeSocketFD = ownsSocketFD ? inFD : nil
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

    func waitForLoopExit(until deadline: Date) -> Bool {
        SocketServer.waitGroup(loopGroup, until: deadline)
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

    private func shutdownSocketOnce() {
        fdLock.lock()
        defer { fdLock.unlock() }
        guard let fd = activeSocketFD, !didShutdownSocket else { return }
        didShutdownSocket = true
        socketShutdownOp(fd)
    }

    private func signalAndCloseWakeWriteOnce() {
        fdLock.lock()
        defer { fdLock.unlock() }
        let wfd = wakeWriteFD
        guard wfd >= 0 else { return }
        wakeWriteFD = -1
        var byte: UInt8 = 1
        _ = Darwin.write(wfd, &byte, 1)
        close(wfd)
    }

    private func closeOwnedSocketOnce() {
        fdLock.lock()
        let fd = activeSocketFD
        activeSocketFD = nil
        didShutdownSocket = true
        fdLock.unlock()
        if let fd {
            socketCloseOp(fd)
        }
    }

    /// Idempotent stop transition: only the first caller performs `writer.invalidate()`, socket `shutdown`,
    /// and wake-pipe signaling; subsequent callers (including late write-failure continuations) return immediately
    /// without touching any file descriptor.
    private func markStopping(external: Bool) -> [Task<Void, Never>] {
        lock.lock()
        if external { externalShutdown = true }
        let firstStop = !stopping
        stopping = true
        let active = firstStop ? entries.values.compactMap(\.task) : []
        lock.unlock()

        guard firstStop else { return [] }

        writer.invalidate()
        shutdownSocketOnce()
        signalAndCloseWakeWriteOnce()
        return active
    }

    func abortFromWriteFailure() {
        let active = markStopping(external: false)
        for task in active {
            task.cancel()
        }
    }

    private func taskFinished(_ taskId: UUID) {
        lock.lock()
        if let entry = entries.removeValue(forKey: taskId), let key = entry.requestIdKey {
            if requestTasks[key] == taskId {
                requestTasks.removeValue(forKey: key)
            }
        }
        lock.unlock()
        tasksGroup.leave()
    }

    private func transitionQueuedToRunning(_ taskId: UUID) -> StartDecision {
        lock.lock()
        defer { lock.unlock() }
        guard var entry = entries[taskId] else { return .drop }
        if stopping {
            entry.phase = .completed
            entries[taskId] = entry
            return .drop
        }
        if entry.cancelledByRequest {
            entry.phase = .completed
            entries[taskId] = entry
            return .cancelledBeforeStart
        }
        if Task.isCancelled {
            entry.phase = .completed
            entries[taskId] = entry
            return .drop
        }
        entry.phase = .running
        entries[taskId] = entry
        return .run
    }

    private func transitionRunningToCompleted(_ taskId: UUID) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard var entry = entries[taskId] else { return false }
        entry.phase = .completed
        entries[taskId] = entry
        if stopping { return false }
        if Task.isCancelled && !entry.cancelledByRequest { return false }
        return true
    }

    private enum CancelDecision {
        case duplicateId(response: String)
        case effective(response: String, taskToCancel: Task<Void, Never>?, idKey: String?)
        case ineffective(response: String, idKey: String?)
        case rateLimited(response: String, idKey: String?)
    }

    private func isRequestIdInFlightLocked(_ key: String) -> Bool {
        requestTasks[key] != nil || inFlightControlRequestIds.contains(key)
    }

    private func releaseControlRequestId(_ idKey: String?) {
        guard let idKey else { return }
        lock.lock()
        inFlightControlRequestIds.remove(idKey)
        lock.unlock()
    }

    private func releaseCancelSlot(idKey: String?) {
        lock.lock()
        if inFlightCancels > 0 { inFlightCancels -= 1 }
        if let idKey {
            inFlightControlRequestIds.remove(idKey)
        }
        lock.unlock()
    }

    /// Evaluates `cancel` under `lock`:
    /// 1. Rejects duplicate in-flight control/normal request ids without cancelling any target.
    /// 2. Immediately cancels an existing queued/running target that has not yet been cancelled,
    ///    regardless of `inFlightCancels` saturation (bounded by `maxInFlight`).
    /// 3. Applies `maxInFlightCancels` rate limiting only to ineffective cancels.
    private func evaluateCancelLocked(id: JSONValue, target: JSONValue?) -> CancelDecision {
        let idKey: String? = (id == .null) ? nil : id.serialized()
        if let idKey, isRequestIdInFlightLocked(idKey) {
            let dupResp = Wire.errorLine(
                id: id,
                code: "duplicate_request_id",
                message: "duplicate in-flight request id: \(idKey)"
            )
            return .duplicateId(response: dupResp)
        }

        if let target, target != .null {
            let targetKey = target.serialized()
            if let taskId = requestTasks[targetKey], var entry = entries[taskId] {
                switch entry.phase {
                case .queued where !entry.cancelledByRequest:
                    entry.cancelledByRequest = true
                    entry.phase = .completed
                    entries[taskId] = entry
                    if let idKey { inFlightControlRequestIds.insert(idKey) }
                    return .effective(
                        response: Wire.resultLine(id: id, ["cancelled": .bool(true)]),
                        taskToCancel: entry.task,
                        idKey: idKey
                    )
                case .running where !entry.cancelledByRequest:
                    entry.cancelledByRequest = true
                    entries[taskId] = entry
                    if let idKey { inFlightControlRequestIds.insert(idKey) }
                    return .effective(
                        response: Wire.resultLine(id: id, ["cancelled": .bool(true)]),
                        taskToCancel: entry.task,
                        idKey: idKey
                    )
                case .queued, .running, .completed:
                    break
                }
            }
        }

        if inFlightCancels >= maxInFlightCancels {
            if let idKey { inFlightControlRequestIds.insert(idKey) }
            let errResp = Wire.errorLine(
                id: id,
                code: "too_many_requests",
                message: "too many in-flight cancel requests on this connection (limit \(maxInFlightCancels))"
            )
            return .rateLimited(response: errResp, idKey: idKey)
        }

        inFlightCancels += 1
        if let idKey { inFlightControlRequestIds.insert(idKey) }
        let response: String
        if target == nil || target == .null {
            response = Wire.errorLine(id: id, code: "invalid_request", message: "cancel needs params.id")
        } else {
            response = Wire.resultLine(id: id, ["cancelled": .bool(false)])
        }
        return .ineffective(response: response, idKey: idKey)
    }

    private func handleCancelLine(id: JSONValue, target: JSONValue?) -> Bool {
        let controlQueueLimit = max(maxInFlightCancels * 2, 16)
        let effectiveQueueLimit = max(maxInFlight * 2, 16)
        lock.lock()
        if stopping {
            lock.unlock()
            return false
        }
        let decision = evaluateCancelLocked(id: id, target: target)
        lock.unlock()

        switch decision {
        case .duplicateId(let response):
            return writer.tryEnqueueControlWrite(response, maxPending: controlQueueLimit) { [weak self] ok in
                if !ok { self?.abortFromWriteFailure() }
            }
        case .effective(let response, let taskToCancel, let idKey):
            taskToCancel?.cancel()
            let queued = writer.tryEnqueueEffectiveCancelWrite(response, maxPending: effectiveQueueLimit) { [weak self] ok in
                self?.releaseControlRequestId(idKey)
                if !ok { self?.abortFromWriteFailure() }
            }
            if !queued {
                releaseControlRequestId(idKey)
            }
            return queued
        case .ineffective(let response, let idKey):
            let queued = writer.tryEnqueueControlWrite(response, maxPending: controlQueueLimit) { [weak self] ok in
                self?.releaseCancelSlot(idKey: idKey)
                if !ok { self?.abortFromWriteFailure() }
            }
            if !queued {
                releaseCancelSlot(idKey: idKey)
            }
            return queued
        case .rateLimited(let response, let idKey):
            let queued = writer.tryEnqueueControlWrite(response, maxPending: controlQueueLimit) { [weak self] ok in
                self?.releaseControlRequestId(idKey)
                if !ok { self?.abortFromWriteFailure() }
            }
            if !queued {
                releaseControlRequestId(idKey)
            }
            return queued
        }
    }

    private func runRequestTask(
        taskId: UUID,
        line: String,
        parsedRequest: JSONValue?,
        requestId: JSONValue,
        handler: @escaping SocketServer.ParsedRequestHandler
    ) async {
        defer {
            taskFinished(taskId)
        }

        if let beforeTaskStart {
            await beforeTaskStart(requestId)
        }

        let response: String
        switch transitionQueuedToRunning(taskId) {
        case .drop:
            return
        case .cancelledBeforeStart:
            response = Wire.errorLine(id: requestId, code: "user_aborted", message: "request cancelled")
        case .run:
            let res = await handler(line, parsedRequest, requestId)
            guard transitionRunningToCompleted(taskId) else { return }
            response = res
        }

        if let beforeWriteResponse {
            await beforeWriteResponse(requestId)
        }

        guard !isStopping else { return }
        let wrote = await writer.writeAsync(response, maxPending: max(maxInFlight * 2, 16))
        if !wrote {
            abortFromWriteFailure()
        }
    }

    private func dispatchLine(_ line: String) -> Bool {
        if isStopping {
            return false
        }

        let parsedRequest = try? JSONValue.parse(line)
        let requestId = parsedRequest?["id"] ?? .null
        // Recognize `cancel` before checking normal `maxInFlight` so emergency stop is never starved.
        if parsedRequest?["method"]?.stringValue == "cancel" {
            return handleCancelLine(id: requestId, target: parsedRequest?["params"]?["id"])
        }

        lock.lock()
        if stopping {
            lock.unlock()
            return false
        }
        let idKey: String? = (requestId == .null) ? nil : requestId.serialized()
        if let idKey, isRequestIdInFlightLocked(idKey) {
            lock.unlock()
            let dupResp = Wire.errorLine(
                id: requestId,
                code: "duplicate_request_id",
                message: "duplicate in-flight request id: \(idKey)"
            )
            return writer.tryEnqueueWrite(dupResp, maxPending: max(maxInFlight * 2, 16)) { [weak self] in
                self?.abortFromWriteFailure()
            }
        }
        if entries.count >= maxInFlight {
            lock.unlock()
            let errResp = Wire.errorLine(
                id: requestId,
                code: "too_many_requests",
                message: "too many in-flight requests on this connection (limit \(maxInFlight))"
            )
            return writer.tryEnqueueWrite(errResp, maxPending: max(maxInFlight * 2, 16)) { [weak self] in
                self?.abortFromWriteFailure()
            }
        }

        let taskId = UUID()
        entries[taskId] = RequestEntry(
            taskId: taskId,
            requestIdKey: idKey,
            task: nil,
            phase: .queued,
            cancelledByRequest: false
        )
        if let idKey {
            requestTasks[idKey] = taskId
        }
        tasksGroup.enter()
        let task = Task<Void, Never>.detached { [weak self, handler = self.handler] in
            await self?.runRequestTask(
                taskId: taskId,
                line: line,
                parsedRequest: parsedRequest,
                requestId: requestId,
                handler: handler
            )
        }
        entries[taskId]?.task = task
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

        // Ensure writer invalidation and socket shutdown have definitely happened before draining the write queue,
        // even if an external thread raced into `markStopping` first.
        writer.invalidate()
        shutdownSocketOnce()
        signalAndCloseWakeWriteOnce()

        // For Unix sockets we own the fd: shutdown(SHUT_RDWR) above unblocked any stalled write; drain the write
        // queue before atomically removing fd ownership and closing fd so no late callback can touch a recycled fd.
        if ownsSocketFD {
            writer.drainAsyncQueue()
            closeOwnedSocketOnce()
        }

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
        _ = startSession(
            inFD: STDIN_FILENO,
            outFD: STDOUT_FILENO,
            parsedHandler: { line, parsed, requestId in
                await Wire.handle(line: line, parsedRequest: parsed, requestId: requestId)
            },
            onEOF: {
                exit(0)
            }
        )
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
        startSession(
            inFD: inFD,
            outFD: outFD,
            maxLineBytes: maxLineBytes,
            maxInFlight: maxInFlight,
            disconnectGraceSeconds: disconnectGraceSeconds,
            parsedHandler: { line, _, _ in await handler(line) },
            onEOF: onEOF
        )
    }

    @discardableResult
    static func startSession(
        inFD: Int32,
        outFD: Int32,
        maxLineBytes: Int = SocketServer.defaultMaxLineBytes,
        maxInFlight: Int = SocketServer.defaultMaxInFlightPerConnection,
        maxInFlightCancels: Int = SocketServer.defaultMaxInFlightCancelsPerConnection,
        disconnectGraceSeconds: TimeInterval = SocketServer.defaultShutdownTimeoutSeconds,
        parsedHandler: @escaping SocketServer.ParsedRequestHandler,
        onEOF: @escaping @Sendable () -> Void
    ) -> ConnectionSession? {
        guard let session = ConnectionSession(
            inFD: inFD,
            outFD: outFD,
            ownsSocketFD: false,
            maxLineBytes: maxLineBytes,
            maxInFlight: maxInFlight,
            maxInFlightCancels: maxInFlightCancels,
            disconnectGraceSeconds: disconnectGraceSeconds,
            parsedHandler: parsedHandler,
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

/// Minimal blocking & cancellable async client for the CLI, MCP backend, and tests.
public enum SocketClient {
    /// Maximum bytes allowed for a single wire response line read from the daemon by CLI/MCP clients.
    /// Derived from the largest legitimate wire response:
    /// - 1 high-resolution JPEG screenshot (`ScreenCapture.defaultMaxDimension = 1280`,
    ///   `ScreenCapture.zoomMaxDimension = 1600`, or unscaled Retina capture; <= ~8 MiB raw JPEG -> <= ~11 MiB base64)
    /// - AX element tree text & structured metadata (`AXTreeWalker` 2000-node cap,
    ///   `Clipboard.maxTextLength = 20_000`, or `run_steps` summary; <= ~4 MiB)
    /// - JSON framing and string escaping overhead (~1 MiB)
    /// Total: 16 MiB, aligned with the TypeScript driver's 16 MiB response buffer cap in
    /// `server/personal-os/computer-native.ts`.
    public static let defaultMaxResponseLineBytes = 16 * 1024 * 1024

    enum SocketProbeResult: Equatable {
        case alive
        case stale
        case unavailable(Int32)
    }

    private final class CancellableRequestState: @unchecked Sendable {
        private let fdLock = NSLock()
        private var fd: Int32 = -1
        private var wakeWriteFD: Int32 = -1
        private var writer: LineWriter?
        private var cancelled = false
        private var cancelSent = false

        var isCancelled: Bool {
            fdLock.lock()
            defer { fdLock.unlock() }
            return cancelled
        }

        func attach(fd: Int32, wakeWriteFD: Int32, writer: LineWriter) -> Bool {
            fdLock.lock()
            defer { fdLock.unlock() }
            if cancelled {
                return false
            }
            self.fd = fd
            self.wakeWriteFD = wakeWriteFD
            self.writer = writer
            return true
        }

        /// Forwards a Wire `cancel` message for request id 1, half-closes the write side so the daemon sees EOF
        /// even if the cancel write stalls, and wakes the reader `poll` loop. Safe to call from any thread at any time.
        func cancel() {
            fdLock.lock()
            defer { fdLock.unlock() }
            cancelled = true
            if fd >= 0 && !cancelSent {
                cancelSent = true
                var shortTV = SocketClient.makeTimeval(0.2)
                setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &shortTV, socklen_t(MemoryLayout<timeval>.size))
                let cancelLine = JSONValue.object([
                    "id": 2,
                    "method": "cancel",
                    "params": ["id": 1],
                ]).serialized()
                _ = writer?.write(cancelLine)
                _ = Darwin.shutdown(fd, SHUT_WR)
            }
            if wakeWriteFD >= 0 {
                var byte: UInt8 = 1
                _ = Darwin.write(wakeWriteFD, &byte, 1)
            }
        }

        func detachAndClose() {
            fdLock.lock()
            let curFD = fd
            let curWake = wakeWriteFD
            let curWriter = writer
            fd = -1
            wakeWriteFD = -1
            writer = nil
            fdLock.unlock()

            curWriter?.invalidate()
            if curFD >= 0 { close(curFD) }
            if curWake >= 0 { close(curWake) }
        }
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

    /// Validates the `result` object returned for a `tools/call` Wire request.
    static func validateToolCallResult(_ result: JSONValue, completionOnError: Int = 1) throws {
        guard let obj = result.objectValue else {
            throw ToolError("protocol_error", "tools/call result must be a JSON object", completion: completionOnError)
        }
        guard obj["text"]?.stringValue != nil else {
            throw ToolError("protocol_error", "tools/call result missing string field 'text'", completion: completionOnError)
        }
        guard obj["isError"]?.boolValue != nil else {
            throw ToolError("protocol_error", "tools/call result missing boolean field 'isError'", completion: completionOnError)
        }
        guard let completion = obj["completion"]?.intValue, completion == 1 || completion == 2 else {
            throw ToolError("protocol_error", "tools/call result missing valid 'completion'", completion: completionOnError)
        }
        guard let images = obj["images"]?.arrayValue,
              images.allSatisfy({ $0["mimeType"]?.stringValue != nil && $0["dataBase64"]?.stringValue != nil })
        else {
            throw ToolError("protocol_error", "tools/call result has invalid 'images'", completion: completionOnError)
        }
        if let errorCode = obj["errorCode"], !errorCode.isNull, errorCode.stringValue == nil {
            throw ToolError("protocol_error", "tools/call result has invalid 'errorCode'", completion: completionOnError)
        }
    }

    private static func protocolErrorCompletion(method: String, params: JSONValue?) -> Int {
        guard method == "tools/call" else { return 1 }
        let name = params?["name"]?.stringValue
        let unknown = name.map { ToolRegistry.spec($0)?.isWrite ?? true } ?? true
        return unknown ? 2 : 1
    }

    /// Shared response validator for both synchronous CLI (`request`) and async MCP (`requestAsync`) paths.
    /// Enforces matching `id` and that exactly one of `result` or `error` is present.
    static func validateResponseLine(
        _ line: String,
        expectedId: JSONValue = .int(1),
        method: String,
        params: JSONValue? = nil
    ) throws -> JSONValue {
        let protocolCompletion = protocolErrorCompletion(method: method, params: params)
        let response: JSONValue
        do {
            response = try JSONValue.parse(line)
        } catch {
            throw ToolError("protocol_error", "daemon returned invalid JSON response", completion: protocolCompletion)
        }
        guard let obj = response.objectValue else {
            throw ToolError("protocol_error", "daemon response must be a JSON object", completion: protocolCompletion)
        }
        guard let responseId = obj["id"], responseId == expectedId else {
            throw ToolError("protocol_error", "daemon response id mismatch", completion: protocolCompletion)
        }
        let resultVal = obj["result"]
        let errorVal = obj["error"]
        guard (resultVal != nil) != (errorVal != nil) else {
            throw ToolError("protocol_error", "daemon response must contain exactly one of result or error", completion: protocolCompletion)
        }
        if let err = errorVal {
            guard let errObj = err.objectValue else {
                throw ToolError("protocol_error", "daemon response error must be an object", completion: protocolCompletion)
            }
            throw ToolError(
                errObj["code"]?.stringValue ?? "error",
                errObj["message"]?.stringValue ?? "request failed"
            )
        }
        let result = resultVal!
        if result.isNull {
            throw ToolError("protocol_error", "daemon response result must not be null", completion: protocolCompletion)
        }
        if method == "tools/call" {
            try validateToolCallResult(result, completionOnError: protocolCompletion)
        }
        return result
    }

    /// Sends one request and waits for its response line with a bounded line size limit.
    public static func request(
        path: String,
        method: String,
        params: JSONValue? = nil,
        timeout: TimeInterval = 120,
        maxResponseLineBytes: Int = defaultMaxResponseLineBytes
    ) throws -> JSONValue {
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
            let parsed: [String]
            do {
                parsed = try lines.appendChecked(Data(buf[0 ..< n]), maxLineBytes: maxResponseLineBytes)
            } catch LineBufferError.lineTooLong(let limit) {
                throw ToolError(
                    "protocol_error",
                    "daemon response line exceeded limit (\(limit) bytes)",
                    completion: protocolErrorCompletion(method: method, params: params)
                )
            }
            if let line = parsed.first {
                return try validateResponseLine(line, expectedId: .int(1), method: method, params: params)
            }
        }
    }

    /// Sends one request asynchronously and responds to Swift `Task` cancellation by forwarding Wire `cancel`
    /// and closing the backend socket connection. Also enforces `maxResponseLineBytes`.
    public static func requestAsync(
        path: String,
        method: String,
        params: JSONValue? = nil,
        timeout: TimeInterval = 120,
        maxResponseLineBytes: Int = defaultMaxResponseLineBytes
    ) async throws -> JSONValue {
        if Task.isCancelled {
            throw ToolError("user_aborted", "request cancelled")
        }
        let state = CancellableRequestState()
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (cont: CheckedContinuation<JSONValue, Error>) in
                DispatchQueue.global(qos: .userInitiated).async {
                    do {
                        let result = try performCancellableRequest(
                            path: path,
                            method: method,
                            params: params,
                            timeout: timeout,
                            maxResponseLineBytes: maxResponseLineBytes,
                            state: state
                        )
                        cont.resume(returning: result)
                    } catch {
                        cont.resume(throwing: error)
                    }
                }
            }
        } onCancel: {
            state.cancel()
        }
    }

    private static func performCancellableRequest(
        path: String,
        method: String,
        params: JSONValue?,
        timeout: TimeInterval,
        maxResponseLineBytes: Int,
        state: CancellableRequestState
    ) throws -> JSONValue {
        if state.isCancelled {
            throw ToolError("user_aborted", "request cancelled")
        }
        guard let fd = connect(path: path) else {
            throw ToolError("daemon_unreachable", "no nex-computer daemon at \(path)")
        }
        guard let wakePipe = SocketServer.makeWakePipe() else {
            close(fd)
            throw ToolError("daemon_unreachable", "failed to allocate wake pipe for \(path)")
        }
        let wakeReadFD = wakePipe.readFD
        defer { close(wakeReadFD) }

        var tv = makeTimeval(timeout)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))

        let writer = LineWriter(fd: fd)
        guard state.attach(fd: fd, wakeWriteFD: wakePipe.writeFD, writer: writer) else {
            close(fd)
            close(wakePipe.writeFD)
            throw ToolError("user_aborted", "request cancelled")
        }
        defer { state.detachAndClose() }

        var req: [String: JSONValue] = ["id": 1, "method": .string(method)]
        if let params { req["params"] = params }
        guard writer.write(JSONValue.object(req).serialized()) else {
            if state.isCancelled {
                throw ToolError("user_aborted", "request cancelled")
            }
            throw ToolError("daemon_unreachable", "write to \(path) failed")
        }

        let lines = LineBuffer()
        var buf = [UInt8](repeating: 0, count: 65536)
        let deadline = Date().addingTimeInterval(max(0.05, timeout))
        var cancelGraceDeadline: Date?

        while true {
            let now = Date()
            let activeDeadline = cancelGraceDeadline ?? deadline
            let remaining = activeDeadline.timeIntervalSince(now)
            if remaining <= 0 {
                if state.isCancelled {
                    throw ToolError("user_aborted", "request cancelled")
                }
                state.cancel()
                throw ToolError("daemon_unreachable", "request timed out waiting for \(path)")
            }

            let waitMs = Int32(min(Int64(ceil(remaining * 1000.0)), Int64(Int32.max)))
            var fds = [
                pollfd(fd: fd, events: Int16(POLLIN), revents: 0),
                pollfd(fd: wakeReadFD, events: Int16(POLLIN), revents: 0),
            ]
            let pr = poll(&fds, 2, max(1, waitMs))
            if pr < 0 {
                if errno == EINTR { continue }
                if state.isCancelled {
                    throw ToolError("user_aborted", "request cancelled")
                }
                throw ToolError("daemon_unreachable", "poll(\(path)): \(String(cString: strerror(errno)))")
            }
            if pr == 0 {
                continue
            }

            if (fds[1].revents & Int16(POLLIN | POLLHUP | POLLERR)) != 0 {
                // Drain wake pipe bytes so we do not spin while briefly waiting for the daemon's cancel ack / EOF.
                var drain = [UInt8](repeating: 0, count: 64)
                while read(wakeReadFD, &drain, drain.count) > 0 {}
                if state.isCancelled && cancelGraceDeadline == nil {
                    cancelGraceDeadline = Date().addingTimeInterval(0.2)
                }
            }

            if (fds[0].revents & Int16(POLLIN | POLLHUP | POLLERR)) == 0 {
                continue
            }

            let n = read(fd, &buf, buf.count)
            if n < 0 {
                if errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK { continue }
                if state.isCancelled {
                    throw ToolError("user_aborted", "request cancelled")
                }
                throw ToolError("daemon_unreachable", "connection error reading from \(path)")
            }
            if n == 0 {
                if state.isCancelled {
                    throw ToolError("user_aborted", "request cancelled")
                }
                throw ToolError("daemon_unreachable", "connection closed before a response")
            }

            let parsed: [String]
            do {
                parsed = try lines.appendChecked(Data(buf[0 ..< n]), maxLineBytes: maxResponseLineBytes)
            } catch LineBufferError.lineTooLong(let limit) {
                throw ToolError(
                    "protocol_error",
                    "daemon response line exceeded limit (\(limit) bytes)",
                    completion: protocolErrorCompletion(method: method, params: params)
                )
            }

            for line in parsed {
                if state.isCancelled {
                    // Cancel ack or cancelled response received; daemon has processed our Wire cancel.
                    throw ToolError("user_aborted", "request cancelled")
                }
                return try validateResponseLine(line, expectedId: .int(1), method: method, params: params)
            }
        }
    }
}
