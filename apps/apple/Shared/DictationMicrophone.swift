@preconcurrency import AVFoundation
import NexClientKit

/// The engine delivers tap buffers serially. Convert and copy them before returning to AVFoundation.
private final class TapEncoder: @unchecked Sendable {
    let converter: AVAudioConverter
    let output: AVAudioFormat
    let sink: AsyncThrowingStream<Data, Error>.Continuation
    let level: @Sendable (Double) -> Void
    private var reportedFirstLevel = false
    private var samplesSinceLevel = 0
    private var energy = 0.0

    init?(input: AVAudioFormat, sink: AsyncThrowingStream<Data, Error>.Continuation, level: @escaping @Sendable (Double) -> Void) {
        guard let output = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: DictationProtocol.sampleRate,
                                         channels: 1, interleaved: false),
              let converter = AVAudioConverter(from: input, to: output) else { return nil }
        self.output = output
        self.converter = converter
        self.sink = sink
        self.level = level
        converter.primeMethod = .none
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

    func encode(_ buffer: AVAudioPCMBuffer) {
        let capacity = ceil(Double(buffer.frameLength) * output.sampleRate / buffer.format.sampleRate) + 16
        guard let converted = AVAudioPCMBuffer(pcmFormat: output, frameCapacity: AVAudioFrameCount(capacity)) else {
            sink.finish(throwing: URLError(.cannotDecodeContentData)); return
        }
        let source = Input(buffer)
        var error: NSError?
        let status = converter.convert(to: converted, error: &error) { _, status in source.take(status) }
        guard status != .error else { sink.finish(throwing: error ?? URLError(.cannotDecodeContentData) as NSError); return }
        guard converted.frameLength > 0, let channel = converted.int16ChannelData?[0] else { return }
        for index in 0..<Int(converted.frameLength) {
            let sample = Double(channel[index]) / 32768
            energy += sample * sample
        }
        samplesSinceLevel += Int(converted.frameLength)
        if !reportedFirstLevel || samplesSinceLevel >= Int(output.sampleRate / 10) {
            reportedFirstLevel = true
            let rms = sqrt(energy / Double(samplesSinceLevel))
            level(min(1, max(0, (20 * log10(max(rms, 0.0001)) + 54) / 48)))
            samplesSinceLevel = 0
            energy = 0
        }
        let pcm = Data(bytes: channel, count: Int(converted.frameLength) * MemoryLayout<Int16>.size)
        if case .dropped = sink.yield(pcm) { sink.finish(throwing: URLError(.dataLengthExceedsMaximum)) }
    }

    // Construct the AVFoundation callback outside the main actor. It runs on the audio thread.
    func install(on node: AVAudioInputNode, format: AVAudioFormat) {
        node.installTap(onBus: 0, bufferSize: 2048, format: format) { [self] buffer, _ in encode(buffer) }
    }
}

@MainActor
final class DictationMicrophone {
    private var engine: AVAudioEngine?
    private var continuation: AsyncThrowingStream<Data, Error>.Continuation?
    #if os(iOS)
    private var priorSession: (AVAudioSession.Category, AVAudioSession.Mode, AVAudioSession.CategoryOptions)?
    #endif

    func start(level: @escaping @Sendable (Double) -> Void) throws -> AsyncThrowingStream<Data, Error> {
        do {
            #if os(iOS)
            let session = AVAudioSession.sharedInstance()
            priorSession = (session.category, session.mode, session.categoryOptions)
            try session.setCategory(.record, mode: .default)
            try session.setActive(true)
            #endif
            let engine = AVAudioEngine()
            let node = engine.inputNode
            let input = node.outputFormat(forBus: 0)
            // Keep the beginning of the utterance during the bounded recognition handshake.
            let (stream, sink) = AsyncThrowingStream<Data, Error>.makeStream(bufferingPolicy: .bufferingOldest(512))
            guard input.sampleRate > 0, input.channelCount > 0, let encoder = TapEncoder(input: input, sink: sink, level: level) else {
                throw URLError(.cannotDecodeContentData)
            }
            encoder.install(on: node, format: input)
            self.engine = engine
            continuation = sink
            engine.prepare()
            try engine.start()
            return stream
        } catch { stop(); throw error }
    }

    func stop() {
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
