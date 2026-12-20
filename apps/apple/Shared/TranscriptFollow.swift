import SwiftUI

#if os(iOS)
import UIKit
#elseif os(macOS)
import AppKit

enum TranscriptContentResize: Sendable {
    case expand
    case collapse
}

private struct TranscriptContentResizeKey: EnvironmentKey {
    static var defaultValue: (@MainActor (TranscriptContentResize) -> Void)? { nil }
}

extension EnvironmentValues {
    var transcriptContentResize: (@MainActor (TranscriptContentResize) -> Void)? {
        get { self[TranscriptContentResizeKey.self] }
        set { self[TranscriptContentResizeKey.self] = newValue }
    }
}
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
    @ObservationIgnored private(set) var hasMeasured = false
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
    @ObservationIgnored private var nextFrameWaiterID: UInt64 = 0
    @ObservationIgnored private var frameWaiters: [UInt64: CheckedContinuation<Void, Never>] = [:]
    #if os(macOS)
    @ObservationIgnored private var scheduledTask: Task<Void, Never>?
    @ObservationIgnored private var scheduledDelayed = false
    @ObservationIgnored private var lastFlushAt: ContinuousClock.Instant?
    @ObservationIgnored private var legacyProgrammaticUntil: ContinuousClock.Instant?
    @ObservationIgnored private var legacyProgrammaticDownwardOnly = false
    @ObservationIgnored fileprivate var legacyLiveScrolling = false
    @ObservationIgnored private var measureEpoch: UInt64 = 0
    @ObservationIgnored private var recheckEpoch: UInt64 = 0
    @ObservationIgnored private var recheckFrames = 0

    static var macFrameInterval: Duration {
        let fps = max(60, NSScreen.main?.maximumFramesPerSecond ?? 60)
        return .nanoseconds(1_000_000_000 / fps)
    }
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
        hasMeasured = true
        #if os(macOS)
        measureEpoch &+= 1
        #endif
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
                #if os(macOS)
                schedule(waitForNextFrame: true)
                #else
                schedule()
                #endif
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
        #if os(macOS)
        scheduledTask?.cancel()
        scheduledTask = nil
        scheduled = false
        scheduledDelayed = false
        legacyProgrammaticUntil = nil
        legacyProgrammaticDownwardOnly = false
        legacyLiveScrolling = false
        recheckFrames = 0
        #endif
        resumeAllFrameWaiters()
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

    #if os(iOS)
    private func schedule() {
        guard !scheduled else { return }
        scheduled = true
        let frame = CADisplayLink(target: self, selector: #selector(nextFrame(_:)))
        frame.add(to: .main, forMode: .common)
    }

    @objc private func nextFrame(_ frame: CADisplayLink) {
        frame.invalidate()
        flush()
    }
    #else
    private func schedule(waitForNextFrame: Bool = false) {
        let urgent = pending?.automatic == false && !waitForNextFrame
        if scheduled {
            guard urgent && scheduledDelayed else { return }
            scheduledTask?.cancel()
            scheduledTask = nil
            scheduled = false
            scheduledDelayed = false
        }
        scheduled = true
        let delay: Duration
        if urgent {
            delay = .zero
        } else if waitForNextFrame || (!hasMeasured && pending?.onlyIfNotAtBottom == true) {
            delay = Self.macFrameInterval
        } else if let last = lastFlushAt {
            let elapsed = last.duration(to: .now)
            let interval = Self.macFrameInterval
            delay = elapsed < interval ? interval - elapsed : .zero
        } else {
            delay = .zero
        }
        scheduledDelayed = delay > .zero
        scheduledTask = Task { @MainActor [weak self] in
            if delay > .zero {
                do { try await Task.sleep(for: delay, clock: .continuous) } catch { return }
            } else {
                await Task.yield()
            }
            guard !Task.isCancelled, let self else { return }
            self.scheduledTask = nil
            self.scheduledDelayed = false
            self.flush()
        }
    }
    #endif

    private func flush() {
        scheduled = false
        defer { resumeAllFrameWaiters() }
        guard let request = pending else {
            // A short unread range can land at the bottom. Wait for its layout,
            // never using the pre-jump geometry to decide whether to resume.
            if settlingUnread && near && !paused {
                setReading(false)
                if unseen != 0 { unseen = 0 }
            }
            settlingUnread = false
            #if os(macOS)
            if recheckFrames > 0 {
                if measureEpoch != recheckEpoch || recheckFrames == 1 {
                    recheckFrames = 0
                    if atBottom && !paused && !touching {
                        setReading(false)
                        if unseen != 0 { unseen = 0 }
                    }
                } else {
                    recheckFrames -= 1
                    schedule(waitForNextFrame: true)
                }
            }
            #endif
            return
        }
        pending = nil
        guard !request.automatic || (!touching && !paused && !reading) else { return }
        guard !request.onlyIfNotAtBottom || !atBottom else { return }
        #if os(macOS)
        lastFlushAt = ContinuousClock.now
        legacyProgrammaticDownwardOnly = request.id == Self.bottom
        legacyProgrammaticUntil = ContinuousClock.now.advanced(by: .milliseconds(request.animation == nil ? 120 : 320))
        #endif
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
        #if os(macOS)
        let activeDrag = legacyDragging || legacyLiveScrolling
        #else
        let activeDrag = legacyDragging
        #endif
        guard touching, !activeDrag else { return }
        lastOffsetChange = .now
        guard settling == nil else { return }
        settling = Task { @MainActor [weak self] in
            while let stamp = self?.lastOffsetChange {
                do { try await Task.sleep(until: stamp.advanced(by: .milliseconds(100)), clock: .continuous) } catch { return }
                guard let self, !Task.isCancelled else { return }
                if stamp != lastOffsetChange { continue }
                settling = nil
                #if os(macOS)
                let stillDragging = legacyDragging || legacyLiveScrolling
                #else
                let stillDragging = legacyDragging
                #endif
                if !stillDragging { release(proxy) }
                return
            }
        }
    }
    #if os(macOS)
    /// Hold the reader's position when expanding an inline code/diff/table block at the bottom,
    /// then resume following automatically if the transcript still fits at the bottom.
    func beginContentExpansion() {
        guard !reading, !paused else { return }
        cancel()
        setReading(true)
        scheduleBottomRecheck()
    }

    func beginContentCollapse() {
        guard reading, !paused, !touching, pending == nil, !settlingUnread else { return }
        scheduleBottomRecheck()
    }

    private func scheduleBottomRecheck() {
        recheckEpoch = measureEpoch
        recheckFrames = 10
        schedule(waitForNextFrame: true)
    }

    fileprivate func beginLegacyLiveScroll() {
        legacyProgrammaticUntil = nil
        legacyProgrammaticDownwardOnly = false
        touch(interacting: true)
        settling?.cancel()
        settling = nil
        legacyLiveScrolling = true
    }

    fileprivate func endLegacyLiveScroll(_ proxy: ScrollViewProxy) {
        guard legacyLiveScrolling else { return }
        legacyLiveScrolling = false
        settle(proxy)
    }

    fileprivate func pulseLegacyDiscreteScroll(_ proxy: ScrollViewProxy) {
        legacyProgrammaticUntil = nil
        legacyProgrammaticDownwardOnly = false
        touch(interacting: true)
        settle(proxy)
    }
    fileprivate func handleLegacyOffsetChange(old: LegacyGeometry, new: LegacyGeometry) {
        let scrolledUp = new.viewport.minY < old.viewport.minY - 0.5
        let heightUnchanged = abs(old.contentHeight - new.contentHeight) <= 0.5
            && abs(old.viewport.height - new.viewport.height) <= 0.5
        let contentDidNotShrink = new.contentHeight >= old.contentHeight - 0.5
        if let until = legacyProgrammaticUntil {
            if ContinuousClock.now < until, !(legacyProgrammaticDownwardOnly && scrolledUp) {
                if legacyProgrammaticDownwardOnly && new.atBottom {
                    legacyProgrammaticUntil = nil
                }
                return
            }
            legacyProgrammaticUntil = nil
        }
        if heightUnchanged || (scrolledUp && contentDidNotShrink) {
            touch()
        }
    }
    #endif
}

fileprivate struct LegacyGeometry: Equatable {
    var viewport = CGRect.zero
    var contentHeight: CGFloat = 0
    var valid: Bool { viewport.height > 0 && contentHeight > 0 }
    var distance: CGFloat { contentHeight - viewport.maxY }
    var band: ScrollBand { ScrollBand(distance: distance) }
    var overshotBottom: Bool {
        valid && viewport.minY > max(0, contentHeight - viewport.height) + 2
    }
    var atBottom: Bool { valid && !overshotBottom && distance <= 1 }
}

private struct TranscriptGeometry: Equatable {
    let valid: Bool
    let band: ScrollBand
    let atBottom: Bool
    let overshotBottom: Bool
    let height: CGFloat
    let contentHeight: CGFloat

    @available(iOS 18, macOS 15, *)
    init(_ geometry: ScrollGeometry, trackContent: Bool = false) {
        height = geometry.containerSize.height - geometry.contentInsets.bottom
        let fullContentHeight = geometry.contentSize.height
        valid = height > 0 && fullContentHeight > 0
        contentHeight = trackContent ? fullContentHeight : 0
        let maxOffsetY = max(-geometry.contentInsets.top, fullContentHeight - height)
        overshotBottom = valid && geometry.contentOffset.y > maxOffsetY + 2
        let distance = fullContentHeight - geometry.contentOffset.y - height
        band = ScrollBand(distance: distance)
        atBottom = valid && !overshotBottom && distance <= 1
    }
}

#if os(macOS)
@available(macOS 15, *)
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
                let trackContent = anchorSizeChanges
                // UIKit's UIScrollView + LazyVStack inside a minHeight frame can overshoot or fail to realize
                // cells when `.defaultScrollAnchor(.bottom, for: .sizeChanges)` runs alongside `scrollTo`.
                // Keep system size-change anchoring on macOS and drive iOS bottom-follow from geometry updates.
                #if os(macOS)
                let useSystemAnchor = anchorSizeChanges
                #endif
                self
                    .defaultScrollAnchor(.bottom, for: .initialOffset)
                    .defaultScrollAnchor(.bottom, for: .alignment)
                    #if os(macOS)
                    .modifier(SizeChangeAnchorModifier(follow: follow, paused: paused, enabled: useSystemAnchor))
                    #endif
                    .onScrollGeometryChange(for: TranscriptGeometry.self, of: { TranscriptGeometry($0, trackContent: trackContent) }) { old, new in
                        guard new.valid else { return }
                        follow.measured(new.band, atBottom: new.atBottom)
                        let becameReady = !old.valid
                        if trackContent {
                            let resized = old.height > 0 && abs(old.height - new.height) > 0.5
                            let contentGrew = old.contentHeight > 0 && new.contentHeight > old.contentHeight + 0.5
                            if (becameReady || resized || contentGrew || new.overshotBottom), !new.atBottom {
                                follow.refreshIfNeeded(proxy, recordIfBusy: resized || becameReady)
                            }
                        } else if old.height != new.height {
                            follow.refresh(proxy)
                        } else if (becameReady || new.overshotBottom), !new.atBottom {
                            follow.refreshIfNeeded(proxy, recordIfBusy: false)
                        }
                    }
                    .onScrollPhaseChange { old, phase, context in
                        #if os(macOS)
                        let isUserScroll = phase == .tracking || phase == .interacting || phase == .decelerating
                        let isActiveMotion = phase == .interacting || phase == .decelerating
                        #else
                        let isUserScroll = phase == .tracking || phase == .interacting
                        #endif
                        if isUserScroll {
                            #if os(macOS)
                            follow.touch(interacting: useSystemAnchor && isActiveMotion)
                            #else
                            follow.touch()
                            #endif
                        } else if phase == .animating {
                            follow.animationBegan()
                        } else if phase == .idle {
                            let geometry = TranscriptGeometry(context.geometry)
                            if geometry.valid {
                                follow.measured(geometry.band, atBottom: geometry.atBottom)
                            }
                            follow.release(proxy, tapped: old == .tracking)
                        }
                    }
            } else {
                #if os(macOS)
                self.modifier(LegacyMacScrollAnchorModifier(follow: follow, paused: paused, enabled: anchorSizeChanges))
                    .modifier(LegacyTranscriptDrag(follow: follow, proxy: proxy))
                #else
                self.defaultScrollAnchor(.bottom)
                    .modifier(LegacyTranscriptDrag(follow: follow, proxy: proxy))
                #endif
            }
        }
        .onChange(of: paused, initial: true) { follow.pause(paused) }
        .onDisappear { follow.cancel() }
        #if os(macOS)
        .environment(\.transcriptContentResize) { [weak follow] kind in
            switch kind {
            case .expand: follow?.beginContentExpansion()
            case .collapse: follow?.beginContentCollapse()
            }
        }
        #endif
    }

    @MainActor @ViewBuilder
    func transcriptContent(_ follow: TranscriptFollow, proxy: ScrollViewProxy, anchorSizeChanges: Bool = false) -> some View {
        if #available(iOS 18, macOS 15, *) {
            self
        } else {
            let trackContent = anchorSizeChanges
            self.onGeometryChange(for: LegacyGeometry.self) { geometry in
                LegacyGeometry(viewport: geometry.bounds(of: .scrollView) ?? .zero, contentHeight: geometry.size.height)
            } action: { new in
                let old = follow.legacyGeometry
                follow.legacyGeometry = new
                if new.valid {
                    follow.measured(new.band, atBottom: new.atBottom)
                    let becameReady = !old.valid
                    if trackContent {
                        let resized = old.viewport.height > 0 && abs(old.viewport.height - new.viewport.height) > 0.5
                        let contentGrew = old.contentHeight > 0 && new.contentHeight > old.contentHeight + 0.5
                        if (becameReady || resized || contentGrew || new.overshotBottom), !new.atBottom {
                            follow.refreshIfNeeded(proxy, recordIfBusy: resized || becameReady)
                        }
                    } else if old.viewport.height != new.viewport.height {
                        follow.refresh(proxy)
                    } else if (becameReady || new.overshotBottom), !new.atBottom {
                        follow.refreshIfNeeded(proxy, recordIfBusy: false)
                    }
                }
                #if os(macOS)
                guard old.viewport.height > 0, abs(old.viewport.minY - new.viewport.minY) > 0.5 else { return }
                follow.handleLegacyOffsetChange(old: old, new: new)
                #else
                guard old.viewport.minY != new.viewport.minY else { return }
                #endif
                follow.settle(proxy)
            }
            #if os(macOS)
            .background(LegacyMacScrollProbe(follow: follow, proxy: proxy).accessibilityHidden(true))
            #endif
        }
    }
}

#if os(macOS)
/// Mirrors `SizeChangeAnchorModifier` on macOS 14 without changing view identity, so manual
/// expansion or reading lifts `.defaultScrollAnchor(.bottom)` instead of snapping to the end.
private struct LegacyMacScrollAnchorModifier: ViewModifier {
    let follow: TranscriptFollow
    let paused: Bool
    let enabled: Bool

    func body(content: Content) -> some View {
        let anchored = !enabled || (!follow.reading && !follow.interacting && !paused)
        content.defaultScrollAnchor(anchored ? .bottom : nil)
    }
}

/// Observes live-scroll notifications strictly on the enclosing transcript `NSScrollView`
/// so real user wheel/trackpad scrolling preempts macOS 14 programmatic-scroll suppression.
private struct LegacyMacScrollProbe: NSViewRepresentable {
    let follow: TranscriptFollow
    let proxy: ScrollViewProxy

    final class Marker: NSView {
        weak var follow: TranscriptFollow?
        var proxy: ScrollViewProxy?
        private weak var observedScrollView: NSScrollView?
        private var inPairedGesture = false
        private var startOriginY: CGFloat?
        private var liveActive = false
        private var resolveScheduled = false

        override func hitTest(_ point: NSPoint) -> NSView? { nil }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if window == nil { attach(nil) } else { scheduleResolve() }
        }

        override func viewDidMoveToSuperview() {
            super.viewDidMoveToSuperview()
            if superview == nil { attach(nil) } else { scheduleResolve() }
        }

        func sync(follow: TranscriptFollow, proxy: ScrollViewProxy) {
            self.follow = follow
            self.proxy = proxy
            if window != nil, enclosingScrollView !== observedScrollView {
                scheduleResolve()
            }
        }

        private func scheduleResolve() {
            guard !resolveScheduled else { return }
            resolveScheduled = true
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.resolveScheduled = false
                guard self.window != nil else {
                    self.attach(nil)
                    return
                }
                self.attach(self.enclosingScrollView)
            }
        }

        private func attach(_ scrollView: NSScrollView?) {
            guard observedScrollView !== scrollView else { return }
            if liveActive, let proxy {
                follow?.endLegacyLiveScroll(proxy)
            }
            inPairedGesture = false
            liveActive = false
            startOriginY = nil
            removeObservers()
            observedScrollView = scrollView
            guard let scrollView else { return }
            let center = NotificationCenter.default
            center.addObserver(self, selector: #selector(liveScrollWillStart(_:)), name: NSScrollView.willStartLiveScrollNotification, object: scrollView)
            center.addObserver(self, selector: #selector(liveScrollDidScroll(_:)), name: NSScrollView.didLiveScrollNotification, object: scrollView)
            center.addObserver(self, selector: #selector(liveScrollDidEnd(_:)), name: NSScrollView.didEndLiveScrollNotification, object: scrollView)
        }

        private func removeObservers() {
            let center = NotificationCenter.default
            center.removeObserver(self, name: NSScrollView.willStartLiveScrollNotification, object: nil)
            center.removeObserver(self, name: NSScrollView.didLiveScrollNotification, object: nil)
            center.removeObserver(self, name: NSScrollView.didEndLiveScrollNotification, object: nil)
        }

        func tearDown() {
            attach(nil)
            proxy = nil
            follow = nil
        }

        @objc private func liveScrollWillStart(_ note: Notification) {
            guard let scrollView = observedScrollView else { return }
            inPairedGesture = true
            startOriginY = scrollView.contentView.bounds.origin.y
        }

        @objc private func liveScrollDidScroll(_ note: Notification) {
            guard let scrollView = observedScrollView else { return }
            guard inPairedGesture else {
                // Discrete wheel events may post didLiveScroll without willStart/didEnd.
                if let proxy {
                    follow?.pulseLegacyDiscreteScroll(proxy)
                }
                return
            }
            let y = scrollView.contentView.bounds.origin.y
            if !liveActive || follow?.legacyLiveScrolling == false {
                if !liveActive, let start = startOriginY, abs(y - start) <= 0.5 { return }
                liveActive = true
                follow?.beginLegacyLiveScroll()
            }
        }

        @objc private func liveScrollDidEnd(_ note: Notification) {
            inPairedGesture = false
            startOriginY = nil
            guard liveActive else { return }
            liveActive = false
            if let proxy {
                follow?.endLegacyLiveScroll(proxy)
            }
        }

        deinit {
            let center = NotificationCenter.default
            center.removeObserver(self, name: NSScrollView.willStartLiveScrollNotification, object: nil)
            center.removeObserver(self, name: NSScrollView.didLiveScrollNotification, object: nil)
            center.removeObserver(self, name: NSScrollView.didEndLiveScrollNotification, object: nil)
        }
    }

    func makeNSView(context: Context) -> Marker {
        let view = Marker()
        view.follow = follow
        view.proxy = proxy
        return view
    }

    func updateNSView(_ nsView: Marker, context: Context) {
        nsView.sync(follow: follow, proxy: proxy)
    }

    static func dismantleNSView(_ nsView: Marker, coordinator: ()) {
        nsView.tearDown()
    }
}
#endif
