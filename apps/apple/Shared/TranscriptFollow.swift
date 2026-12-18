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
    private(set) var showJump = false
    private(set) var unseen = 0
    @ObservationIgnored private(set) var generation = 0
    @ObservationIgnored private var lastObservedSeq = 0
    @ObservationIgnored private var band: ScrollBand = .near
    private var near: Bool { band == .near }
    @ObservationIgnored private var settlingUnread = false
    @ObservationIgnored private var animating = false
    @ObservationIgnored private var touching = false
    @ObservationIgnored private var paused = false
    @ObservationIgnored private var missedUpdate = false
    @ObservationIgnored private var pending: Request?
    @ObservationIgnored private var scheduled = false
    @ObservationIgnored private var settling: Task<Void, Never>?

    private struct Request {
        let proxy: ScrollViewProxy
        let id: String
        let anchor: UnitPoint?
        let animation: Animation?
        let automatic: Bool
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

    fileprivate func measured(_ band: ScrollBand) {
        self.band = band
        updateJump()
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
        guard pending == nil else { return }
        enqueue(Request(proxy: proxy, id: Self.bottom, anchor: .bottom, animation: nil, automatic: true))
    }

    func latest(_ proxy: ScrollViewProxy, animation: Animation? = nil) {
        cancel()
        reading = false
        unseen = 0
        enqueue(Request(proxy: proxy, id: Self.bottom, anchor: .bottom, animation: animation, automatic: false))
    }

    func jump(
        _ proxy: ScrollViewProxy, to id: String, anchor: UnitPoint?,
        animation: Animation? = nil, unread: Bool = false
    ) {
        cancel()
        reading = true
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
        touching = false
        settling?.cancel()
        settling = nil
        legacyDragging = false
    }

    fileprivate func pause(_ value: Bool) {
        // A reply may have grown while an editor or the selection bar was open.
        if paused && !value && !reading && pending == nil {
            reading = !near
            if near { unseen = 0 }
        }
        paused = value
        if value, pending?.automatic == true { pending = nil }
    }

    fileprivate func touch() {
        guard !touching else { return }
        let interrupted = pending?.automatic == true
        cancel()
        touching = true
        missedUpdate = interrupted
    }

    fileprivate func animationBegan() { animating = true }

    fileprivate func release(_ proxy: ScrollViewProxy, tapped: Bool = false) {
        guard touching || animating else { return }
        if touching && !tapped { reading = !near }
        touching = false
        animating = false
        if !reading {
            unseen = 0
            if missedUpdate { refresh(proxy) }
        }
        missedUpdate = false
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
        guard let request = pending else {
            // A short unread range can land at the bottom. Wait for its layout,
            // never using the pre-jump geometry to decide whether to resume.
            if settlingUnread && near && !paused {
                reading = false
                unseen = 0
            }
            settlingUnread = false
            return
        }
        pending = nil
        guard !request.automatic || (!touching && !paused && !reading) else { return }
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
    var band: ScrollBand { ScrollBand(distance: contentHeight - viewport.maxY) }
}

private struct TranscriptGeometry: Equatable {
    let band: ScrollBand
    let height: CGFloat

    @available(iOS 18, macOS 15, *)
    init(_ geometry: ScrollGeometry) {
        height = geometry.containerSize.height - geometry.contentInsets.bottom
        band = ScrollBand(distance: geometry.contentSize.height - geometry.contentOffset.y - height)
    }
}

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
    func transcriptScroll(_ follow: TranscriptFollow, proxy: ScrollViewProxy, paused: Bool) -> some View {
        Group {
            if #available(iOS 18, macOS 15, *) {
                self
                    .defaultScrollAnchor(.bottom, for: .initialOffset)
                    .defaultScrollAnchor(.bottom, for: .alignment)
                    .onScrollGeometryChange(for: TranscriptGeometry.self, of: { TranscriptGeometry($0) }) { old, new in
                        follow.measured(new.band)
                        if old.height != new.height { follow.refresh(proxy) }
                    }
                    .onScrollPhaseChange { old, phase, context in
                        if phase == .tracking || phase == .interacting {
                            follow.touch()
                        } else if phase == .animating {
                            follow.animationBegan()
                        } else if phase == .idle {
                            follow.measured(TranscriptGeometry(context.geometry).band)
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
    func transcriptContent(_ follow: TranscriptFollow, proxy: ScrollViewProxy) -> some View {
        if #available(iOS 18, macOS 15, *) {
            self
        } else {
            self.onGeometryChange(for: LegacyGeometry.self) { geometry in
                LegacyGeometry(viewport: geometry.bounds(of: .scrollView) ?? .zero, contentHeight: geometry.size.height)
            } action: { new in
                let old = follow.legacyGeometry
                follow.legacyGeometry = new
                follow.measured(new.band)
                if old.viewport.height != new.viewport.height { follow.refresh(proxy) }
                guard old.viewport.minY != new.viewport.minY else { return }
                #if os(macOS)
                if old.contentHeight == new.contentHeight && old.viewport.height == new.viewport.height { follow.touch() }
                #endif
                follow.settle(proxy)
            }
        }
    }
}
