import SwiftUI
@preconcurrency import AVFoundation
import NexClientKit
#if os(iOS)
import UIKit
#else
import AppKit
#endif

@MainActor
final class DictationController: ObservableObject {
    enum Phase: Equatable { case idle, recording, finishing, editing }
    enum InputMode: Equatable { case hold, keyboard, accessible }
    enum Zone: Equatable { case edit, cancel, send }
    enum ReleaseAction { case edit, send, draft }

    nonisolated static let maxSeconds = 300
    nonisolated static let warnSeconds = 280
    var cancelTarget = CGRect.null
    var sendTarget = CGRect.null
    private static let shortTapDuration: TimeInterval = 0.18
    nonisolated static let shortTapMove: CGFloat = 14
    private static let waitingMicMs = 600
    private static let interruptedMessage = "录音已中断，请重新按住说话"
    private static let noSpeechMessage = "未识别到语音，请重试"
    private static let slowConnectMs = 1800
    private static let speechLevelThreshold = 0.12

    @Published private(set) var phase: Phase = .idle
    @Published private(set) var inputMode: InputMode = .hold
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
    var isFinishing: Bool { phase == .finishing }
    var isEditing: Bool { phase == .editing }
    var cancelling: Bool { zone == .cancel }
    private(set) var awaitingPermission = false

    private var id: UUID?
    private var socket: URLSessionCliSocket?
    private let mic = DictationMicrophone()
    private var capturing = false
    private var ready = false
    private var released: Bool { isFinishing || isEditing }
    private var finalText: String?
    private var pointerStartedAt: Date?
    private var maxDragDistance: CGFloat = 0
    private var reader: Task<Void, Never>?
    private var writer: Task<Void, Never>?
    private var deadline: Task<Void, Never>?
    private var audioDeadline: Task<Void, Never>?
    private var statusCue: Task<Void, Never>?
    private var clock: Task<Void, Never>?
    private var onComplete: ((String, Bool) -> Void)?
    private var onError: ((String) -> Void)?

    func begin(
        client: CoreClient,
        existingDraft: String,
        mode: InputMode,
        onComplete: @escaping (String, Bool) -> Void,
        onError: @escaping (String) -> Void
    ) {
        guard id == nil else { return }
        let id = UUID()
        self.id = id
        self.onComplete = onComplete
        self.onError = onError
        self.existingDraft = existingDraft
        self.inputMode = mode
        self.zone = .edit
        self.phase = .recording
        self.micReady = false
        self.heardSpeech = false
        self.waitingMic = false
        self.slowConnect = false
        self.awaitingPermission = false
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

        audioDeadline = Task { [weak self] in
            do { try await Task.sleep(for: .seconds(8)) } catch { return }
            guard let self, self.id == id, !self.released else { return }
            self.fail(id, error: self.capturing ? "麦克风未返回音频，请重试" : "麦克风启动超时，请重新按住说话")
        }
        statusCue = Task { [weak self] in
            do { try await Task.sleep(for: .milliseconds(Self.waitingMicMs)) } catch { return }
            guard let self, self.id == id, !self.released, !self.micReady else { return }
            self.waitingMic = true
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
            let permission = AVCaptureDevice.authorizationStatus(for: .audio)
            let allowed: Bool
            if permission == .notDetermined {
                awaitingPermission = true
                allowed = await AVCaptureDevice.requestAccess(for: .audio)
                guard self.id == id, !released, !Task.isCancelled else { return }
                awaitingPermission = false
            } else {
                allowed = permission == .authorized
            }
            guard allowed else { fail(id, error: "请允许使用麦克风"); return }
            // The handshake runs while AVFoundation activates the microphone. Start the RPC only after capture succeeds.
            let socket = client.dictationRequest().map { URLSessionCliSocket(request: $0) }
            self.socket = socket
            socket?.resume()
            let stream: AsyncThrowingStream<Data, Error>
            do {
                stream = try mic.start { [weak self] value in
                    Task { @MainActor in
                        guard let self, self.id == id, !self.released else { return }
                        self.audioDeadline?.cancel(); self.audioDeadline = nil
                        self.micReady = true
                        self.waitingMic = false
                        if value >= Self.speechLevelThreshold { self.heardSpeech = true }
                        self.level = self.level * 0.35 + value * 0.65
                    }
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
            } catch { fail(id, error: "无法启动麦克风"); return }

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
                            if isFinishing {
                                deliver(id, text: words, send: zone == .send && canSend)
                            } else if isEditing {
                                if !editTouched {
                                    if hasWords { editText = words }
                                    else if editText.isEmpty { editError = Self.noSpeechMessage }
                                }
                            } else if hasWords {
                                preview = words
                            }
                            return
                        } else if phase != .editing {
                            if !words.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                                || preview.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                                preview = words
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

    func updateDrag(translation: CGSize, location: CGPoint) {
        guard id != nil, inputMode == .hold, !released else { return }
        let distance = hypot(translation.width, translation.height)
        maxDragDistance = max(maxDragDistance, distance)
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

    func endHold(translation: CGSize, location: CGPoint, onShortTap: (() -> Void)? = nil) {
        guard id != nil, inputMode == .hold, !released else { return }
        updateDrag(translation: translation, location: location)
        if zone == .cancel { cancel(); return }
        let held = Date().timeIntervalSince(pointerStartedAt ?? Date())
        if held < Self.shortTapDuration && maxDragDistance < Self.shortTapMove && preview.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            cancel()
            onShortTap?()
            return
        }
        finish(zone == .send ? .send : .edit)
    }

    func finish(_ action: ReleaseAction = .edit) {
        guard let id, !released else { return }
        let send = action == .send && canSend
        let edit = !send && action != .draft
        zone = send ? .send : .edit
        if edit { editText = preview }
        phase = edit ? .editing : .finishing
        waitingMic = false
        slowConnect = false
        statusCue?.cancel(); statusCue = nil
        clock?.cancel(); clock = nil
        if let finalText {
            if !edit { deliver(id, text: finalText, send: send) }
            else if editText.isEmpty { editError = Self.noSpeechMessage }
            return
        }
        guard capturing else {
            fail(id, error: "麦克风尚未就绪，请重新按住说话")
            return
        }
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
        guard phase == .recording else { return }
        if zone == .cancel { cancel() }
        else if awaitingPermission { interrupt() }
        else { finish(.draft) }
    }

    func interrupt() {
        guard isActive else { return }
        let report = zone == .cancel ? nil : onError
        cancel()
        report?(Self.interruptedMessage)
    }

    func cancel() {
        guard id != nil || phase != .idle else { return }
        id = nil
        stopRecognition()
        onComplete = nil
        onError = nil
        editError = nil
        finalText = nil
        pointerStartedAt = nil
        maxDragDistance = 0
        cancelTarget = .null
        sendTarget = .null
        phase = .idle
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
        let done = onComplete
        let report = onError
        let interrupted = isFinishing && zone != .send
        cancel()
        guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            report?(interrupted ? Self.interruptedMessage : Self.noSpeechMessage)
            return
        }
        if !send { flashToken += 1 }
        done?(text, send)
    }

    private func fail(_ id: UUID, error: String) {
        guard self.id == id, !Task.isCancelled else { return }
        if isEditing {
            stopRecognition()
            if !editTouched { editError = error }
            return
        }
        let report = onError
        cancel()
        report?(error)
    }
}

struct DictationButton: View {
    @ObservedObject var controller: DictationController
    let client: CoreClient
    @Binding var draft: String
    var disabled = false
    var onSend: (() -> Void)? = nil
    /// Called right before the transcript lands in the draft, so the composer does not take it for a paste.
    var onInsert: (() -> Void)? = nil
    let onError: (String) -> Void

    @State private var pointerStarted = false
    @GestureState private var dragging = false
    @FocusState private var focused: Bool
    @Environment(\.scenePhase) private var scenePhase
    @State private var hovering = false

    var body: some View {
        ZStack {
            if controller.isFinishing { ProgressView().controlSize(.small) }
            else { Image(systemName: "mic") }
        }
        #if os(macOS)
        .frame(width: 32, height: 32)
        .foregroundStyle(controller.isActive ? Theme.brand : (hovering ? Theme.foreground : Theme.muted))
        .background(hovering ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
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
            else if controller.phase == .recording && controller.inputMode == .keyboard { controller.finish() }
            return .handled
        }
        .onKeyPress(.escape) {
            guard controller.isActive else { return .ignored }
            controller.cancel()
            return .handled
        }
        .accessibilityLabel(controller.isEditing ? "编辑语音文字" : controller.isFinishing ? "等待识别结果" : controller.isActive ? "结束听写" : "按住说话")
        .accessibilityAddTraits(.isButton)
        .accessibilityAction {
            if controller.phase == .recording && controller.inputMode == .accessible { controller.finish() }
            else { begin(.accessible) }
        }
        .accessibilityAction(named: "取消听写") { controller.cancel() }
        .opacity(disabled ? 0.5 : 1)
        .disabled(controller.isFinishing || controller.isEditing)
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
            if phase != .active && !controller.isEditing { controller.interrupt() }
        }
        .onDisappear { controller.cancel() }
    }

    private var pointerInput: some ViewModifier {
        #if os(macOS)
        MacHoldToTalk(press: { begin(.hold) },
                      drag: { controller.updateDrag(translation: $0, location: $1) },
                      release: { controller.endHold(translation: $0, location: $1) },
                      escape: { if controller.isActive && controller.inputMode == .hold { controller.cancel() } })
        #else
        TouchHoldToTalk(gesture: DragGesture(minimumDistance: 0, coordinateSpace: .global)
            .updating($dragging) { _, state, _ in state = true }
            .onChanged { value in
                if !pointerStarted {
                    pointerStarted = true
                    begin(.hold)
                }
                controller.updateDrag(translation: value.translation, location: value.location)
            }
            .onEnded { value in
                pointerStarted = false
                controller.endHold(translation: value.translation, location: value.location)
            })
        #endif
    }

    private func begin(_ mode: DictationController.InputMode) {
        guard !controller.isActive else { return }
        guard !disabled else { onError("当前无法听写，请稍后重试"); return }
        controller.begin(
            client: client,
            existingDraft: draft,
            mode: mode,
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
    let press: @MainActor () -> Void
    /// Travel since the press, in SwiftUI's orientation (up is negative).
    let drag: @MainActor (CGSize, CGPoint) -> Void
    let release: @MainActor (CGSize, CGPoint) -> Void
    let escape: @MainActor () -> Void

    func body(content: Content) -> some View {
        content
            .overlay { MacPressSurface(press: press, drag: drag, release: release, escape: escape) }
            .focusable(interactions: .activate)
    }
}

private struct MacPressSurface: NSViewRepresentable {
    let press: @MainActor () -> Void
    let drag: @MainActor (CGSize, CGPoint) -> Void
    let release: @MainActor (CGSize, CGPoint) -> Void
    let escape: @MainActor () -> Void

    final class Surface: NSView {
        var press: @MainActor () -> Void = {}
        var drag: @MainActor (CGSize, CGPoint) -> Void = { _, _ in }
        var release: @MainActor (CGSize, CGPoint) -> Void = { _, _ in }
        var escape: @MainActor () -> Void = {}
        private var origin: NSPoint?
        private var monitor: Any?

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
            guard origin == nil else { return }
            origin = event.locationInWindow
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
            press()
        }

        override func mouseDragged(with event: NSEvent) {
            if let (moved, location) = travel(event) { drag(moved, location) }
        }

        override func mouseUp(with event: NSEvent) {
            guard let (moved, location) = travel(event) else { return }
            endHold()
            release(moved, location)
        }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if window == nil { endHold() }
        }

        func endHold() {
            origin = nil
            if let monitor { NSEvent.removeMonitor(monitor) }
            monitor = nil
        }
    }

    func makeNSView(context: Context) -> Surface {
        let view = Surface()
        view.toolTip = "按住说话" // The surface covers the key, so it carries the hover hint.
        return view
    }

    func updateNSView(_ view: Surface, context: Context) {
        view.press = press
        view.drag = drag
        view.release = release
        view.escape = escape
    }

    static func dismantleNSView(_ view: Surface, coordinator: ()) { view.endHold() }
}
#else
private struct TouchHoldToTalk<Hold: Gesture>: ViewModifier {
    let gesture: Hold
    func body(content: Content) -> some View { content.gesture(gesture).focusable() }
}
#endif
