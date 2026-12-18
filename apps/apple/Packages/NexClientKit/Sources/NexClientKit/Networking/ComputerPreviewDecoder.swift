import Foundation

/// Off-main-thread latest-frame JPEG decoder.
///
/// Coalesces unstarted incoming frames so only the newest pending frame is decoded next,
/// while never dropping a frame that already finished decoding just because a newer frame
/// arrived in the meantime. Each decoder instance isolates its own `id` and monotonic
/// `generation` counter so late main-thread deliveries from a cancelled or previous decoder
/// instance cannot overwrite a newer session or device.
public final class LatestFrameDecoder<Image: Sendable>: @unchecked Sendable {
    public struct DecodedFrame: Sendable {
        public let decoderID: UUID
        public let generation: UInt64
        public let deviceID: String?
        public let frame: ComputerViewerFrame
        public let image: Image

        public init(
            decoderID: UUID,
            generation: UInt64,
            deviceID: String?,
            frame: ComputerViewerFrame,
            image: Image
        ) {
            self.decoderID = decoderID
            self.generation = generation
            self.deviceID = deviceID
            self.frame = frame
            self.image = image
        }
    }

    public let id = UUID()

    private let lock = NSLock()
    private var pending: (generation: UInt64, frame: ComputerViewerFrame, deviceID: String?)?
    private var latestGeneration: UInt64 = 0
    private var displayedGeneration: UInt64 = 0
    private var running = false
    private var cancelled = false

    private let decode: @Sendable (ComputerViewerFrame) -> Image?
    private let onDecoded: @Sendable (DecodedFrame) -> Void
    private let onDecodeFailed: (@Sendable () -> Void)?

    public init(
        decode: @escaping @Sendable (ComputerViewerFrame) -> Image?,
        onDecoded: @escaping @Sendable (DecodedFrame) -> Void,
        onDecodeFailed: (@Sendable () -> Void)? = nil
    ) {
        self.decode = decode
        self.onDecoded = onDecoded
        self.onDecodeFailed = onDecodeFailed
    }

    public var isCancelled: Bool {
        lock.withLock { cancelled }
    }

    public func enqueue(_ frame: ComputerViewerFrame, deviceID: String? = nil) {
        let shouldStart: Bool = lock.withLock {
            guard !cancelled else { return false }
            latestGeneration &+= 1
            pending = (latestGeneration, frame, deviceID)
            if running { return false }
            running = true
            return true
        }
        if shouldStart {
            Task.detached(priority: .userInitiated) { [weak self] in
                self?.drainLoop()
            }
        }
    }

    /// Commits a decoded frame for display if this decoder is still active, owns the delivery,
    /// and the frame is strictly newer than the last displayed frame.
    @discardableResult
    public func commit(_ decoded: DecodedFrame) -> Bool {
        lock.withLock {
            guard !cancelled,
                  decoded.decoderID == id,
                  decoded.generation > displayedGeneration else {
                return false
            }
            displayedGeneration = decoded.generation
            return true
        }
    }

    public func cancel() {
        lock.withLock {
            cancelled = true
            pending = nil
        }
    }

    private func drainLoop() {
        while true {
            let next: (generation: UInt64, frame: ComputerViewerFrame, deviceID: String?)? = lock.withLock {
                guard !cancelled, let item = pending else {
                    running = false
                    return nil
                }
                pending = nil
                return item
            }
            guard let item = next else { return }
            guard let image = decode(item.frame) else {
                if !isCancelled {
                    onDecodeFailed?()
                }
                continue
            }
            let shouldDeliver: Bool = lock.withLock {
                !cancelled && item.generation > displayedGeneration
            }
            guard shouldDeliver else { continue }
            onDecoded(DecodedFrame(
                decoderID: id,
                generation: item.generation,
                deviceID: item.deviceID,
                frame: item.frame,
                image: image
            ))
        }
    }
}
