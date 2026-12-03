import SwiftUI
@preconcurrency import AVFoundation
import NexClientKit

@MainActor
private final class ChatDictation: ObservableObject {
    enum Phase { case idle, starting, listening, finishing }
    @Published private(set) var phase: Phase = .idle
    @Published private(set) var heard = ""
    private var id: UUID?
    private var socket: URLSessionCliSocket?
    private let mic = DictationMicrophone()
    private var reader: Task<Void, Never>?
    private var writer: Task<Void, Never>?
    private var deadline: Task<Void, Never>?
    private var completion: ((String, String?) -> Void)?

    func start(client: CoreClient, completion: @escaping (String, String?) -> Void) {
        guard phase == .idle else { return }
        let id = UUID()
        self.id = id
        self.completion = completion
        phase = .starting
        reader = Task {
            guard let request = client.dictationRequest() else { finish(id, error: "请先登录"); return }
            let allowed = await AVCaptureDevice.requestAccess(for: .audio)
            guard self.id == id else { return }
            guard allowed else { finish(id, error: "请允许使用麦克风"); return }
            let socket = URLSessionCliSocket(request: request)
            self.socket = socket
            timeout(id, seconds: 15)
            socket.resume()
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
                        guard phase == .starting else { finish(id, error: "听写协议不兼容，请更新客户端"); return }
                        deadline?.cancel()
                        do { pump(try mic.start(), to: socket, id: id) }
                        catch { finish(id, error: "无法启动麦克风"); return }
                        phase = .listening
                    case .transcript(let words, let final):
                        guard phase == .listening || phase == .finishing else { finish(id, error: "听写协议不兼容，请更新客户端"); return }
                        heard = words
                        if final { finish(id); return }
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
                if self.id == id && phase == .finishing { try await socket.sendAwaiting(.text(DictationProtocol.stop)) }
            } catch { finish(id, error: "听写中断，请重试") }
        }
    }

    func stop() {
        guard let id, phase == .listening else { return }
        phase = .finishing
        mic.stop()
        timeout(id, seconds: 9)
    }

    private func timeout(_ id: UUID, seconds: Int) {
        deadline?.cancel()
        deadline = Task {
            do { try await Task.sleep(for: .seconds(seconds)) } catch { return }
            finish(id, error: "语音识别超时")
        }
    }

    private func finish(_ id: UUID, error: String? = nil) {
        guard self.id == id else { return }
        let done = completion, text = error == nil ? heard : ""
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
        heard = ""
        phase = .idle
    }
}

struct DictationButton: View {
    let client: CoreClient
    @Binding var draft: String
    @Binding var active: Bool
    var disabled = false
    let onError: (String) -> Void
    @StateObject private var recording = ChatDictation()
    @Environment(\.scenePhase) private var scenePhase

    private var label: String {
        switch recording.phase {
        case .idle: "开始听写"
        case .starting: "正在连接听写"
        case .listening: "结束听写"
        case .finishing: "正在完成听写"
        }
    }

    var body: some View {
        HStack(spacing: 2) {
            if recording.phase != .idle {
                Button(action: cancel) { Image(systemName: "xmark").frame(width: 28, height: 34) }
                    .accessibilityLabel("取消听写")
            }
            Button {
                if recording.phase == .listening { recording.stop(); return }
                active = true
                recording.start(client: client) { text, error in
                    if !text.isEmpty { draft += text }
                    active = false
                    if let error { onError(error) }
                }
            } label: {
                Image(systemName: recording.phase == .idle ? "mic" : "stop.fill").frame(width: 34, height: 34)
            }
            .accessibilityLabel(label)
            .disabled(disabled || recording.phase == .starting || recording.phase == .finishing)
        }
        .buttonStyle(.plain)
        .foregroundStyle(recording.phase == .idle ? Theme.muted : Theme.brand)
        .overlay(alignment: .topTrailing) {
            if recording.phase != .idle {
                Text(recording.heard.isEmpty ? (recording.phase == .listening ? "正在听写…" : label) : recording.heard)
                    .font(.caption).foregroundStyle(.primary).lineLimit(3)
                    .padding(6).frame(width: 180, alignment: .trailing)
                    .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 8))
                    .fixedSize(horizontal: false, vertical: true).alignmentGuide(.top) { $0[.bottom] + 4 }
                    .allowsHitTesting(false)
            }
        }
        .onChange(of: disabled) { if disabled { cancel() } }
        .onChange(of: scenePhase) { if scenePhase == .background { cancel() } }
        .onDisappear { cancel() }
    }

    private func cancel() {
        if recording.phase != .idle { recording.cancel(); active = false }
    }
}
