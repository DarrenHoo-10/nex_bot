import SwiftUI
import Observation
#if os(macOS)
import AppKit
#endif

// Shared Tone list highlight and select primitives (web `src/personal/ui/motion.tsx` `useHoverLens`,
// `src/personal/ui/glide.ts` `installMenuGlide`, and `src/personal/ui/Select.tsx`).
//
// Performance model:
// - `ToneHoverGlideState` stores its observable geometry (`rect`, `isVisible`, `animateGeometry`) so ONLY
//   the single background `ToneHoverGlideLens` subscribes to hover moves.
// - Parent lists and sibling rows never read observed state during hover, avoiding full-list re-evaluation.
// - A fresh entry snaps into place and fades in (140ms); row-to-row moves glide smoothly (220ms ease-out).
// - Leaving a row defers hiding briefly (55ms) so crossing the 2pt gap to the next row never drops through nil.
// - Keyboard navigation locks out synthetic hover events caused by scrolling until the pointer actually moves.

// MARK: - Gliding highlight engine

@MainActor @Observable
final class ToneHoverGlideState {
    nonisolated let spaceName = "tone.glide." + UUID().uuidString

    /// Observed strictly by `ToneHoverGlideLens`.
    private(set) var rect: CGRect = .zero
    private(set) var isVisible = false
    private(set) var animateGeometry = false

    /// Non-observed mirrors so item callbacks and keyboard handlers can read active/mounted/viewport state without subscribing views.
    @ObservationIgnored private(set) var activeID: AnyHashable?
    @ObservationIgnored private var activeRect: CGRect = .zero
    @ObservationIgnored private var viewportRect: CGRect = .zero
    @ObservationIgnored private var visibleFlag = false
    @ObservationIgnored private var mountedCounts: [AnyHashable: Int] = [:]
    @ObservationIgnored private var clearTask: Task<Void, Never>?
    @ObservationIgnored private var clearGeneration: UInt64 = 0
    #if os(macOS)
    @ObservationIgnored private var keyboardAnchorMouseLocation: NSPoint?
    @ObservationIgnored private var pointerMoveToken: Any?
    @ObservationIgnored private var pointerRowID: AnyHashable?
    @ObservationIgnored private var pointerReclaim: (@MainActor () -> Void)?
    #endif

    func activeValue<T>(as _: T.Type = T.self) -> T? {
        activeID?.base as? T
    }

    private var activeIntersectsViewport: Bool {
        guard activeRect.width > 0, activeRect.height > 0 else { return false }
        guard viewportRect.width > 0, viewportRect.height > 0 else { return true }
        return activeRect.intersects(viewportRect)
    }

    /// Returns the active highlighted value only while its lens is visible, its row is mounted, and it intersects the viewport.
    func visibleActiveValue<T>(as _: T.Type = T.self) -> T? {
        guard visibleFlag, let activeID, (mountedCounts[activeID] ?? 0) > 0, activeIntersectsViewport else { return nil }
        return activeID.base as? T
    }

    /// Returns `true` only when `id` is the active visible highlight, its row is mounted, and it intersects the viewport.
    func isVisiblyActive<ID: Hashable>(id: ID) -> Bool {
        let key = AnyHashable(id)
        return visibleFlag && activeID == key && (mountedCounts[key] ?? 0) > 0 && activeIntersectsViewport
    }

    func updateViewport(_ rect: CGRect) {
        viewportRect = rect
    }

    func markMounted(id: AnyHashable) {
        mountedCounts[id, default: 0] += 1
    }

    func markUnmounted(id: AnyHashable) {
        guard let count = mountedCounts[id] else { return }
        if count <= 1 {
            mountedCounts.removeValue(forKey: id)
        } else {
            mountedCounts[id] = count - 1
        }
    }

    #if os(macOS)
    /// Returns `true` when keyboard navigation is temporarily locking out synthetic scroll-induced hover events.
    var isHoverSuppressed: Bool { keyboardAnchorMouseLocation != nil }

    /// Ignores synthetic `onHover` callbacks caused by keyboard-driven scrolling until the pointer actually moves >= 2pt.
    func suppressHoverUntilPointerMoves() {
        keyboardAnchorMouseLocation = NSEvent.mouseLocation
        installPointerMoveMonitor()
    }

    /// Returns `true` when pointer input is allowed (unlocking once the cursor moves >= 2pt).
    func acceptPointerHover() -> Bool {
        guard let anchor = keyboardAnchorMouseLocation else { return true }
        let now = NSEvent.mouseLocation
        if hypot(now.x - anchor.x, now.y - anchor.y) >= 2.0 {
            unlockPointerHover()
            return true
        }
        return false
    }

    func setPointerRow(id: AnyHashable, reclaim: @escaping @MainActor () -> Void) {
        pointerRowID = id
        pointerReclaim = reclaim
    }

    func clearPointerRow(id: AnyHashable) {
        guard pointerRowID == id else { return }
        pointerRowID = nil
        pointerReclaim = nil
    }

    private func installPointerMoveMonitor() {
        guard pointerMoveToken == nil else { return }
        pointerMoveToken = NSEvent.addLocalMonitorForEvents(matching: .mouseMoved) { [weak self] event in
            MainActor.assumeIsolated {
                guard let self else { return }
                if self.acceptPointerHover() {
                    self.pointerReclaim?()
                }
            }
            return event
        }
    }

    private func unlockPointerHover() {
        keyboardAnchorMouseLocation = nil
        removePointerMoveMonitor()
    }

    private func removePointerMoveMonitor() {
        if let token = pointerMoveToken {
            NSEvent.removeMonitor(token)
        }
        pointerMoveToken = nil
    }

    func cleanup() {
        clearImmediately()
        unlockPointerHover()
        pointerRowID = nil
        pointerReclaim = nil
        mountedCounts.removeAll()
        viewportRect = .zero
    }
    #endif

    func activate(id: AnyHashable, frame: CGRect) {
        guard frame.width > 0, frame.height > 0 else { return }
        clearTask?.cancel()
        clearTask = nil
        clearGeneration &+= 1
        let same = activeID == id
        let wasVisible = isVisible
        activeID = id
        activeRect = frame
        visibleFlag = true
        if same && wasVisible {
            if !rectsClose(rect, frame) {
                animateGeometry = false
                rect = frame
            }
            return
        }
        animateGeometry = wasVisible && rect.width > 0 && rect.height > 0
        rect = frame
        if !wasVisible {
            isVisible = true
        }
    }

    func updateFrameIfActive(id: AnyHashable, frame: CGRect) {
        guard activeID == id, frame.width > 0, frame.height > 0 else { return }
        activeRect = frame
        guard !rectsClose(rect, frame) else { return }
        animateGeometry = false
        rect = frame
    }

    func leave(id: AnyHashable) {
        guard activeID == id else { return }
        scheduleClear()
    }

    func clearIfActive(id: AnyHashable) {
        guard activeID == id else { return }
        clearImmediately()
    }

    func clearImmediately() {
        clearTask?.cancel()
        clearTask = nil
        clearGeneration &+= 1
        activeID = nil
        activeRect = .zero
        visibleFlag = false
        animateGeometry = false
        if isVisible {
            isVisible = false
        }
    }

    private func scheduleClear() {
        clearTask?.cancel()
        clearGeneration &+= 1
        let generation = clearGeneration
        clearTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(55))
            guard let self, !Task.isCancelled, self.clearGeneration == generation else { return }
            self.activeID = nil
            self.activeRect = .zero
            self.visibleFlag = false
            self.animateGeometry = false
            if self.isVisible {
                self.isVisible = false
            }
        }
    }

    private func rectsClose(_ a: CGRect, _ b: CGRect) -> Bool {
        abs(a.minX - b.minX) < 0.5
            && abs(a.minY - b.minY) < 0.5
            && abs(a.width - b.width) < 0.5
            && abs(a.height - b.height) < 0.5
    }
}

#if os(macOS)
/// Local key monitor forwarding unmodified ↑ / ↓ while a macOS search `TextField` in the owning window has focus
/// (AppKit's field editor can consume arrow keys before `onKeyPress`), while leaving IME composition untouched.
@MainActor
final class ToneFieldArrowMonitor {
    private var token: Any?
    weak var hostWindow: NSWindow?
    var active = false
    var onArrow: (@MainActor (_ up: Bool) -> Bool)?

    func install() {
        guard token == nil else { return }
        token = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            let code = event.keyCode
            guard code == 125 || code == 126 else { return event }
            let flags = event.modifierFlags.intersection([.shift, .control, .option, .command])
            guard flags.isEmpty else { return event }
            let handled = MainActor.assumeIsolated { () -> Bool in
                guard let self, self.active, let onArrow = self.onArrow,
                      let host = self.hostWindow,
                      let window = event.window,
                      window === host,
                      window === NSApp.keyWindow,
                      window.attachedSheet == nil else { return false }
                guard let responder = window.firstResponder,
                      responder is NSText || responder is NSTextInputClient else { return false }
                if let client = responder as? NSTextInputClient, client.hasMarkedText() {
                    return false
                }
                return onArrow(code == 126)
            }
            return handled ? nil : event
        }
    }

    func remove() {
        active = false
        onArrow = nil
        if let token { NSEvent.removeMonitor(token) }
        token = nil
    }
}

private struct ToneFieldArrowWindowProbe: NSViewRepresentable {
    let monitor: ToneFieldArrowMonitor

    func makeNSView(context: Context) -> Reader {
        let view = Reader()
        view.monitor = monitor
        return view
    }

    func updateNSView(_ nsView: Reader, context: Context) {
        nsView.monitor = monitor
        monitor.hostWindow = nsView.window
    }

    final class Reader: NSView {
        weak var monitor: ToneFieldArrowMonitor?

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            monitor?.hostWindow = window
        }
    }
}

private struct ToneFieldArrowMonitorModifier: ViewModifier {
    let active: Bool
    let onArrow: @MainActor (_ up: Bool) -> Bool
    @State private var monitor = ToneFieldArrowMonitor()

    func body(content: Content) -> some View {
        let _ = {
            monitor.active = active
            monitor.onArrow = onArrow
        }()
        content
            .background {
                ToneFieldArrowWindowProbe(monitor: monitor)
                    .frame(width: 0, height: 0)
                    .allowsHitTesting(false)
            }
            .onChange(of: active, initial: true) { _, isActive in
                if isActive {
                    monitor.active = true
                    monitor.onArrow = onArrow
                    monitor.install()
                } else {
                    monitor.remove()
                }
            }
            .onDisappear { monitor.remove() }
    }
}

extension View {
    /// Forwards unmodified ↑ / ↓ while a macOS search `TextField` in the same window holds focus,
    /// leaving IME composition (`hasMarkedText()`) untouched.
    func toneFieldArrowMonitor(active: Bool, onArrow: @escaping @MainActor (_ up: Bool) -> Bool) -> some View {
        modifier(ToneFieldArrowMonitorModifier(active: active, onArrow: onArrow))
    }
}
#endif

private struct ToneHoverGlideKey: EnvironmentKey {
    static var defaultValue: ToneHoverGlideState? { nil }
}

extension EnvironmentValues {
    var toneHoverGlide: ToneHoverGlideState? {
        get { self[ToneHoverGlideKey.self] }
        set { self[ToneHoverGlideKey.self] = newValue }
    }
}

#if os(macOS)
private struct ToneHoverGlideLens: View {
    let state: ToneHoverGlideState
    let fill: Color
    let cornerRadius: CGFloat
    let border: Color?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let rect = state.rect
        let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
        Color.clear
            .overlay(alignment: .topLeading) {
                shape
                    .fill(fill)
                    .overlay {
                        if let border {
                            shape.strokeBorder(border, lineWidth: 0.5)
                        }
                    }
                    .frame(width: rect.width, height: rect.height)
                    .offset(x: rect.minX, y: rect.minY)
                    .animation(state.animateGeometry ? ToneAnimation.glide(reduceMotion: reduceMotion) : nil, value: rect)
                    .opacity(state.isVisible && rect.width > 0 && rect.height > 0 ? 1 : 0)
                    .animation(ToneAnimation.glideFade(visible: state.isVisible, reduceMotion: reduceMotion), value: state.isVisible)
            }
            .allowsHitTesting(false)
            .accessibilityHidden(true)
    }
}
#endif

private struct ToneGlideContainerModifier: ViewModifier {
    let fill: Color
    let cornerRadius: CGFloat
    let border: Color?
    let clearsOnExit: Bool
    let externalState: ToneHoverGlideState?
    @State private var localState = ToneHoverGlideState()

    private var state: ToneHoverGlideState { externalState ?? localState }

    func body(content: Content) -> some View {
        #if os(macOS)
        content
            .environment(\.toneHoverGlide, state)
            .background {
                ToneHoverGlideLens(state: state, fill: fill, cornerRadius: cornerRadius, border: border)
            }
            .coordinateSpace(.named(state.spaceName))
            .onGeometryChange(for: CGRect.self) { proxy in
                proxy.bounds(of: .scrollView) ?? .zero
            } action: { next in
                state.updateViewport(next)
            }
            .onHover { inside in
                if !inside && clearsOnExit {
                    state.clearImmediately()
                }
            }
            .onDisappear {
                state.cleanup()
            }
        #else
        content
        #endif
    }
}

#if os(macOS)
@MainActor
private final class ToneGlideItemBox {
    var key: AnyHashable = AnyHashable(0)
    var mountedKey: AnyHashable?
    var controlledActive: Bool?
    var suppressed = false
    var hovering = false
    var frame: CGRect = .zero
    var onHover: ((Bool) -> Void)?

    func syncMounted(_ key: AnyHashable, in glide: ToneHoverGlideState) {
        guard mountedKey != key else { return }
        if let old = mountedKey { glide.markUnmounted(id: old) }
        glide.markMounted(id: key)
        mountedKey = key
    }

    func clearMounted(in glide: ToneHoverGlideState) {
        guard let old = mountedKey else { return }
        glide.markUnmounted(id: old)
        mountedKey = nil
    }
}
#endif

private struct ToneGlideItemModifier<ID: Hashable>: ViewModifier {
    let id: ID
    let controlledActive: Bool?
    let suppressed: Bool
    let clearsOnLeave: Bool
    let onHover: ((Bool) -> Void)?
    @Environment(\.toneHoverGlide) private var glide
    #if os(macOS)
    @State private var box = ToneGlideItemBox()
    #endif

    func body(content: Content) -> some View {
        #if os(macOS)
        if let glide {
            let key = AnyHashable(id)
            let spaceName = glide.spaceName
            let _ = {
                box.key = key
                box.controlledActive = controlledActive
                box.suppressed = suppressed
                box.onHover = onHover
            }()
            content
                .onAppear {
                    box.syncMounted(key, in: glide)
                    if controlledActive == true && !suppressed && box.frame.width > 0 && box.frame.height > 0 {
                        glide.activate(id: key, frame: box.frame)
                    }
                }
                .onGeometryChange(for: CGRect.self) { proxy in
                    proxy.frame(in: .named(spaceName))
                } action: { next in
                    box.frame = next
                    guard next.width > 0, next.height > 0 else { return }
                    box.syncMounted(key, in: glide)
                    if let controlledActive {
                        if controlledActive && !suppressed {
                            glide.activate(id: key, frame: next)
                        }
                    } else if !suppressed {
                        if glide.activeID == key && (box.hovering || !clearsOnLeave) {
                            glide.updateFrameIfActive(id: key, frame: next)
                        } else if box.hovering && !glide.isHoverSuppressed {
                            glide.activate(id: key, frame: next)
                        }
                    }
                }
                .onHover { inside in
                    box.hovering = inside
                    if inside {
                        let itemBox = box
                        glide.setPointerRow(id: key) {
                            guard itemBox.hovering, !itemBox.suppressed else { return }
                            itemBox.onHover?(true)
                            if itemBox.controlledActive == nil {
                                glide.activate(id: itemBox.key, frame: itemBox.frame)
                            }
                        }
                        guard glide.acceptPointerHover() else { return }
                    } else {
                        glide.clearPointerRow(id: key)
                    }
                    onHover?(inside)
                    guard controlledActive == nil else { return }
                    if inside && !suppressed {
                        glide.activate(id: key, frame: box.frame)
                    } else if !inside && clearsOnLeave {
                        glide.leave(id: key)
                    }
                }
                .onChange(of: key) { oldKey, newKey in
                    if box.mountedKey != nil {
                        box.syncMounted(newKey, in: glide)
                    }
                    glide.clearPointerRow(id: oldKey)
                    glide.leave(id: oldKey)
                    if box.hovering {
                        let itemBox = box
                        glide.setPointerRow(id: newKey) {
                            guard itemBox.hovering, !itemBox.suppressed else { return }
                            itemBox.onHover?(true)
                            if itemBox.controlledActive == nil {
                                glide.activate(id: itemBox.key, frame: itemBox.frame)
                            }
                        }
                    }
                    if controlledActive == true && !suppressed {
                        glide.activate(id: newKey, frame: box.frame)
                    } else if controlledActive == nil && box.hovering && !suppressed && !glide.isHoverSuppressed {
                        glide.activate(id: newKey, frame: box.frame)
                    }
                }
                .onChange(of: controlledActive) { oldValue, active in
                    if let active {
                        if active && !suppressed {
                            glide.activate(id: key, frame: box.frame)
                        } else if !active {
                            glide.leave(id: key)
                        }
                    } else if box.hovering && !suppressed && !glide.isHoverSuppressed {
                        glide.activate(id: key, frame: box.frame)
                    } else if oldValue == true {
                        glide.leave(id: key)
                    }
                }
                .onChange(of: suppressed) { _, isSuppressed in
                    if isSuppressed {
                        glide.clearIfActive(id: key)
                    } else if controlledActive == true || (controlledActive == nil && box.hovering && !glide.isHoverSuppressed) {
                        glide.activate(id: key, frame: box.frame)
                    }
                }
                .onDisappear {
                    box.hovering = false
                    box.clearMounted(in: glide)
                    glide.clearPointerRow(id: key)
                    glide.leave(id: key)
                }
        } else {
            content
        }
        #else
        content
        #endif
    }
}

extension View {
    /// Installs a single gliding highlight surface behind child rows marked with `toneGlideItem`.
    func toneGlideContainer(
        fill: Color = Theme.wash,
        cornerRadius: CGFloat = ToneRadius.md,
        border: Color? = nil,
        clearsOnExit: Bool = true,
        state: ToneHoverGlideState? = nil
    ) -> some View {
        modifier(ToneGlideContainerModifier(
            fill: fill,
            cornerRadius: cornerRadius,
            border: border,
            clearsOnExit: clearsOnExit,
            externalState: state
        ))
    }

    /// Registers a row in the nearest `toneGlideContainer`.
    /// - When `isActive` is `nil`, pointer hover drives the highlight directly with zero parent invalidation.
    /// - When `isActive` is provided, keyboard + hover active state drives the same gliding highlight.
    func toneGlideItem<ID: Hashable>(
        id: ID,
        isActive: Bool? = nil,
        suppressed: Bool = false,
        clearsOnLeave: Bool = true,
        onHover: ((Bool) -> Void)? = nil
    ) -> some View {
        modifier(ToneGlideItemModifier(
            id: id,
            controlledActive: isActive,
            suppressed: suppressed,
            clearsOnLeave: clearsOnLeave,
            onHover: onHover
        ))
    }
}

// MARK: - Custom Tone dropdown select (web `Select.tsx`)

struct ToneSelectOption: Identifiable, Hashable, Sendable {
    let value: String
    let title: String
    var detail: String? = nil
    var disabled: Bool = false

    var id: String { value }

    static func deduplicated(_ options: [ToneSelectOption]) -> [ToneSelectOption] {
        var seen = Set<String>()
        return options.filter { seen.insert($0.value).inserted }
    }
}

/// Custom dropdown select matching Web `Select.tsx`: smooth trigger chrome, gliding hover/keyboard highlight,
/// typeahead, and keyboard-only auto-scroll (mouse hover never steals scroll position).
/// Falls back to a native `Menu` respecting disabled options on iOS.
struct ToneSelectField: View {
    let label: String
    @Binding var selection: String
    let options: [ToneSelectOption]
    var showsLabel: Bool = true
    var placeholder: String = "请选择"
    var disabled: Bool = false
    var compact: Bool = false
    var identifier: String? = nil

    @Environment(\.isEnabled) private var envEnabled
    #if os(macOS)
    @State private var isOpen = false
    @State private var initialHighlight: String?
    @State private var hovering = false
    @State private var triggerWidth: CGFloat = 220
    @FocusState private var triggerFocused: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    #endif

    var body: some View {
        let uniqueOptions = ToneSelectOption.deduplicated(options)
        let enabledOptions = uniqueOptions.filter { !$0.disabled }
        let effectiveDisabled = disabled || !envEnabled || enabledOptions.isEmpty
        let current = uniqueOptions.first { $0.value == selection }
        let displayTitle = current?.title ?? placeholder
        let isPlaceholder = current == nil

        #if os(macOS)
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        let activeBorder = !effectiveDisabled && (hovering || isOpen)

        VStack(alignment: .leading, spacing: showsLabel ? 8 : 0) {
            if showsLabel {
                Text(label).font(Theme.font(12, weight: .medium))
            }
            Button {
                guard !effectiveDisabled else { return }
                initialHighlight = nil
                isOpen.toggle()
            } label: {
                HStack(spacing: 8) {
                    Text(displayTitle)
                        .font(Theme.font(compact ? 12 : 12.5))
                        .foregroundStyle(isPlaceholder ? Theme.muted : Theme.foreground)
                        .lineLimit(1)
                        .truncationMode(.tail)
                    Spacer(minLength: 6)
                    Image(systemName: "chevron.down")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.muted)
                        .rotationEffect(.degrees(isOpen ? 180 : 0))
                        .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: isOpen)
                }
                .padding(.horizontal, 12)
                .frame(height: compact ? 34 : 38)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Theme.card, in: shape)
                .overlay(
                    shape.strokeBorder(activeBorder ? Theme.borderStrong : Theme.border, lineWidth: 1)
                        .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: activeBorder)
                )
                .opacity(effectiveDisabled ? 0.5 : 1)
                .contentShape(shape)
            }
            .buttonStyle(TonePressStyle(.row))
            .disabled(effectiveDisabled)
            .focused($triggerFocused)
            .onHover { hovering = $0 }
            .onKeyPress(.downArrow) {
                guard !effectiveDisabled, !isOpen else { return .ignored }
                openWithTarget(steppedTarget(delta: 1, in: uniqueOptions, enabled: enabledOptions))
                return .handled
            }
            .onKeyPress(.upArrow) {
                guard !effectiveDisabled, !isOpen else { return .ignored }
                openWithTarget(steppedTarget(delta: -1, in: uniqueOptions, enabled: enabledOptions))
                return .handled
            }
            .onKeyPress(.home) {
                guard !effectiveDisabled, !isOpen else { return .ignored }
                openWithTarget(enabledOptions.first?.value)
                return .handled
            }
            .onKeyPress(.end) {
                guard !effectiveDisabled, !isOpen else { return .ignored }
                openWithTarget(enabledOptions.last?.value)
                return .handled
            }
            .onKeyPress(characters: .alphanumerics) { press in
                guard !effectiveDisabled, !isOpen, press.modifiers.isEmpty || press.modifiers == .shift else { return .ignored }
                guard let match = typeaheadTarget(press.characters, in: uniqueOptions) else { return .ignored }
                openWithTarget(match)
                return .handled
            }
            .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width in
                if width > 0, abs(width - triggerWidth) > 0.5 {
                    triggerWidth = width
                }
            }
            .accessibilityLabel(label)
            .accessibilityValue(displayTitle)
            .accessibilityIdentifier(identifier ?? label)
            .popover(isPresented: $isOpen, arrowEdge: .bottom) {
                ToneSelectPopover(
                    label: label,
                    options: uniqueOptions,
                    enabledOptions: enabledOptions,
                    selection: selection,
                    initialHighlight: initialHighlight,
                    minWidth: triggerWidth,
                    onChoose: { value in
                        guard !effectiveDisabled,
                              let picked = uniqueOptions.first(where: { $0.value == value && !$0.disabled }) else {
                            isOpen = false
                            return
                        }
                        if selection != picked.value {
                            selection = picked.value
                        }
                        isOpen = false
                        triggerFocused = true
                    },
                    onClose: {
                        isOpen = false
                        if !effectiveDisabled { triggerFocused = true }
                    }
                )
            }
            .onChange(of: effectiveDisabled) { _, nowDisabled in
                if nowDisabled && isOpen { isOpen = false }
            }
            .onChange(of: isOpen) { _, open in
                if !open {
                    initialHighlight = nil
                }
            }
        }
        #else
        VStack(alignment: .leading, spacing: showsLabel ? 6 : 0) {
            if showsLabel {
                Text(label).font(Theme.font(12, weight: .medium))
            }
            Menu {
                ForEach(uniqueOptions) { option in
                    Button {
                        guard !option.disabled else { return }
                        if selection != option.value {
                            selection = option.value
                        }
                    } label: {
                        // A second Text in a native menu item is its subtitle.
                        Text(option.title)
                        if let detail = option.detail, !detail.isEmpty { Text(detail) }
                        if option.value == selection { Image(systemName: "checkmark") }
                    }
                    .disabled(option.disabled)
                }
            } label: {
                HStack(spacing: 6) {
                    Text(displayTitle)
                        .font(Theme.font(compact ? 13 : 14))
                        .foregroundStyle(isPlaceholder ? Theme.muted : Theme.foreground)
                        .lineLimit(1)
                    Spacer(minLength: 4)
                    Image(systemName: "chevron.up.chevron.down")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(Theme.muted)
                }
                .padding(.horizontal, 10)
                .frame(minHeight: 44)
                .background(Theme.card, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous).strokeBorder(Theme.border))
                .opacity(effectiveDisabled ? 0.5 : 1)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(effectiveDisabled)
            .accessibilityLabel(label)
            .accessibilityValue(displayTitle)
            .accessibilityIdentifier(identifier ?? label)
        }
        #endif
    }

    #if os(macOS)
    private func openWithTarget(_ target: String?) {
        initialHighlight = target
        isOpen = true
    }

    private func steppedTarget(delta: Int, in options: [ToneSelectOption], enabled: [ToneSelectOption]) -> String? {
        guard !enabled.isEmpty else { return nil }
        guard let currentIndex = options.firstIndex(where: { $0.value == selection }) else {
            return delta > 0 ? enabled.first?.value : enabled.last?.value
        }
        var next = currentIndex + delta
        while options.indices.contains(next) && options[next].disabled {
            next += delta
        }
        if options.indices.contains(next) {
            return options[next].value
        }
        if !options[currentIndex].disabled {
            return options[currentIndex].value
        }
        return delta > 0 ? enabled.last?.value : enabled.first?.value
    }

    private func typeaheadTarget(_ characters: String, in options: [ToneSelectOption]) -> String? {
        let needle = characters.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !needle.isEmpty, !options.isEmpty else { return nil }
        let start = options.firstIndex { $0.value == selection } ?? -1
        for offset in 1...options.count {
            let candidate = options[(start + offset) % options.count]
            if !candidate.disabled && candidate.title.trimmingCharacters(in: .whitespaces).lowercased().hasPrefix(needle) {
                return candidate.value
            }
        }
        return nil
    }
    #endif
}

#if os(macOS)
private struct ToneSelectPopover: View {
    let label: String
    let options: [ToneSelectOption]
    let enabledOptions: [ToneSelectOption]
    let selection: String
    let initialHighlight: String?
    let minWidth: CGFloat
    let rowHeight: CGFloat
    let listHeight: CGFloat
    let popoverWidth: CGFloat
    let onChoose: (String) -> Void
    let onClose: () -> Void

    /// Non-nil during keyboard navigation; nil while pure pointer hover drives `glide` without re-rendering the list.
    @State private var keyboardHighlight: String?
    @State private var glide = ToneHoverGlideState()
    @State private var scrollNonce = 0
    @FocusState private var listFocused: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    init(
        label: String,
        options: [ToneSelectOption],
        enabledOptions: [ToneSelectOption],
        selection: String,
        initialHighlight: String?,
        minWidth: CGFloat,
        onChoose: @escaping (String) -> Void,
        onClose: @escaping () -> Void
    ) {
        self.label = label
        self.options = options
        self.enabledOptions = enabledOptions
        self.selection = selection
        self.initialHighlight = initialHighlight
        self.minWidth = minWidth
        self.onChoose = onChoose
        self.onClose = onClose
        let hasDetails = options.contains { $0.detail?.isEmpty == false }
        let rh: CGFloat = hasDetails ? 46 : 34
        let count = max(1, options.count)
        self.rowHeight = rh
        self.listHeight = min(280, CGFloat(count) * rh + CGFloat(max(0, count - 1)) * 2)
        self.popoverWidth = min(440, max(hasDetails ? 300 : 200, minWidth))
    }

    /// Navigation anchor for keyboard stepping (retains offscreen keyboard targets in lazy lists).
    private var navigationActiveValue: String? {
        if let keyboardHighlight, enabledOptions.contains(where: { $0.value == keyboardHighlight }) {
            return keyboardHighlight
        }
        if let hovered = glide.visibleActiveValue(as: String.self), enabledOptions.contains(where: { $0.value == hovered }) {
            return hovered
        }
        return nil
    }

    /// Directly committable value only while the highlighted row is mounted and visibly active.
    private var committableActiveValue: String? {
        if let keyboardHighlight {
            guard enabledOptions.contains(where: { $0.value == keyboardHighlight }),
                  glide.isVisiblyActive(id: keyboardHighlight) else { return nil }
            return keyboardHighlight
        }
        if let hovered = glide.visibleActiveValue(as: String.self), enabledOptions.contains(where: { $0.value == hovered }) {
            return hovered
        }
        return nil
    }

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 2) {
                    ForEach(options) { option in
                        rowView(option)
                            .id(option.value)
                    }
                }
                .padding(5)
                .toneGlideContainer(fill: Theme.wash, cornerRadius: ToneRadius.sm + 2, clearsOnExit: false, state: glide)
            }
            .scrollBounceBehavior(.basedOnSize)
            .frame(width: popoverWidth, height: listHeight + 10)
            .background(Theme.card)
            .focusable()
            .focusEffectDisabled()
            .focused($listFocused)
            .onAppear {
                let target = initialHighlight.flatMap { id in enabledOptions.first(where: { $0.value == id })?.value }
                    ?? enabledOptions.first(where: { $0.value == selection })?.value
                    ?? enabledOptions.first?.value
                glide.suppressHoverUntilPointerMoves()
                keyboardHighlight = target
                listFocused = true
                if let target {
                    proxy.scrollTo(target, anchor: .center)
                }
            }
            .onChange(of: options) { _, _ in
                if let active = keyboardHighlight, !enabledOptions.contains(where: { $0.value == active }) {
                    keyboardHighlight = enabledOptions.first(where: { $0.value == selection })?.value ?? enabledOptions.first?.value
                    if keyboardHighlight != nil { scrollNonce &+= 1 }
                }
                if let hovered = glide.activeValue(as: String.self), !enabledOptions.contains(where: { $0.value == hovered }) {
                    glide.clearImmediately()
                }
            }
            .onChange(of: scrollNonce) { _, _ in
                guard let id = keyboardHighlight else { return }
                withAnimation(reduceMotion ? nil : .easeOut(duration: 0.12)) {
                    proxy.scrollTo(id, anchor: nil)
                }
            }
            .onKeyPress(.downArrow) { move(1); return .handled }
            .onKeyPress(.upArrow) { move(-1); return .handled }
            .onKeyPress(.home) { jump(first: true); return .handled }
            .onKeyPress(.end) { jump(first: false); return .handled }
            .onKeyPress(.return) { commit(); return .handled }
            .onKeyPress(.space) { commit(); return .handled }
            .onKeyPress(.escape) { onClose(); return .handled }
            .onKeyPress(characters: .alphanumerics) { press in
                guard press.modifiers.isEmpty || press.modifiers == .shift else { return .ignored }
                return typeahead(press.characters)
            }
            .accessibilityElement(children: .contain)
            .accessibilityLabel(label)
        }
    }

    private func rowView(_ option: ToneSelectOption) -> some View {
        let isSelected = option.value == selection
        let controlled: Bool? = keyboardHighlight.map { $0 == option.value }
        return Button {
            guard !option.disabled else { return }
            onChoose(option.value)
        } label: {
            HStack(spacing: 10) {
                VStack(alignment: .leading, spacing: 1) {
                    Text(option.title)
                        .font(Theme.font(13, weight: isSelected ? .medium : .regular))
                        .foregroundStyle(isSelected ? Theme.foreground : Theme.foreground.opacity(0.9))
                        .lineLimit(1)
                        .truncationMode(.tail)
                    if let detail = option.detail, !detail.isEmpty {
                        Text(detail)
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.muted)
                            .lineLimit(1)
                    }
                }
                Spacer(minLength: 6)
                if isSelected {
                    Image(systemName: "checkmark")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.brand)
                }
            }
            .padding(.horizontal, 10)
            .frame(height: rowHeight)
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(TonePressStyle(.row))
        .disabled(option.disabled)
        .opacity(option.disabled ? 0.45 : 1)
        .toneGlideItem(id: option.value, isActive: controlled, suppressed: option.disabled, clearsOnLeave: false) { inside in
            if inside && !option.disabled && keyboardHighlight != nil {
                keyboardHighlight = nil
            }
        }
        .accessibilityLabel(option.title)
        .accessibilityValue(option.detail ?? "")
        .accessibilityAddTraits(isSelected ? .isSelected : [])
    }

    private func move(_ delta: Int) {
        guard !enabledOptions.isEmpty else { return }
        let current = navigationActiveValue
        let currentIndex = current.flatMap { id in enabledOptions.firstIndex(where: { $0.value == id }) } ?? (delta > 0 ? -1 : 0)
        let nextIndex = (currentIndex + delta + enabledOptions.count) % enabledOptions.count
        glide.suppressHoverUntilPointerMoves()
        keyboardHighlight = enabledOptions[nextIndex].value
        scrollNonce &+= 1
    }

    private func jump(first: Bool) {
        guard let target = first ? enabledOptions.first : enabledOptions.last else { return }
        glide.suppressHoverUntilPointerMoves()
        keyboardHighlight = target.value
        scrollNonce &+= 1
    }

    private func commit() {
        if let id = committableActiveValue, let option = enabledOptions.first(where: { $0.value == id }) {
            onChoose(option.value)
            return
        }
        if let target = keyboardHighlight, enabledOptions.contains(where: { $0.value == target }) {
            // Highlighted option scrolled out of view: scroll back and restore visible highlight first.
            glide.suppressHoverUntilPointerMoves()
            scrollNonce &+= 1
            return
        }
        if let fallback = enabledOptions.first(where: { $0.value == selection })?.value ?? enabledOptions.first?.value {
            glide.suppressHoverUntilPointerMoves()
            keyboardHighlight = fallback
            scrollNonce &+= 1
        }
    }

    private func typeahead(_ characters: String) -> KeyPress.Result {
        let needle = characters.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !needle.isEmpty, !enabledOptions.isEmpty else { return .ignored }
        let current = navigationActiveValue
        let start = current.flatMap { id in enabledOptions.firstIndex(where: { $0.value == id }) } ?? -1
        for offset in 1...enabledOptions.count {
            let candidate = enabledOptions[(start + offset) % enabledOptions.count]
            if candidate.title.trimmingCharacters(in: .whitespaces).lowercased().hasPrefix(needle) {
                glide.suppressHoverUntilPointerMoves()
                keyboardHighlight = candidate.value
                scrollNonce &+= 1
                return .handled
            }
        }
        return .ignored
    }
}
#endif
