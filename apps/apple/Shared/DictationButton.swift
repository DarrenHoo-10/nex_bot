import SwiftUI
@preconcurrency import AVFoundation
import NexClientKit

@MainActor
private final class ChatDictation: ObservableObject {
    @Published private(set) var levels = Array(repeating: 0.0, count: 7)
    private var id: UUID?
    private var socket: URLSessionCliSocket?
    private let mic = DictationMicrophone()
    private var capturing = false
    private var ready = false
    private var released = false
    private var reader: Task<Void, Never>?
    private var writer: Task<Void, Never>?
    private var deadline: Task<Void, Never>?
    private var completion: ((String, String?) -> Void)?

    func start(client: CoreClient, completion: @escaping (String, String?) -> Void) {
        guard id == nil else { return }
        let id = UUID()
        self.id = id
        self.completion = completion
        levels = Array(repeating: 0, count: 7)
        reader = Task { [self] in
            let permission = AVCaptureDevice.authorizationStatus(for: .audio)
            let allowed = permission == .notDetermined ? await AVCaptureDevice.requestAccess(for: .audio) : permission == .authorized
            guard self.id == id else { return }
            guard allowed else { finish(id, error: "请允许使用麦克风"); return }
            // The handshake runs while AVFoundation activates the microphone. Start the RPC only after capture succeeds.
            let socket = client.dictationRequest().map { URLSessionCliSocket(request: $0) }
            self.socket = socket
            socket?.resume()
            let stream: AsyncThrowingStream<Data, Error>
            do {
                stream = try mic.start { [weak self] value in
                    Task { @MainActor in
                        guard let self, self.id == id, !self.released else { return }
                        self.levels = Array(self.levels.dropFirst()) + [value]
                    }
                }
                capturing = true
            } catch { finish(id, error: "无法启动麦克风"); return }

            guard let socket else { finish(id, error: "无法连接语音识别服务"); return }
            timeout(id, seconds: 15)
            do {
                try await socket.opened()
                try await socket.sendAwaiting(.text(DictationProtocol.start))
                while self.id == id {
                    let message = try await socket.receive()
                    guard self.id == id else { return }
                    guard case .text(let text) = message,
                          let event = try? JSONDecoder().decode(DictationEvent.self, from: Data(text.utf8)) else {
                        finish(id, error: "听写协议不兼容，请更新客户端"); return
                    }
                    switch event {
                    case .ready:
                        guard !ready else { finish(id, error: "听写协议不兼容，请更新客户端"); return }
                        ready = true
                        deadline?.cancel()
                        if released { timeout(id, seconds: 9) }
                        pump(stream, to: socket, id: id)
                    case .transcript(let words, let final):
                        guard ready else { finish(id, error: "听写协议不兼容，请更新客户端"); return }
                        if final { finish(id, text: words); return }
                    case .failure(let error): finish(id, error: error); return
                    }
                }
            } catch { finish(id, error: socket.closeCode == 4401 ? "登录已过期，请重新登录" : "语音识别连接失败") }
        }
    }

    private func pump(_ stream: AsyncThrowingStream<Data, Error>, to socket: URLSessionCliSocket, id: UUID) {
        writer = Task {
            do {
                for try await pcm in stream {
                    guard self.id == id else { return }
                    try await socket.sendAwaiting(.data(pcm))
                }
                if self.id == id && released {
                    try await socket.sendAwaiting(.text(DictationProtocol.stop))
                    if self.id == id { timeout(id, seconds: 9) }
                }
            } catch { finish(id, error: "听写中断，请重试") }
        }
    }

    func stop() {
        guard let id, !released else { return }
        released = true
        guard capturing else { finish(id); return }
        mic.stop()
        capturing = false
        if ready { timeout(id, seconds: 9) }
    }

    private func timeout(_ id: UUID, seconds: Int) {
        deadline?.cancel()
        deadline = Task {
            do { try await Task.sleep(for: .seconds(seconds)) } catch { return }
            finish(id, error: "语音识别超时")
        }
    }

    private func finish(_ id: UUID, text: String = "", error: String? = nil) {
        guard self.id == id else { return }
        let done = completion
        cancel()
        done?(text, error)
    }

    func cancel() {
        id = nil
        deadline?.cancel(); deadline = nil
        reader?.cancel(); reader = nil
        writer?.cancel(); writer = nil
        mic.stop()
        socket?.cancel(); socket = nil
        completion = nil
        capturing = false
        ready = false
        released = false
    }
}

struct DictationButton: View {
    let client: CoreClient
    @Binding var draft: String
    @Binding var active: Bool
    var disabled = false
    let onError: (String) -> Void

    private enum Input: Equatable { case pointer, keyboard, accessible }
    @StateObject private var recording = ChatDictation()
    @State private var session: UUID?
    @State private var holding: Input?
    @State private var cancelling = false
    @State private var finalText: String?
    @State private var pointerStarted = false
    @GestureState private var dragging = false
    @FocusState private var focused: Bool
    @Environment(\.scenePhase) private var scenePhase
    private var finishing: Bool { session != nil && holding == nil }

    private var feedback: DictationFeedback? {
        guard let holding else { return nil }
        let hint = switch holding {
        case .pointer: cancelling ? "松开取消" : "松开输入，上滑取消"
        case .keyboard: "松开输入，Esc 取消"
        case .accessible: "再次激活以填入草稿"
        }
        return DictationFeedback(levels: recording.levels, cancelling: cancelling, hint: hint)
    }

    var body: some View {
        ZStack {
            if finishing { ProgressView().controlSize(.small) }
            else { Image(systemName: "mic") }
        }
            .frame(width: 34, height: 34)
            .foregroundStyle(holding == nil ? Theme.muted : Theme.brand)
            .contentShape(Rectangle())
            .gesture(DragGesture(minimumDistance: 0, coordinateSpace: .global)
                .updating($dragging) { _, state, _ in state = true }
                .onChanged { value in
                    if !pointerStarted { pointerStarted = true; begin(.pointer) }
                    if holding == .pointer { cancelling = value.translation.height <= -64 }
                }
                .onEnded { value in
                    pointerStarted = false
                    if holding == .pointer { end(discard: value.translation.height <= -64) }
                })
            .focusable()
            .focused($focused)
            .onChange(of: focused) { _, value in if !value && holding == .keyboard { cancel() } }
            .onKeyPress(keys: [.space, .return], phases: [.down, .up]) { press in
                if press.phase == .down { begin(.keyboard) }
                else if holding == .keyboard { end(discard: false) }
                return .handled
            }
            .onKeyPress(.escape) {
                guard session != nil else { return .ignored }
                cancel()
                return .handled
            }
            .accessibilityLabel(finishing ? "等待识别结果" : holding == nil ? "按住说话" : "结束听写")
            .accessibilityAddTraits(.isButton)
            .accessibilityAction {
                if holding == .accessible { end(discard: false) }
                else { begin(.accessible) }
            }
            .accessibilityAction(named: "取消听写") { cancel() }
            .background { DictationOverlayHost(feedback: feedback).allowsHitTesting(false) }
            .disabled(disabled || finishing)
            .onChange(of: dragging) { _, down in
                guard !down else { return }
                pointerStarted = false
                guard let id = session, holding == .pointer else { return }
                // SwiftUI resets GestureState for an interrupted drag without calling onEnded.
                Task { @MainActor in
                    await Task.yield()
                    if session == id && !dragging && holding == .pointer { cancel() }
                }
            }
            .onChange(of: disabled) { _, value in if value { cancel() } }
            .onChange(of: scenePhase) { _, phase in if phase != .active { cancel() } }
            .onDisappear { cancel() }
    }

    private func begin(_ input: Input) {
        guard !disabled, session == nil else { return }
        let id = UUID()
        session = id
        holding = input
        cancelling = false
        active = true
        recording.start(client: client) { text, error in
            guard session == id else { return }
            if let error { cancel(); onError(error); return }
            if holding == nil { complete(text) }
            else { finalText = text }
        }
    }

    private func end(discard: Bool) {
        guard holding != nil else { return }
        if discard { cancel(); return }
        holding = nil
        if let finalText { complete(finalText) }
        else { recording.stop() }
    }

    private func complete(_ text: String) {
        cancel()
        if !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { draft += text }
    }

    private func cancel() {
        guard session != nil else { return }
        session = nil
        holding = nil
        finalText = nil
        cancelling = false
        recording.cancel()
        active = false
    }
}
