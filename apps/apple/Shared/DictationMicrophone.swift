@preconcurrency import AVFoundation
import Foundation
import NexClientKit

/// The engine delivers tap buffers serially. Convert and copy them before returning to AVFoundation.
final class DictationTapEncoder: @unchecked Sendable {
    /// Keep each WebSocket binary frame comfortably below Core's 32 KiB limit (8,192 Int16 frames = 16 KiB).
    private static let maxFramesPerChunk = 8_192

    let converter: AVAudioConverter
    let output: AVAudioFormat
    let monoFormat: AVAudioFormat?
    let sink: AsyncThrowingStream<Data, Error>.Continuation
    let level: @Sendable (Double) -> Void
    private var reportedFirstLevel = false
    private var samplesSinceLevel = 0
    private var energy = 0.0

    init?(input: AVAudioFormat, sink: AsyncThrowingStream<Data, Error>.Continuation, level: @escaping @Sendable (Double) -> Void) {
        guard input.sampleRate.isFinite, input.sampleRate > 0, input.channelCount > 0,
              input.commonFormat != .otherFormat,
              let output = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: DictationProtocol.sampleRate,
                                         channels: 1, interleaved: false) else { return nil }
        let converterInput: AVAudioFormat
        let monoFormat: AVAudioFormat?
        if !input.isInterleaved && input.commonFormat == .pcmFormatFloat32 && input.channelCount > 1,
           let mono = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: input.sampleRate, channels: 1, interleaved: false) {
            converterInput = mono
            monoFormat = mono
        } else {
            converterInput = input
            monoFormat = nil
        }
        guard let converter = AVAudioConverter(from: converterInput, to: output) else { return nil }
        self.output = output
        self.monoFormat = monoFormat
        self.converter = converter
        self.sink = sink
        self.level = level
        converter.primeMethod = .none
        if monoFormat == nil && input.channelCount > 1 {
            converter.downmix = true
        }
    }

    private final class Input: @unchecked Sendable {
        var buffer: AVAudioPCMBuffer?
        init(_ buffer: AVAudioPCMBuffer) { self.buffer = buffer }

        func take(_ status: UnsafeMutablePointer<AVAudioConverterInputStatus>) -> AVAudioBuffer? {
            guard let next = buffer else { status.pointee = .noDataNow; return nil }
            buffer = nil
            status.pointee = .haveData
            return next
        }
    }

    private func downmixToMono(_ buffer: AVAudioPCMBuffer, format: AVAudioFormat) -> AVAudioPCMBuffer? {
        let frames = Int(buffer.frameLength)
        let channels = Int(buffer.format.channelCount)
        guard frames > 0, channels > 0,
              let src = buffer.floatChannelData,
              let mono = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: buffer.frameLength),
              let dst = mono.floatChannelData?[0] else { return nil }
        mono.frameLength = buffer.frameLength
        if channels == 2 {
            let left = src[0]
            let right = src[1]
            for index in 0..<frames {
                dst[index] = 0.5 * (left[index] + right[index])
            }
        } else {
            var peak: Float = 0
            for index in 0..<frames {
                var sum: Float = 0
                for channel in 0..<channels { sum += src[channel][index] }
                dst[index] = sum
                let mag = abs(sum)
                if mag > peak { peak = mag }
            }
            if peak > 1.0 {
                let scale = 1.0 / peak
                for index in 0..<frames { dst[index] *= scale }
            }
        }
        return mono
    }

    func encode(_ buffer: AVAudioPCMBuffer) {
        guard buffer.frameLength > 0 else { return }
        let inputBuffer: AVAudioPCMBuffer
        if let monoFormat, buffer.format.channelCount > 1, !buffer.format.isInterleaved, buffer.format.commonFormat == .pcmFormatFloat32 {
            guard let mono = downmixToMono(buffer, format: monoFormat) else {
                sink.finish(throwing: URLError(.cannotDecodeContentData)); return
            }
            inputBuffer = mono
        } else {
            inputBuffer = buffer
        }
        let rate = inputBuffer.format.sampleRate
        guard rate.isFinite, rate > 0, inputBuffer.format.isEqual(converter.inputFormat),
              let capacity = AVAudioFrameCount(exactly: ceil(Double(inputBuffer.frameLength) * output.sampleRate / rate) + 16),
              let converted = AVAudioPCMBuffer(pcmFormat: output, frameCapacity: capacity) else {
            sink.finish(throwing: URLError(.cannotDecodeContentData)); return
        }
        let source = Input(inputBuffer)
        var error: NSError?
        let status = converter.convert(to: converted, error: &error) { _, status in source.take(status) }
        guard status != .error else { sink.finish(throwing: error ?? URLError(.cannotDecodeContentData) as NSError); return }
        guard converted.frameLength > 0, let channel = converted.int16ChannelData?[0] else { return }
        let totalFrames = Int(converted.frameLength)
        for index in 0..<totalFrames {
            let sample = Double(channel[index]) / 32768
            energy += sample * sample
        }
        samplesSinceLevel += totalFrames
        if !reportedFirstLevel || samplesSinceLevel >= Int(output.sampleRate / 10) {
            reportedFirstLevel = true
            let rms = sqrt(energy / Double(samplesSinceLevel))
            level(min(1, max(0, (20 * log10(max(rms, 0.0001)) + 54) / 48)))
            samplesSinceLevel = 0
            energy = 0
        }
        var offset = 0
        while offset < totalFrames {
            let count = min(Self.maxFramesPerChunk, totalFrames - offset)
            let pcm = Data(bytes: channel.advanced(by: offset), count: count * MemoryLayout<Int16>.size)
            if case .dropped = sink.yield(pcm) {
                sink.finish(throwing: URLError(.dataLengthExceedsMaximum))
                return
            }
            offset += count
        }
    }

    // Construct the AVFoundation callback outside the main actor. It runs on the audio thread.
    func install(on node: AVAudioInputNode, format: AVAudioFormat) throws {
        // The Swift overlay with the throwing tap ships in AVFAudio 794 (SDK 27).
        #if compiler(>=6.4) && canImport(AVFAudio, _version: 794)
        if #available(macOS 27, iOS 27, *) {
            try node.installAudioTap(onBus: 0, bufferSize: 2048, format: format) { [self] buffer, _ in
                encode(AVAudioPCMBuffer(copying: buffer))
            }
            return
        }
        #endif
        node.installTap(onBus: 0, bufferSize: 2048, format: format) { [self] buffer, _ in encode(buffer) }
    }
}

/// Manages `AVAudioEngine` off the main thread so macOS CoreAudio HAL activation never stalls click/hold tracking.
final class DictationMicrophone: @unchecked Sendable {
    enum StartError: String, Error {
        case permissionDenied = "请允许使用麦克风"
        case noInput = "未检测到可用麦克风"
        case cannotStart = "无法启动麦克风"

        static func phoneMessage(_ message: String) -> String {
            Self(rawValue: message)?.rawValue ?? "语音识别失败"
        }
    }

    private let queue = DispatchQueue(label: "cn.nexorai.nexbot.dictation.audio", qos: .userInitiated)
    private let makeEngine: @Sendable () throws -> AVAudioEngine
    private let lock = NSLock()
    private var generation: UInt64 = 0
    private var engine: AVAudioEngine?
    private var continuation: AsyncThrowingStream<Data, Error>.Continuation?
    #if os(iOS)
    private var priorSession: (AVAudioSession.Category, AVAudioSession.Mode, AVAudioSession.CategoryOptions)?
    #endif

    init(makeEngine: @escaping @Sendable () throws -> AVAudioEngine = { AVAudioEngine() }) {
        self.makeEngine = makeEngine
    }

    private func nextGeneration() -> UInt64 {
        lock.lock()
        defer { lock.unlock() }
        generation &+= 1
        return generation
    }

    private func isCurrent(_ token: UInt64) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return generation == token
    }

    // A disconnected input can still advertise a 44.1 kHz stereo output bus.
    // The legacy installTap raises an Objective-C exception for this combination.
    static func checkedTapFormat(inputRate: Double, inputChannels: AVAudioChannelCount,
                                 inputLayout: @autoclosure () -> AVAudioChannelLayout? = nil,
                                 output: @autoclosure () -> AVAudioFormat) throws -> AVAudioFormat {
        guard inputRate.isFinite, inputRate > 0, inputChannels > 0 else { throw StartError.noInput }
        let format = output()
        if format.sampleRate == inputRate, format.channelCount == inputChannels,
           format.commonFormat != .otherFormat {
            return format
        }
        // This tap is the only connection on the bus. When its output still
        // describes the old route, apply the hardware rate and channel layout.
        if let layout = inputLayout(), layout.channelCount == inputChannels {
            return AVAudioFormat(standardFormatWithSampleRate: inputRate, channelLayout: layout)
        }
        guard inputChannels <= 2,
              let standard = AVAudioFormat(standardFormatWithSampleRate: inputRate, channels: inputChannels)
        else { throw StartError.cannotStart }
        return standard
    }

    private func tapFormat(for node: AVAudioInputNode) throws -> AVAudioFormat {
        let hardware = node.inputFormat(forBus: 0)
        return try Self.checkedTapFormat(inputRate: hardware.sampleRate, inputChannels: hardware.channelCount,
                                         inputLayout: hardware.channelLayout, output: node.outputFormat(forBus: 0))
    }

    @MainActor
    func start(level: @escaping @Sendable (Double) -> Void) async throws -> AsyncThrowingStream<Data, Error> {
        let token = nextGeneration()
        let (stream, sink) = AsyncThrowingStream<Data, Error>.makeStream(bufferingPolicy: .bufferingOldest(512))
        try await withCheckedThrowingContinuation { (done: CheckedContinuation<Void, Error>) in
            queue.async { [self] in
                self.startOnQueue(token: token, sink: sink, level: level, done: done)
            }
        }
        return stream
    }

    private func startOnQueue(
        token: UInt64,
        sink: AsyncThrowingStream<Data, Error>.Continuation,
        level: @escaping @Sendable (Double) -> Void,
        done: CheckedContinuation<Void, Error>
    ) {
        teardownOnQueue()
        guard isCurrent(token) else {
            sink.finish()
            done.resume(throwing: CancellationError())
            return
        }
        do {
            #if os(iOS)
            let session = AVAudioSession.sharedInstance()
            priorSession = (session.category, session.mode, session.categoryOptions)
            try session.setCategory(.record, mode: .default)
            try session.setActive(true)
            guard session.isInputAvailable else { throw StartError.noInput }
            #endif
            guard isCurrent(token) else {
                sink.finish()
                teardownOnQueue()
                done.resume(throwing: CancellationError())
                return
            }
            let engine = try makeEngine()
            let node = engine.inputNode
            let format = try tapFormat(for: node)
            guard let encoder = DictationTapEncoder(input: format, sink: sink, level: level) else {
                throw StartError.cannotStart
            }
            // The device or the active request may have changed while creating the converter.
            guard try tapFormat(for: node).isEqual(format) else { throw StartError.cannotStart }
            guard isCurrent(token) else { throw CancellationError() }
            try encoder.install(on: node, format: format)
            self.engine = engine
            continuation = sink
            guard isCurrent(token) else { throw CancellationError() }
            engine.prepare()
            guard isCurrent(token) else { throw CancellationError() }
            try engine.start()
            guard isCurrent(token) else {
                teardownOnQueue()
                done.resume(throwing: CancellationError())
                return
            }
            done.resume(returning: ())
        } catch {
            sink.finish()
            teardownOnQueue()
            done.resume(throwing: error)
        }
    }

    func stop() {
        _ = nextGeneration()
        queue.async { [self] in
            self.teardownOnQueue()
        }
    }

    private func teardownOnQueue() {
        if let engine {
            engine.stop()
            engine.inputNode.removeTap(onBus: 0)
            self.engine = nil
        }
        continuation?.finish()
        continuation = nil
        #if os(iOS)
        if let previous = priorSession {
            let session = AVAudioSession.sharedInstance()
            try? session.setActive(false, options: .notifyOthersOnDeactivation)
            try? session.setCategory(previous.0, mode: previous.1, options: previous.2)
            priorSession = nil
        }
        #endif
    }
}
