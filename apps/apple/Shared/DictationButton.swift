import SwiftUI
@preconcurrency import AVFoundation
import NexClientKit
#if os(iOS)
import UIKit
#else
import AppKit
#endif

@MainActor
protocol DictationCapture: AnyObject {
    var permission: AVAuthorizationStatus { get }
    func requestPermission() async -> Bool
    func start(level: @escaping @Sendable (Double) -> Void) async throws -> AsyncThrowingStream<Data, Error>
    func stop()
}

extension DictationMicrophone: DictationCapture {
    var permission: AVAuthorizationStatus { AVCaptureDevice.authorizationStatus(for: .audio) }
    func requestPermission() async -> Bool { await AVCaptureDevice.requestAccess(for: .audio) }
}

@MainActor
final class DictationController: ObservableObject {
    enum Phase: Equatable { case idle, recording, finishing, editing }
    enum InputMode: Equatable { case hold, tap, keyboard, accessible }
    enum Zone: Equatable { case edit, cancel, send }
    enum ReleaseAction { case edit, send, draft }

    nonisolated static let maxSeconds = 300
    nonisolated static let warnSeconds = 280
    var cancelTarget = CGRect.null
    var sendTarget = CGRect.null
    private static let shortTapDuration: TimeInterval = 0.18
    private static let holdPromoteMs = 260
    private static let floatingHoldDuration: TimeInterval = 0.30
    nonisolated static let shortTapMove: CGFloat = 14
    private static let waitingMicMs = 600
    private static let interruptedMessage = "录音已中断，请重新按住说话"
    private static let tapInterruptedMessage = "听写已中断，请重试"
    private static let noSpeechMessage = "未识别到语音，请重试"
    private static let slowConnectMs = 1800
    private static let speechLevelThreshold = 0.12

    @Published private(set) var phase: Phase = .idle
    @Published private(set) var inputMode: InputMode = .hold
    @Published private(set) var showsOverlay = false
    @Published private(set) var isFloating = false
    @Published private(set) var zone: Zone = .edit
    @Published private(set) var micReady = false
    @Published private(set) var heardSpeech = false
    @Published private(set) var waitingMic = false
    @Published private(set) var slowConnect = false
    @Published private(set) var level = 0.0
    @Published private(set) var preview = ""
    @Published private(set) var editText = ""
    @Published private(set) var editError: String?
    private var editTouched = false
    @Published private(set) var existingDraft = ""
    @Published private(set) var elapsedSeconds = 0
    @Published private(set) var flashToken = 0

    @Published var canSend = true
    var isActive: Bool { phase != .idle }
    var isHandsFree: Bool { isActive && !isFloating && (inputMode == .tap || inputMode == .accessible) }
    var isFinishing: Bool { phase == .finishing }
    var isEditing: Bool { phase == .editing }
    var cancelling: Bool { zone == .cancel }
    private(set) var awaitingPermission = false

    private var id: UUID?
    private var socket: URLSessionCliSocket?
    private let mic: any DictationCapture
    private var capturing = false
    private var ready = false
    private var released: Bool { isFinishing || isEditing }
    private var finalText: String?
    private(set) var awaitingEditTranscript = false
    private var pointerStartedAt: Date?
    private var maxDragDistance: CGFloat = 0
    private var allowTapUpgrade = false
    private var insertionRange = NSRange(location: 0, length: 0)
    #if os(macOS)
    private weak var targetTextView: NSTextView?
    #endif
    private var lastAppliedDraft: String?
    private var draftDiverged = false
    private var holdPromoteTask: Task<Void, Never>?
    private var reader: Task<Void, Never>?
    private var writer: Task<Void, Never>?
    private var deadline: Task<Void, Never>?
    private var audioDeadline: Task<Void, Never>?
    private var statusCue: Task<Void, Never>?
    private var clock: Task<Void, Never>?
    private var readDraft: (@MainActor () -> String)?
    private var writeDraft: (@MainActor (String) -> Void)?
    private var onSendDraft: (@MainActor () -> Void)?
    private var onComplete: (@MainActor (String, Bool) -> Void)?
    private var onError: (@MainActor (String) -> Void)?

    /// Hold off presenting the editor until recognition succeeds when failures are handled by the composer.
    private let waitForFinalBeforeEditing: Bool

    init(waitForFinalBeforeEditing: Bool = false, mic: any DictationCapture = DictationMicrophone()) {
        self.waitForFinalBeforeEditing = waitForFinalBeforeEditing
        self.mic = mic
    }

    func begin(
        client: CoreClient,
        existingDraft: String,
        mode: InputMode,
        overlayImmediately: Bool = true,
        allowTapUpgrade: Bool = false,
        floating: Bool = false,
        readDraft: (@MainActor () -> String)? = nil,
        writeDraft: (@MainActor (String) -> Void)? = nil,
        onSendDraft: (@MainActor () -> Void)? = nil,
        onComplete: @escaping @MainActor (String, Bool) -> Void,
        onError: @escaping @MainActor (String) -> Void
    ) {
        guard id == nil else { return }
        let id = UUID()
        self.id = id
        self.readDraft = readDraft
        self.writeDraft = writeDraft
        self.onSendDraft = onSendDraft
        self.onComplete = onComplete
        self.onError = onError
        self.existingDraft = existingDraft
        let draftLength = (existingDraft as NSString).length
        self.insertionRange = NSRange(location: draftLength, length: 0)
        #if os(macOS)
        if let textView = NSApp.keyWindow?.firstResponder as? NSTextView,
           textView.string == existingDraft {
            self.targetTextView = textView
            let selected = textView.selectedRange()
            let location = min(max(0, selected.location), draftLength)
            self.insertionRange = NSRange(location: location, length: min(max(0, selected.length), draftLength - location))
        } else {
            self.targetTextView = nil
        }
        #endif
        self.isFloating = floating
        self.inputMode = mode
        self.showsOverlay = !floating && overlayImmediately && mode != .tap && mode != .accessible
        self.allowTapUpgrade = !floating && allowTapUpgrade && mode == .hold
        self.lastAppliedDraft = nil
        self.draftDiverged = false
        self.zone = .edit
        self.phase = .recording
        self.micReady = false
        self.heardSpeech = false
        self.waitingMic = false
        self.slowConnect = false
        let initialPermission = mic.permission
        self.awaitingPermission = initialPermission == .notDetermined
        self.level = 0
        self.preview = ""
        self.editText = ""
        self.elapsedSeconds = 0
        self.finalText = nil
        self.editTouched = false
        self.editError = nil
        self.pointerStartedAt = Date()
        self.maxDragDistance = 0

        #if os(iOS)
        UIImpactFeedbackGenerator(style: .medium).impactOccurred()
        #endif

        if !floating && mode == .hold && !self.showsOverlay && !self.awaitingPermission {
            holdPromoteTask = Task { [weak self] in
                do { try await Task.sleep(for: .milliseconds(Self.holdPromoteMs)) } catch { return }
                self?.promoteToHoldOverlay(id)
            }
        }

        clock = Task { [weak self] in
            while !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(1)) } catch { return }
                guard let self, self.id == id, !self.released else { return }
                self.elapsedSeconds += 1
            }
        }

        reader = Task { [self] in
            guard self.id == id, !released, !Task.isCancelled else { return }
            let permission = mic.permission
            let allowed: Bool
            if permission == .notDetermined {
                awaitingPermission = true
                allowed = await mic.requestPermission()
                guard self.id == id, !released, !Task.isCancelled else { return }
                awaitingPermission = false
            } else {
                allowed = permission == .authorized
            }
            guard allowed else { fail(id, error: DictationMicrophone.StartError.permissionDenied.rawValue); return }
            audioDeadline = Task { [weak self] in
                do { try await Task.sleep(for: .seconds(8)) } catch { return }
                guard let self, self.id == id, !self.released else { return }
                let startTimeout = self.isHandsFree ? "麦克风启动超时，请重试" : "麦克风启动超时，请重新按住说话"
                self.fail(id, error: self.capturing ? "麦克风未返回音频，请重试" : startTimeout)
            }
            statusCue = Task { [weak self] in
                do { try await Task.sleep(for: .milliseconds(Self.waitingMicMs)) } catch { return }
                guard let self, self.id == id, !self.released, !self.micReady else { return }
                self.waitingMic = true
            }
            // The handshake runs while AVFoundation activates the microphone. Start the RPC only after capture succeeds.
            let socket = client.dictationRequest().map { URLSessionCliSocket(request: $0) }
            self.socket = socket
            socket?.resume()
            let stream: AsyncThrowingStream<Data, Error>
            do {
                stream = try await mic.start { [weak self] value in
                    Task { @MainActor in
                        guard let self, self.id == id, !self.released else { return }
                        self.audioDeadline?.cancel(); self.audioDeadline = nil
                        self.micReady = true
                        self.waitingMic = false
                        if value >= Self.speechLevelThreshold { self.heardSpeech = true }
                        self.level = self.level * 0.35 + value * 0.65
                    }
                }
                guard self.id == id, !released, !Task.isCancelled else {
                    // A cancelled request may resume after a new one already owns the microphone.
                    if self.id == id { mic.stop() }
                    return
                }
                capturing = true
                micReady = true
                waitingMic = false
                statusCue?.cancel()
                if !ready {
                    statusCue = Task { [weak self] in
                        do { try await Task.sleep(for: .milliseconds(Self.slowConnectMs)) } catch { return }
                        guard let self, self.id == id, !self.released, !self.ready else { return }
                        self.slowConnect = true
                    }
                }
            } catch is CancellationError {
                return
            } catch {
                let failure = error as? DictationMicrophone.StartError ?? .cannotStart
                fail(id, error: failure.rawValue)
                return
            }

            guard let socket else { fail(id, error: "无法连接语音识别服务"); return }
            timeout(id, seconds: 15)
            do {
                try await socket.opened()
                guard self.socket === socket else { return }
                try await socket.sendAwaiting(.text(DictationProtocol.start))
                while self.socket === socket {
                    let message = try await socket.receive()
                    guard self.socket === socket else { return }
                    guard case .text(let text) = message,
                          let event = try? JSONDecoder().decode(DictationEvent.self, from: Data(text.utf8)) else {
                        fail(id, error: "听写协议不兼容，请更新客户端"); return
                    }
                    switch event {
                    case .ready:
                        guard !ready else { fail(id, error: "听写协议不兼容，请更新客户端"); return }
                        ready = true
                        deadline?.cancel()
                        statusCue?.cancel(); statusCue = nil
                        slowConnect = false
                        if released { timeout(id, seconds: 9) }
                        pump(stream, to: socket, id: id)
                    case .transcript(let words, let final):
                        guard ready else { fail(id, error: "听写协议不兼容，请更新客户端"); return }
                        statusCue?.cancel(); statusCue = nil
                        slowConnect = false
                        if final {
                            finalText = words
                            stopRecognition()
                            let hasWords = !words.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                            if isHandsFree {
                                deliver(id, text: words, send: false)
                            } else if isFinishing {
                                deliver(id, text: words, send: zone == .send && canSend)
                            } else if isEditing {
                                if !editTouched {
                                    if hasWords { editText = words }
                                    else if editText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                                        cancel(rollback: false)
                                        onError(Self.noSpeechMessage)
                                    }
                                }
                            } else if hasWords {
                                preview = words
                            }
                            return
                        } else if phase != .editing {
                            if !words.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                                || preview.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                                preview = words
                                if isHandsFree && phase == .recording {
                                    syncLiveDraft(words)
                                }
                            }
                        }
                    case .failure(let error):
                        fail(id, error: error)
                        return
                    }
                }
            } catch {
                fail(id, error: socket.closeCode == 4401 ? "登录已过期，请重新登录" : "语音识别连接失败")
            }
        }
    }

    private static func splice(_ base: String, range: NSRange, inserting text: String) -> String {
        let ns = base as NSString
        let location = min(max(0, range.location), ns.length)
        let length = min(max(0, range.length), ns.length - location)
        return ns.replacingCharacters(in: NSRange(location: location, length: length), with: text)
    }

    #if os(macOS)
    private static func restoreCaret(in textView: NSTextView?, expectedText: String, location: Int) {
        guard let textView else { return }
        Task { @MainActor [weak textView] in
            await Task.yield()
            guard let textView, textView.window?.firstResponder === textView, textView.string == expectedText else { return }
            let clamped = min(max(0, location), (expectedText as NSString).length)
            textView.setSelectedRange(NSRange(location: clamped, length: 0))
        }
    }
    #endif

    private func promoteToHoldOverlay(_ id: UUID) {
        guard self.id == id, !isFloating, phase == .recording, inputMode == .hold, !showsOverlay, !awaitingPermission else { return }
        holdPromoteTask = nil
        showsOverlay = true
    }

    private func syncLiveDraft(_ words: String) {
        guard isHandsFree, !draftDiverged, let readDraft, let writeDraft else { return }
        let expected = lastAppliedDraft ?? existingDraft
        guard readDraft() == expected else {
            draftDiverged = true
            return
        }
        let next = Self.splice(existingDraft, range: insertionRange, inserting: words)
        writeDraft(next)
        lastAppliedDraft = next
    }

    private func rollbackLiveDraft() {
        guard isHandsFree, !draftDiverged, let last = lastAppliedDraft, let readDraft, let writeDraft else { return }
        if readDraft() == last {
            writeDraft(existingDraft)
        }
        lastAppliedDraft = nil
    }

    func updateDrag(translation: CGSize, location: CGPoint) {
        guard id != nil, !isFloating, inputMode == .hold, !released, !awaitingPermission else { return }
        let distance = hypot(translation.width, translation.height)
        maxDragDistance = max(maxDragDistance, distance)
        if !showsOverlay {
            guard distance >= Self.shortTapMove else { return }
            holdPromoteTask?.cancel(); holdPromoteTask = nil
            showsOverlay = true
        }
        let nextZone: Zone
        if distance < Self.shortTapMove {
            nextZone = .edit
        } else if cancelTarget.contains(location) {
            nextZone = .cancel
        } else if canSend && sendTarget.contains(location) {
            nextZone = .send
        } else {
            nextZone = .edit
        }
        if nextZone != zone {
            zone = nextZone
            #if os(iOS)
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            #endif
        }
    }

    func endHold(translation: CGSize, location: CGPoint, heldDuration: TimeInterval? = nil, onShortTap: (() -> Void)? = nil) {
        guard let id, inputMode == .hold, !released else { return }
        holdPromoteTask?.cancel(); holdPromoteTask = nil
        let held = heldDuration ?? Date().timeIntervalSince(pointerStartedAt ?? Date())
        if isFloating {
            if held < Self.floatingHoldDuration || awaitingPermission {
                inputMode = .accessible
                zone = .edit
                return
            }
            finish(.draft)
            return
        }
        let moved = max(maxDragDistance, hypot(translation.width, translation.height))
        let tapThreshold = Double(Self.holdPromoteMs) / 1000.0
        if allowTapUpgrade && ((held < tapThreshold && moved < Self.shortTapMove) || awaitingPermission) {
            showsOverlay = false
            inputMode = .tap
            zone = .edit
            allowTapUpgrade = false
            #if os(iOS)
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            #endif
            if let finalText {
                deliver(id, text: finalText, send: false)
            } else if !preview.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                syncLiveDraft(preview)
            }
            return
        }
        if !showsOverlay { showsOverlay = true }
        updateDrag(translation: translation, location: location)
        if zone == .cancel { cancel(); return }
        if held < Self.shortTapDuration && maxDragDistance < Self.shortTapMove && preview.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            cancel()
            onShortTap?()
            return
        }
        finish(zone == .send ? .send : .edit)
    }

    func finish(_ action: ReleaseAction = .edit) {
        guard let id, !released else { return }
        holdPromoteTask?.cancel(); holdPromoteTask = nil
        let handsFree = isHandsFree
        let send = !handsFree && action == .send && canSend
        let edit = !handsFree && !isFloating && !send && action != .draft
        zone = send ? .send : .edit
        waitingMic = false
        slowConnect = false
        statusCue?.cancel(); statusCue = nil
        clock?.cancel(); clock = nil
        if let finalText {
            let hasFinal = !finalText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            if edit {
                if hasFinal {
                    editText = finalText
                    phase = .editing
                } else {
                    let report = onError
                    cancel(rollback: false)
                    report?(Self.noSpeechMessage)
                }
            } else {
                phase = .finishing
                deliver(id, text: finalText, send: send)
            }
            return
        }
        guard capturing else {
            if handsFree || isFloating {
                if !preview.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    deliver(id, text: preview, send: send)
                } else {
                    cancel()
                }
            } else {
                fail(id, error: "麦克风尚未就绪，请重新按住说话")
            }
            return
        }
        let hasPreview = !preview.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        if edit { editText = preview }
        awaitingEditTranscript = edit && (waitForFinalBeforeEditing || !hasPreview)
        phase = edit && !awaitingEditTranscript ? .editing : .finishing
        // Closing the mic ends the PCM stream. Keep the socket alive for the last transcript.
        mic.stop()
        capturing = false
        if ready { timeout(id, seconds: 9) }
    }

    func updateEditText(_ text: String) {
        guard isEditing, text != editText else { return }
        editTouched = true
        editError = nil
        editText = text
    }

    func confirmEdit() {
        guard let id, phase == .editing else { return }
        let text = editText
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        deliver(id, text: text, send: false)
    }

    func sendEdit() {
        guard let id, phase == .editing, canSend else { return }
        let text = editText
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        deliver(id, text: text, send: true)
    }

    private func stopRecognition() {
        audioDeadline?.cancel(); audioDeadline = nil
        deadline?.cancel(); deadline = nil
        statusCue?.cancel(); statusCue = nil
        clock?.cancel(); clock = nil
        reader?.cancel(); reader = nil
        writer?.cancel(); writer = nil
        mic.stop()
        socket?.cancel(); socket = nil
        capturing = false
        ready = false
        awaitingPermission = false
    }

    func interruptHold() {
        guard phase == .recording, inputMode == .hold else { return }
        if isFloating {
            #if os(macOS)
            if awaitingPermission {
                inputMode = .accessible
                zone = .edit
                return
            }
            #endif
            interrupt()
            return
        }
        #if os(macOS)
        if awaitingPermission && allowTapUpgrade && !showsOverlay {
            holdPromoteTask?.cancel(); holdPromoteTask = nil
            inputMode = .tap
            zone = .edit
            allowTapUpgrade = false
            return
        }
        #endif
        if zone == .cancel { cancel() }
        else if awaitingPermission { interrupt() }
        else if allowTapUpgrade && !showsOverlay && preview.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { cancel() }
        else { finish(.draft) }
    }

    func interrupt() {
        guard isActive else { return }
        let handsFree = isHandsFree
        let tapStyle = handsFree || (isFloating && inputMode != .hold)
        let keepLive = handsFree && lastAppliedDraft != nil && !preview.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let report = zone == .cancel || keepLive ? nil : onError
        cancel(rollback: !keepLive)
        report?(tapStyle ? Self.tapInterruptedMessage : Self.interruptedMessage)
    }

    func cancel() {
        cancel(rollback: true)
    }

    private func cancel(rollback: Bool) {
        guard id != nil || phase != .idle else { return }
        if rollback { rollbackLiveDraft() }
        id = nil
        holdPromoteTask?.cancel(); holdPromoteTask = nil
        stopRecognition()
        readDraft = nil
        writeDraft = nil
        onSendDraft = nil
        onComplete = nil
        onError = nil
        editError = nil
        finalText = nil
        awaitingEditTranscript = false
        pointerStartedAt = nil
        maxDragDistance = 0
        allowTapUpgrade = false
        insertionRange = NSRange(location: 0, length: 0)
        #if os(macOS)
        targetTextView = nil
        #endif
        lastAppliedDraft = nil
        draftDiverged = false
        cancelTarget = .null
        sendTarget = .null
        showsOverlay = false
        isFloating = false
        phase = .idle
        inputMode = .hold
        zone = .edit
        micReady = false
        heardSpeech = false
        waitingMic = false
        slowConnect = false
        level = 0
        preview = ""
        editText = ""
        existingDraft = ""
        elapsedSeconds = 0
    }

    private func pump(_ stream: AsyncThrowingStream<Data, Error>, to socket: URLSessionCliSocket, id: UUID) {
        writer = Task {
            do {
                for try await pcm in stream {
                    guard self.socket === socket else { return }
                    try await socket.sendAwaiting(.data(pcm))
                }
                if self.socket === socket && released {
                    try await socket.sendAwaiting(.text(DictationProtocol.stop))
                    if self.socket === socket { timeout(id, seconds: 9) }
                }
            } catch {
                fail(id, error: "听写中断，请重试")
            }
        }
    }

    private func timeout(_ id: UUID, seconds: Int) {
        deadline?.cancel()
        deadline = Task {
            do { try await Task.sleep(for: .seconds(seconds)) } catch { return }
            fail(id, error: "语音识别超时")
        }
    }

    private func deliver(_ id: UUID, text: String, send: Bool) {
        guard self.id == id else { return }
        if awaitingEditTranscript && !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            awaitingEditTranscript = false
            editText = text
            phase = .editing
            return
        }
        if isHandsFree {
            let resolved = text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? preview : text
            let report = onError
            guard !resolved.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                cancel(rollback: true)
                report?(Self.noSpeechMessage)
                return
            }
            var committedDraft: String?
            let caretLocation = insertionRange.location + (resolved as NSString).length
            #if os(macOS)
            let textView = targetTextView
            #endif
            if !draftDiverged, let readDraft, let writeDraft {
                let expected = lastAppliedDraft ?? existingDraft
                if readDraft() == expected {
                    let next = Self.splice(existingDraft, range: insertionRange, inserting: resolved)
                    writeDraft(next)
                    committedDraft = next
                }
            }
            cancel(rollback: false)
            flashToken += 1
            #if os(macOS)
            if let committedDraft {
                Self.restoreCaret(in: textView, expectedText: committedDraft, location: caretLocation)
            }
            #endif
            return
        }
        let done = onComplete
        let report = onError
        let readCurrent = readDraft
        let writeCurrent = writeDraft
        let sendDraft = onSendDraft
        let savedOriginal = existingDraft
        let savedRange = insertionRange
        let wasFloating = isFloating
        #if os(macOS)
        let textView = targetTextView
        #endif
        let interrupted = isFinishing && !wasFloating && !awaitingEditTranscript && zone != .send
        cancel(rollback: false)
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            report?(interrupted ? Self.interruptedMessage : Self.noSpeechMessage)
            return
        }
        if let readCurrent, let writeCurrent {
            let current = readCurrent()
            let range: NSRange
            if current == savedOriginal {
                range = savedRange
            } else {
                let currentLen = (current as NSString).length
                #if os(macOS)
                if let textView, textView.window?.firstResponder === textView, textView.string == current {
                    let live = textView.selectedRange()
                    let loc = min(max(0, live.location), currentLen)
                    range = NSRange(location: loc, length: min(max(0, live.length), currentLen - loc))
                } else {
                    range = NSRange(location: currentLen, length: 0)
                }
                #else
                range = NSRange(location: currentLen, length: 0)
                #endif
            }
            let next = Self.splice(current, range: range, inserting: text)
            let caretLocation = range.location + (text as NSString).length
            writeCurrent(next)
            if send {
                Task { @MainActor in
                    guard readCurrent() == next else { return }
                    sendDraft?()
                }
            } else {
                flashToken += 1
                #if os(macOS)
                Self.restoreCaret(in: textView, expectedText: next, location: caretLocation)
                #endif
            }
            return
        }
        if !send { flashToken += 1 }
        done?(text, send)
    }

    private func fail(_ id: UUID, error: String) {
        guard self.id == id, !Task.isCancelled else { return }
        if isEditing {
            stopRecognition()
            if !editTouched && editText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                let report = onError
                cancel(rollback: false)
                report?(error)
                return
            }
            if !editTouched { editError = error }
            return
        }
        let keepLive = isHandsFree && lastAppliedDraft != nil && !preview.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let report = onError
        cancel(rollback: !keepLive)
        report?(error)
    }
}

struct DictationButton: View {
    @ObservedObject var controller: DictationController
    let client: CoreClient
    @Binding var draft: String
    var disabled = false
    var floating = false
    var onSend: (@MainActor () -> Void)? = nil
    /// Called right before the transcript lands in the draft, so the composer does not take it for a paste.
    var onInsert: (@MainActor () -> Void)? = nil
    let onError: @MainActor (String) -> Void

    @State private var pointerStarted = false
    @GestureState private var dragging = false
    @FocusState private var focused: Bool
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var hovering = false
    @State private var pulse = false

    private var listeningLabel: String {
        if controller.isFinishing { return "识别中" }
        if controller.elapsedSeconds >= DictationController.warnSeconds {
            let remain = max(0, DictationController.maxSeconds - controller.elapsedSeconds)
            return "正在听 · \(remain)s"
        }
        return "正在听"
    }

    var body: some View {
        ZStack {
            if controller.isHandsFree {
                handsFreeControls
            } else {
                micKey
            }
        }
        .onChange(of: dragging) { _, down in
            guard !down else { return }
            pointerStarted = false
            guard controller.phase == .recording, controller.inputMode == .hold else { return }
            // SwiftUI resets GestureState for an interrupted drag without calling onEnded.
            Task { @MainActor in
                await Task.yield()
                if controller.phase == .recording && !dragging && controller.inputMode == .hold {
                    controller.interruptHold()
                }
            }
        }
        .onChange(of: disabled) { _, value in if value { controller.interrupt() } }
        .onChange(of: scenePhase) { _, phase in
            #if os(macOS)
            if phase != .active && !controller.isEditing && !(controller.awaitingPermission && !controller.showsOverlay) {
                controller.interrupt()
            }
            #else
            if phase != .active && !controller.isEditing { controller.interrupt() }
            #endif
        }
        .onDisappear { controller.cancel() }
    }

    private var handsFreeControls: some View {
        HStack(spacing: 4) {
            Button {
                controller.cancel()
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(Theme.muted)
                    .frame(width: 28, height: 28)
                    .background(Theme.nexAgentInset.opacity(0.85), in: Circle())
                    .contentShape(Circle()).hitSlop()
            }
            .buttonStyle(.plain)
            .keyboardShortcut(.escape, modifiers: [])
            .accessibilityLabel("取消听写")
            .help("取消听写")

            Button {
                controller.finish(.draft)
            } label: {
                HStack(spacing: 6) {
                    if controller.isFinishing {
                        ProgressView().controlSize(.mini)
                    } else {
                        let scale = controller.micReady
                            ? 0.85 + min(1.0, controller.level * 1.4) * 0.45
                            : (pulse && !reduceMotion ? 1.2 : 0.85)
                        Circle()
                            .fill(Theme.brand)
                            .frame(width: 7, height: 7)
                            .scaleEffect(scale)
                            .animation(reduceMotion ? nil : .easeOut(duration: 0.1), value: controller.level)
                    }
                    Text(listeningLabel)
                        .font(Theme.font(12, weight: .semibold).monospacedDigit())
                        .lineLimit(1)
                }
                .foregroundStyle(Theme.brand)
                .padding(.horizontal, 10)
                .frame(height: 30)
                .background(Theme.nexAgentSoft, in: Capsule())
                .overlay(Capsule().strokeBorder(Theme.brand.opacity(0.28), lineWidth: 1))
                .contentShape(Capsule())
            }
            .buttonStyle(.plain)
            .disabled(controller.isFinishing)
            .fixedSize()
            .accessibilityLabel(controller.isFinishing ? "等待识别结果" : "正在听，轻点结束听写")
            .help(controller.isFinishing ? "等待识别结果" : "点击结束听写")
            .onAppear {
                guard !reduceMotion else { return }
                withAnimation(.easeInOut(duration: 0.9).repeatForever(autoreverses: true)) {
                    pulse = true
                }
            }
            .onDisappear { pulse = false }
        }
        .fixedSize()
    }

    private var micKey: some View {
        ZStack {
            if controller.isFinishing { ProgressView().controlSize(.small) }
            else { Image(systemName: "mic") }
        }
        #if os(macOS)
        .font(.system(size: 14.5, weight: .regular))
        .frame(width: 32, height: 32)
        .foregroundStyle(controller.isActive ? Theme.brand : (hovering ? Theme.foreground : Theme.muted))
        .background(
            controller.isActive && !controller.isFinishing && !controller.isEditing
                ? Theme.nexAgentSoft
                : (hovering ? Theme.wash : .clear),
            in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        )
        .onHover { hovering = $0 }
        #else
        .frame(width: 34, height: 34)
        .foregroundStyle(controller.isActive ? Theme.brand : Theme.muted)
        #endif
        .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
        .chatHitTarget()
        .modifier(pointerInput)
        .focused($focused)
        .onChange(of: focused) { _, value in
            if !value && controller.phase == .recording && controller.inputMode == .keyboard {
                controller.cancel()
            }
        }
        .onKeyPress(keys: [.space, .return], phases: [.down, .up]) { press in
            if press.phase == .down { begin(.keyboard) }
            else if controller.phase == .recording && controller.inputMode == .keyboard { controller.finish(floating ? .draft : .edit) }
            return .handled
        }
        .onKeyPress(.escape) {
            guard controller.isActive else { return .ignored }
            controller.cancel()
            return .handled
        }
        .accessibilityLabel(controller.isEditing ? "编辑语音文字" : controller.isFinishing ? "等待识别结果" : controller.isActive ? "结束听写" : (floating ? "语音输入" : "轻点听写，长按说话"))
        .accessibilityAddTraits(.isButton)
        .accessibilityAction {
            if controller.phase == .recording && controller.inputMode == .accessible { controller.finish(.draft) }
            else { begin(.accessible) }
        }
        .accessibilityAction(named: "取消听写") { controller.cancel() }
        .opacity(disabled ? 0.5 : 1)
        .disabled(controller.isFinishing || controller.isEditing)
    }

    private var pointerInput: some ViewModifier {
        #if os(macOS)
        let disabledPress: (@MainActor () -> Void)? = (disabled && !controller.isActive)
            ? { @MainActor in onError("当前无法听写，请稍后重试") }
            : nil
        return MacHoldToTalk(
            isEnabled: !disabled && !controller.isActive,
            isTrackingHold: controller.phase == .recording && controller.inputMode == .hold,
            toolTip: floating ? "点击听写，或按住说话后松开填入" : "轻点听写，长按说话",
            press: { begin(.hold, overlayImmediately: false, allowTapUpgrade: !floating) },
            drag: { controller.updateDrag(translation: $0, location: $1) },
            release: { controller.endHold(translation: $0, location: $1, heldDuration: $2) },
            escape: { if controller.isActive && controller.inputMode == .hold { controller.cancel() } },
            interruptHold: { controller.interruptHold() },
            onDisabledPress: disabledPress
        )
        #else
        TouchHoldToTalk(gesture: DragGesture(minimumDistance: 0, coordinateSpace: .global)
            .updating($dragging) { _, state, _ in state = true }
            .onChanged { value in
                if !pointerStarted {
                    pointerStarted = true
                    begin(.hold, overlayImmediately: false, allowTapUpgrade: !floating)
                }
                controller.updateDrag(translation: value.translation, location: value.location)
            }
            .onEnded { value in
                pointerStarted = false
                controller.endHold(translation: value.translation, location: value.location)
            })
        #endif
    }

    private func begin(_ mode: DictationController.InputMode, overlayImmediately: Bool = true, allowTapUpgrade: Bool = false) {
        guard !controller.isActive else { return }
        guard !disabled else { onError("当前无法听写，请稍后重试"); return }
        controller.begin(
            client: client,
            existingDraft: draft,
            mode: mode,
            overlayImmediately: overlayImmediately,
            allowTapUpgrade: allowTapUpgrade,
            floating: floating,
            readDraft: { draft },
            writeDraft: { next in
                onInsert?()
                draft = next
            },
            onSendDraft: onSend,
            onComplete: { text, shouldSend in
                if !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    // Long dictation must not look like a paste: that turned the sent text into a pasted card
                    // that went out again with the next message.
                    onInsert?()
                    draft += text
                    if shouldSend {
                        // Like Web: send once, and only the draft this dictation produced.
                        let expected = draft
                        Task { @MainActor in
                            guard draft == expected else { return }
                            onSend?()
                        }
                    }
                }
            },
            onError: onError
        )
    }
}

#if os(macOS)

/// AppKit sends a held button's drags and release to the view that took the press, even after the
/// dictation overlay covers the window. A click never takes keyboard focus from the composer;
/// the key is focusable only through keyboard navigation.
private struct MacHoldToTalk: ViewModifier {
    let isEnabled: Bool
    let isTrackingHold: Bool
    let toolTip: String
    let press: @MainActor () -> Void
    /// Travel since the press, in SwiftUI's orientation (up is negative).
    let drag: @MainActor (CGSize, CGPoint) -> Void
    let release: @MainActor (CGSize, CGPoint, TimeInterval?) -> Void
    let escape: @MainActor () -> Void
    let interruptHold: @MainActor () -> Void
    let onDisabledPress: (@MainActor () -> Void)?

    func body(content: Content) -> some View {
        content
            .overlay {
                MacPressSurface(
                    isEnabled: isEnabled,
                    isTrackingHold: isTrackingHold,
                    toolTip: toolTip,
                    press: press,
                    drag: drag,
                    release: release,
                    escape: escape,
                    interruptHold: interruptHold,
                    onDisabledPress: onDisabledPress
                )
            }
            .focusable(interactions: .activate)
    }
}

private struct MacPressSurface: NSViewRepresentable {
    let isEnabled: Bool
    let isTrackingHold: Bool
    let toolTip: String
    let press: @MainActor () -> Void
    let drag: @MainActor (CGSize, CGPoint) -> Void
    let release: @MainActor (CGSize, CGPoint, TimeInterval?) -> Void
    let escape: @MainActor () -> Void
    let interruptHold: @MainActor () -> Void
    let onDisabledPress: (@MainActor () -> Void)?

    final class Surface: NSView {
        var isEnabled = true
        var press: @MainActor () -> Void = {}
        var drag: @MainActor (CGSize, CGPoint) -> Void = { _, _ in }
        var release: @MainActor (CGSize, CGPoint, TimeInterval?) -> Void = { _, _, _ in }
        var escape: @MainActor () -> Void = {}
        var interruptHold: @MainActor () -> Void = {}
        var onDisabledPress: (@MainActor () -> Void)?
        private var origin: NSPoint?
        private var originTimestamp: TimeInterval?
        private var monitor: Any?
        private var resignObserver: NSObjectProtocol?

        override var acceptsFirstResponder: Bool { false }
        override var mouseDownCanMoveWindow: Bool { false }
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

        private func travel(_ event: NSEvent) -> (CGSize, CGPoint)? {
            guard let origin, let content = window?.contentView else { return nil }
            // The overlay fills the content view, with SwiftUI's origin at its top left.
            let point = content.convert(event.locationInWindow, from: nil)
            let location = CGPoint(x: point.x - content.bounds.minX,
                                   y: content.isFlipped ? point.y - content.bounds.minY : content.bounds.maxY - point.y)
            return (CGSize(width: event.locationInWindow.x - origin.x, height: origin.y - event.locationInWindow.y), location)
        }

        override func mouseDown(with event: NSEvent) {
            guard event.type == .leftMouseDown else { return }
            guard isEnabled else {
                onDisabledPress?()
                return
            }
            guard origin == nil else { return }
            origin = event.locationInWindow
            originTimestamp = event.timestamp
            // The composer keeps keyboard focus during a hold, so Escape is taken here.
            monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
                guard event.keyCode == 53 else { return event }
                let handled = MainActor.assumeIsolated { () -> Bool in
                    guard let self, self.origin != nil else { return false }
                    self.endHold()
                    self.escape()
                    return true
                }
                return handled ? nil : event
            }
            if let window {
                resignObserver = NotificationCenter.default.addObserver(
                    forName: NSWindow.didResignKeyNotification,
                    object: window,
                    queue: .main
                ) { [weak self] _ in
                    MainActor.assumeIsolated {
                        guard let self, self.origin != nil else { return }
                        self.endHold()
                        self.interruptHold()
                    }
                }
            }
            press()
        }

        override func mouseDragged(with event: NSEvent) {
            if let (moved, location) = travel(event) { drag(moved, location) }
        }

        override func mouseUp(with event: NSEvent) {
            guard let (moved, location) = travel(event) else {
                endHold()
                return
            }
            let heldDuration = originTimestamp.map { max(0, event.timestamp - $0) }
            endHold()
            release(moved, location, heldDuration)
        }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if window == nil { endHold() }
        }

        func endHold() {
            origin = nil
            originTimestamp = nil
            if let monitor { NSEvent.removeMonitor(monitor) }
            monitor = nil
            if let resignObserver { NotificationCenter.default.removeObserver(resignObserver) }
            resignObserver = nil
        }
    }

    func makeNSView(context: Context) -> Surface {
        let view = Surface()
        view.toolTip = toolTip // The surface covers the key, so it carries the hover hint.
        return view
    }

    func updateNSView(_ view: Surface, context: Context) {
        view.isEnabled = isEnabled
        if view.toolTip != toolTip { view.toolTip = toolTip }
        view.press = press
        view.drag = drag
        view.release = release
        view.escape = escape
        view.interruptHold = interruptHold
        view.onDisabledPress = onDisabledPress
        if !isTrackingHold {
            view.endHold()
        }
    }

    static func dismantleNSView(_ view: Surface, coordinator: ()) { view.endHold() }
}
#else
private struct TouchHoldToTalk<Hold: Gesture>: ViewModifier {
    let gesture: Hold
    func body(content: Content) -> some View { content.gesture(gesture).focusable() }
}
#endif
