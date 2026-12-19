import SwiftUI

#if os(iOS)
import UIKit
#endif

fileprivate enum ScrollBand: Equatable {
    case near
    case close
    case mid
    case far

    init(distance: CGFloat) {
        switch distance {
        case ...100: self = .near
        case ...200: self = .close
        case ...480: self = .mid
        default: self = .far
        }
    }
}

/// One owner per transcript. Growing content may move the bottom out of view without
/// changing the reader's intent. Only a user scroll or an explicit jump changes it.
@MainActor @Observable
final class TranscriptFollow: NSObject {
    static let bottom = "bottom"
    private(set) var reading = false { didSet { updateJump() } }
    private(set) var interacting = false
    private(set) var showJump = false
    private(set) var unseen = 0
    @ObservationIgnored private(set) var generation = 0
    @ObservationIgnored private(set) var atBottom = false
    @ObservationIgnored private var lastObservedSeq = 0
    @ObservationIgnored private var band: ScrollBand = .near
    private var near: Bool { band == .near }
    @ObservationIgnored private var settlingUnread = false
    @ObservationIgnored private var animating = false
    @ObservationIgnored private var touching = false
    @ObservationIgnored private var paused = false
    @ObservationIgnored private var missedUpdate = false
    @ObservationIgnored private var missedViewportUpdate = false
    @ObservationIgnored private var pending: Request?
    @ObservationIgnored private var scheduled = false
    @ObservationIgnored private var settling: Task<Void, Never>?
    #if os(iOS)
    @ObservationIgnored private var nextFrameWaiterID: UInt64 = 0
    @ObservationIgnored private var frameWaiters: [UInt64: CheckedContinuation<Void, Never>] = [:]
    #endif

    private struct Request {
        let proxy: ScrollViewProxy
        let id: String
        let anchor: UnitPoint?
        let animation: Animation?
        let automatic: Bool
        var onlyIfNotAtBottom: Bool = false
    }

    func beginHistory(through seq: Int) {
        lastObservedSeq = seq
        unseen = 0
    }

    func received(through seq: Int, countAfter: (Int) -> Int) {
        guard seq > lastObservedSeq else { return }
        if lastObservedSeq > 0 { received(countAfter(lastObservedSeq)) }
        lastObservedSeq = seq
    }

    func received(_ count: @autoclosure () -> Int) {
        if reading || touching || paused { unseen += count() }
    }

    fileprivate func measured(_ band: ScrollBand, atBottom: Bool) {
        self.band = band
        self.atBottom = atBottom
        updateJump()
    }

    private func setReading(_ value: Bool) {
        if reading != value { reading = value }
    }

    private func setInteracting(_ value: Bool) {
        if interacting != value { interacting = value }
    }

    private func updateJump() {
        let next: Bool = if !reading {
            false
        } else if showJump {
            band != .near && band != .close
        } else {
            band == .far
        }
        if showJump != next { showJump = next }
    }

    func refresh(_ proxy: ScrollViewProxy) {
        guard !reading, !paused else { return }
        guard !touching, !animating else {
            missedUpdate = true
            return
        }
        if let pending, !pending.onlyIfNotAtBottom { return }
        enqueue(Request(proxy: proxy, id: Self.bottom, anchor: .bottom, animation: nil, automatic: true))
    }

    func refreshIfNeeded(_ proxy: ScrollViewProxy, recordIfBusy: Bool = true) {
        guard !reading, !paused else { return }
        guard !touching, !animating else {
            if recordIfBusy && !atBottom { missedViewportUpdate = true }
            return
        }
        guard !atBottom, pending == nil else { return }
        enqueue(Request(proxy: proxy, id: Self.bottom, anchor: .bottom, animation: nil, automatic: true, onlyIfNotAtBottom: true))
    }

    #if os(iOS)
    func waitForFrame() async {
        guard !Task.isCancelled else { return }
        nextFrameWaiterID &+= 1
        let id = nextFrameWaiterID
        await withTaskCancellationHandler {
            await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
                if Task.isCancelled {
                    continuation.resume()
                    return
                }
                frameWaiters[id] = continuation
                schedule()
            }
        } onCancel: {
            Task { @MainActor [weak self] in
                self?.resumeFrameWaiter(id)
            }
        }
    }

    private func resumeFrameWaiter(_ id: UInt64) {
        frameWaiters.removeValue(forKey: id)?.resume()
    }

    private func resumeAllFrameWaiters() {
        guard !frameWaiters.isEmpty else { return }
        let waiters = frameWaiters
        frameWaiters.removeAll()
        for continuation in waiters.values {
            continuation.resume()
        }
    }
    #endif

    func latest(_ proxy: ScrollViewProxy, animation: Animation? = nil) {
        cancel()
        setReading(false)
        if unseen != 0 { unseen = 0 }
        enqueue(Request(proxy: proxy, id: Self.bottom, anchor: .bottom, animation: animation, automatic: false))
    }

    func jump(
        _ proxy: ScrollViewProxy, to id: String, anchor: UnitPoint?,
        animation: Animation? = nil, unread: Bool = false
    ) {
        cancel()
        setReading(true)
        settlingUnread = unread
        enqueue(Request(proxy: proxy, id: id, anchor: anchor, animation: animation, automatic: false))
    }

    /// Selection and editing temporarily reveal a row without changing the previous mode.
    func reveal(_ proxy: ScrollViewProxy, id: String, anchor: UnitPoint? = nil) {
        cancel()
        enqueue(Request(proxy: proxy, id: id, anchor: anchor, animation: nil, automatic: false))
    }

    func cancel() {
        generation &+= 1
        pending = nil
        settlingUnread = false
        animating = false
        missedUpdate = false
        missedViewportUpdate = false
        touching = false
        setInteracting(false)
        settling?.cancel()
        settling = nil
        legacyDragging = false
        #if os(iOS)
        resumeAllFrameWaiters()
        #endif
    }

    fileprivate func pause(_ value: Bool) {
        // A reply may have grown while an editor or the selection bar was open.
        if paused && !value && !reading && pending == nil {
            setReading(!near)
            if near && unseen != 0 { unseen = 0 }
        }
        paused = value
        if value, pending?.automatic == true { pending = nil }
    }

    fileprivate func touch(interacting: Bool = false) {
        if interacting { setInteracting(true) }
        guard !touching else { return }
        let interrupted = pending?.automatic == true && pending?.onlyIfNotAtBottom == false
        let interruptedViewport = pending?.automatic == true && pending?.onlyIfNotAtBottom == true
        cancel()
        touching = true
        if interacting { setInteracting(true) }
        missedUpdate = interrupted
        missedViewportUpdate = interruptedViewport
    }

    fileprivate func animationBegan() { animating = true }

    fileprivate func release(_ proxy: ScrollViewProxy, tapped: Bool = false) {
        guard touching || animating else { return }
        if touching && !tapped { setReading(!near) }
        touching = false
        setInteracting(false)
        animating = false
        if !reading {
            if unseen != 0 { unseen = 0 }
            if missedUpdate { refresh(proxy) }
            else if missedViewportUpdate { refreshIfNeeded(proxy) }
        }
        missedUpdate = false
        missedViewportUpdate = false
    }

    private func enqueue(_ request: Request) {
        pending = request
        schedule()
    }

    private func schedule() {
        guard !scheduled else { return }
        scheduled = true
        #if os(iOS)
        let frame = CADisplayLink(target: self, selector: #selector(nextFrame(_:)))
        frame.add(to: .main, forMode: .common)
        #else
        DispatchQueue.main.async { [weak self] in self?.flush() }
        #endif
    }

    #if os(iOS)
    @objc private func nextFrame(_ frame: CADisplayLink) {
        frame.invalidate()
        flush()
    }
    #endif

    private func flush() {
        scheduled = false
        #if os(iOS)
        defer { resumeAllFrameWaiters() }
        #endif
        guard let request = pending else {
            // A short unread range can land at the bottom. Wait for its layout,
            // never using the pre-jump geometry to decide whether to resume.
            if settlingUnread && near && !paused {
                setReading(false)
                if unseen != 0 { unseen = 0 }
            }
            settlingUnread = false
            return
        }
        pending = nil
        guard !request.automatic || (!touching && !paused && !reading) else { return }
        guard !request.onlyIfNotAtBottom || !atBottom else { return }
        withAnimation(request.animation) {
            request.proxy.scrollTo(request.id, anchor: request.anchor)
        }
        if settlingUnread { schedule() }
    }

    // iOS 17 and macOS 14 have no scroll phase. Wait for offset changes to stop
    // after a drag. A change of content height alone must never start a drag.
    @ObservationIgnored fileprivate var legacyDragging = false
    @ObservationIgnored fileprivate var legacyGeometry = LegacyGeometry()

    @ObservationIgnored private var lastOffsetChange = ContinuousClock.now

    fileprivate func settle(_ proxy: ScrollViewProxy) {
        guard touching, !legacyDragging else { return }
        lastOffsetChange = .now
        guard settling == nil else { return }
        settling = Task { @MainActor [weak self] in
            while let stamp = self?.lastOffsetChange {
                do { try await Task.sleep(until: stamp.advanced(by: .milliseconds(100)), clock: .continuous) } catch { return }
                guard let self, !Task.isCancelled else { return }
                if stamp != lastOffsetChange { continue }
                settling = nil
                if !legacyDragging { release(proxy) }
                return
            }
        }
    }
}

private struct LegacyGeometry: Equatable {
    var viewport = CGRect.zero
    var contentHeight: CGFloat = 0
    var distance: CGFloat { contentHeight - viewport.maxY }
    var band: ScrollBand { ScrollBand(distance: distance) }
    var atBottom: Bool { distance <= 1 }
}

private struct TranscriptGeometry: Equatable {
    let band: ScrollBand
    let atBottom: Bool
    let height: CGFloat
    let contentHeight: CGFloat

    @available(iOS 18, macOS 15, *)
    init(_ geometry: ScrollGeometry, trackContent: Bool = false) {
        height = geometry.containerSize.height - geometry.contentInsets.bottom
        let fullContentHeight = geometry.contentSize.height
        contentHeight = trackContent ? fullContentHeight : 0
        let distance = fullContentHeight - geometry.contentOffset.y - height
        band = ScrollBand(distance: distance)
        atBottom = distance <= 1
    }
}

#if os(iOS)
@available(iOS 18, *)
private struct SizeChangeAnchorModifier: ViewModifier {
    let follow: TranscriptFollow
    let paused: Bool
    let enabled: Bool

    @ViewBuilder
    func body(content: Content) -> some View {
        if enabled {
            content.defaultScrollAnchor(
                !follow.reading && !follow.interacting && !paused ? .bottom : nil,
                for: .sizeChanges
            )
        } else {
            content
        }
    }
}
#endif

private struct LegacyTranscriptDrag: ViewModifier {
    let follow: TranscriptFollow
    let proxy: ScrollViewProxy
    @GestureState private var dragging = false

    func body(content: Content) -> some View {
        content.simultaneousGesture(
            DragGesture().updating($dragging) { value, active, _ in
                if abs(value.translation.height) > abs(value.translation.width) { active = true }
            }
        )
        .onChange(of: dragging) {
            if dragging { follow.touch() }
            follow.legacyDragging = dragging
            if !dragging { follow.settle(proxy) }
        }
    }
}

extension View {
    @MainActor @ViewBuilder
    func transcriptScroll(_ follow: TranscriptFollow, proxy: ScrollViewProxy, paused: Bool, anchorSizeChanges: Bool = false) -> some View {
        Group {
            if #available(iOS 18, macOS 15, *) {
                #if os(iOS)
                let useSystemAnchor = anchorSizeChanges
                #else
                let useSystemAnchor = false
                #endif
                self
                    .defaultScrollAnchor(.bottom, for: .initialOffset)
                    .defaultScrollAnchor(.bottom, for: .alignment)
                    #if os(iOS)
                    .modifier(SizeChangeAnchorModifier(follow: follow, paused: paused, enabled: useSystemAnchor))
                    #endif
                    .onScrollGeometryChange(for: TranscriptGeometry.self, of: { TranscriptGeometry($0, trackContent: useSystemAnchor) }) { old, new in
                        follow.measured(new.band, atBottom: new.atBottom)
                        if useSystemAnchor {
                            let resized = new.height > 0 && abs(old.height - new.height) > 0.5
                            let contentGrew = new.height > 0 && old.contentHeight > 0 && new.contentHeight > old.contentHeight + 0.5
                            if (resized || contentGrew), !new.atBottom {
                                follow.refreshIfNeeded(proxy, recordIfBusy: resized)
                            }
                        } else if old.height != new.height {
                            follow.refresh(proxy)
                        }
                    }
                    .onScrollPhaseChange { old, phase, context in
                        if phase == .tracking || phase == .interacting {
                            follow.touch(interacting: useSystemAnchor && phase == .interacting)
                        } else if phase == .animating {
                            follow.animationBegan()
                        } else if phase == .idle {
                            let geometry = TranscriptGeometry(context.geometry)
                            follow.measured(geometry.band, atBottom: geometry.atBottom)
                            follow.release(proxy, tapped: old == .tracking)
                        }
                    }
            } else {
                self.defaultScrollAnchor(.bottom)
                    .modifier(LegacyTranscriptDrag(follow: follow, proxy: proxy))
            }
        }
        .onChange(of: paused, initial: true) { follow.pause(paused) }
        .onDisappear { follow.cancel() }
    }

    @MainActor @ViewBuilder
    func transcriptContent(_ follow: TranscriptFollow, proxy: ScrollViewProxy, anchorSizeChanges: Bool = false) -> some View {
        if #available(iOS 18, macOS 15, *) {
            self
        } else {
            #if os(iOS)
            let useSystemAnchor = anchorSizeChanges
            #else
            let useSystemAnchor = false
            #endif
            self.onGeometryChange(for: LegacyGeometry.self) { geometry in
                LegacyGeometry(viewport: geometry.bounds(of: .scrollView) ?? .zero, contentHeight: geometry.size.height)
            } action: { new in
                let old = follow.legacyGeometry
                follow.legacyGeometry = new
                follow.measured(new.band, atBottom: new.atBottom)
                if useSystemAnchor {
                    let resized = new.viewport.height > 0 && abs(old.viewport.height - new.viewport.height) > 0.5
                    let contentGrew = new.viewport.height > 0 && old.contentHeight > 0 && new.contentHeight > old.contentHeight + 0.5
                    if (resized || contentGrew), !new.atBottom {
                        follow.refreshIfNeeded(proxy, recordIfBusy: resized)
                    }
                } else if old.viewport.height != new.viewport.height {
                    follow.refresh(proxy)
                }
                guard old.viewport.minY != new.viewport.minY else { return }
                #if os(macOS)
                if old.contentHeight == new.contentHeight && old.viewport.height == new.viewport.height { follow.touch() }
                #endif
                follow.settle(proxy)
            }
        }
    }
}
