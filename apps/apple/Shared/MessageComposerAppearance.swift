import SwiftUI
#if os(iOS)
import UIKit
import UniformTypeIdentifiers
#elseif os(macOS)
import AppKit
#endif

/// Keep SwiftUI's native field, undo stack, selection and marked text. Only consult
/// the active input before interpreting a draft change as a paste or command.
@MainActor final class ComposerInput {
    #if os(iOS)
    fileprivate weak var responder: UIResponder?
    fileprivate var cancelPendingFocusHandler: (() -> Void)?
    fileprivate var hasPendingFocusHandler: (() -> Bool)?
    var composing: Bool {
        guard let responder, responder.isFirstResponder else { return false }
        return (responder as? any UITextInput)?.markedTextRange != nil
    }

    var hasPendingFocus: Bool {
        hasPendingFocusHandler?() ?? false
    }

    /// Commits any active IME marked text before an explicit programmatic draft replacement.
    func finishComposing() {
        guard let responder, responder.isFirstResponder,
              let textInput = responder as? any UITextInput, textInput.markedTextRange != nil else { return }
        textInput.unmarkText()
    }

    /// Synchronously cancels any pending `0/140/340ms` focus retry before SwiftUI re-renders.
    func cancelPendingFocus() {
        cancelPendingFocusHandler?()
    }
    #else
    fileprivate weak var window: NSWindow?
    fileprivate weak var responder: NSTextView?
    fileprivate var verifyOwnership: (@MainActor () -> Bool)?

    var composing: Bool {
        guard let responder, let window, window.isKeyWindow, window.firstResponder === responder else { return false }
        guard verifyOwnership?() == true else {
            self.responder = nil
            self.window = nil
            self.verifyOwnership = nil
            return false
        }
        return responder.hasMarkedText()
    }

    func finishComposing() {
        guard let responder, let window, window.isKeyWindow, window.firstResponder === responder else { return }
        guard verifyOwnership?() == true else {
            self.responder = nil
            self.window = nil
            self.verifyOwnership = nil
            return
        }
        guard responder.hasMarkedText() else { return }
        responder.unmarkText()
    }
    #endif
}

struct ChatComposerField: View {
    let prompt: String
    @Binding var text: String
    let focus: FocusState<Bool>.Binding
    let input: ComposerInput
    var minHeight: CGFloat = 24

    var body: some View {
        TextField(prompt, text: $text, axis: .vertical)
            .textFieldStyle(.plain)
            .focused(focus)
            #if os(iOS)
            .font(Theme.font(14))
            // The vertical field scrolls its own text past line six. Keep room
            // for the idle dictation overlay without forcing two lines of text.
            .lineLimit(1...6)
            .frame(minHeight: minHeight, alignment: .leading)
            .padding(.horizontal, 14).padding(.vertical, 10)
            .layoutPriority(1)
            .onReceive(NotificationCenter.default.publisher(for: UITextView.textDidBeginEditingNotification)) { note in
                input.responder = note.object as? UITextView
            }
            .onReceive(NotificationCenter.default.publisher(for: UITextField.textDidBeginEditingNotification)) { note in
                input.responder = note.object as? UITextField
            }
            #else
            .font(Theme.font(14.5))
            .lineLimit(1...6)
            .frame(minHeight: minHeight, alignment: .topLeading)
            .background(MacComposerEditorBridge(focused: focus.wrappedValue, input: input))
            .padding(.horizontal, 17).padding(.top, 14).padding(.bottom, 10)
            #endif
    }
}

#if os(macOS)
private struct MacComposerEditorBridge: NSViewRepresentable {
    let focused: Bool
    let input: ComposerInput

    func makeCoordinator() -> Coordinator {
        Coordinator(input: input, focused: focused)
    }

    func makeNSView(context: Context) -> NSView {
        let view = NSView(frame: .zero)
        view.isHidden = true
        context.coordinator.attach(to: view)
        return view
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        context.coordinator.input = input
        context.coordinator.focused = focused
        context.coordinator.attach(to: nsView)
        if focused {
            context.coordinator.bindIfOwned()
            context.coordinator.scheduleRecheck()
        } else {
            context.coordinator.clearIfOwned()
        }
    }

    static func dismantleNSView(_ nsView: NSView, coordinator: Coordinator) {
        coordinator.dismantle()
    }

    @MainActor
    final class Coordinator: NSObject {
        weak var anchorView: NSView?
        weak var input: ComposerInput?
        weak var boundResponder: NSTextView?
        var focused: Bool
        private var recheckTask: Task<Void, Never>?

        init(input: ComposerInput, focused: Bool) {
            self.input = input
            self.focused = focused
            super.init()
            let center = NotificationCenter.default
            center.addObserver(
                self,
                selector: #selector(handleTextDidBeginEditing(_:)),
                name: NSText.didBeginEditingNotification,
                object: nil
            )
            center.addObserver(
                self,
                selector: #selector(handleTextDidEndEditing(_:)),
                name: NSText.didEndEditingNotification,
                object: nil
            )
        }

        func attach(to view: NSView) {
            anchorView = view
        }

        @objc private func handleTextDidBeginEditing(_ note: Notification) {
            guard let textView = note.object as? NSTextView,
                  let win = anchorView?.window, textView.window === win else { return }
            if focused {
                bindIfOwned(candidate: textView)
            } else if boundResponder === textView || input?.responder === textView {
                clearIfOwned()
            }
        }

        @objc private func handleTextDidEndEditing(_ note: Notification) {
            guard let textView = note.object as? NSTextView,
                  let win = anchorView?.window, textView.window === win else { return }
            if boundResponder === textView || input?.responder === textView {
                clearIfOwned()
            }
        }

        func scheduleRecheck() {
            recheckTask?.cancel()
            recheckTask = Task { @MainActor [weak self] in
                await Task.yield()
                guard !Task.isCancelled, let self else { return }
                if self.focused {
                    self.bindIfOwned()
                } else {
                    self.clearIfOwned()
                }
            }
        }

        func bindIfOwned(candidate: NSTextView? = nil) {
            guard focused,
                  let anchorView,
                  let win = anchorView.window,
                  let container = anchorView.superview,
                  let tv = candidate ?? (win.firstResponder as? NSTextView),
                  tv.window === win,
                  win.firstResponder === tv,
                  ownsEditor(tv, anchorView: anchorView, container: container) else {
                clearIfOwned()
                return
            }
            boundResponder = tv
            input?.window = win
            input?.responder = tv
            input?.verifyOwnership = { [weak self, weak tv] in
                guard let self, let tv,
                      self.focused,
                      let anchorView = self.anchorView,
                      let win = anchorView.window,
                      let container = anchorView.superview,
                      win.isKeyWindow,
                      tv.window === win,
                      win.firstResponder === tv else { return false }
                return self.ownsEditor(tv, anchorView: anchorView, container: container)
            }
        }

        private func ownsEditor(_ tv: NSTextView, anchorView: NSView, container: NSView) -> Bool {
            let delegateView = tv.delegate as? NSView
            let editorView: NSView = delegateView ?? tv.enclosingScrollView ?? tv
            let anchorRect = anchorView.convert(anchorView.bounds, to: nil)
            let editorRect = editorView.convert(editorView.bounds, to: nil)
            if !anchorRect.isEmpty && !editorRect.isEmpty {
                return anchorRect.insetBy(dx: -4, dy: -4).intersects(editorRect)
            }
            return tv.isDescendant(of: container) || delegateView?.isDescendant(of: container) == true
        }

        func clearIfOwned() {
            recheckTask?.cancel()
            recheckTask = nil
            guard let input else {
                boundResponder = nil
                return
            }
            if let bound = boundResponder {
                if input.responder === bound {
                    input.responder = nil
                    input.window = nil
                    input.verifyOwnership = nil
                }
            } else if input.window === anchorView?.window {
                input.responder = nil
                input.window = nil
                input.verifyOwnership = nil
            }
            boundResponder = nil
        }

        func dismantle() {
            recheckTask?.cancel()
            recheckTask = nil
            NotificationCenter.default.removeObserver(self)
            clearIfOwned()
            anchorView = nil
        }
    }
}
#endif

#if os(iOS)
/// Native multiline UIKit composer field for NexAgent on iOS/iPadOS.
/// Intercepts real clipboard pastes synchronously in `paste(_:)` / `pasteAndMatchStyle(_:)` instead of
/// diffing draft strings or observing `UIPasteboard`, preserving IME marked text, native undo/redo,
/// cursor/selection, focus, dynamic line-range height, soft-keyboard newlines, and hardware-keyboard Return.
struct IOSComposerTextView: UIViewRepresentable {
    let prompt: String
    @Binding var text: String
    @Binding var isFocused: Bool
    let input: ComposerInput
    var fontSize: CGFloat = 14
    var lineLimitRange: ClosedRange<Int> = 1...6
    var minimumHeight: CGFloat = 24
    var disabled: Bool = false
    var onSubmit: (() -> Void)? = nil
    var onTab: (() -> Bool)? = nil
    var onEscape: (() -> Bool)? = nil
    var onPasteLongText: ((String) -> Bool)? = nil
    var onPasteImage: ((Data, String) -> Void)? = nil
    var onPasteFiles: (([NSItemProvider]) -> Void)? = nil

    private struct LayoutMetrics {
        let font: UIFont
        let minHeight: CGFloat
        let maxHeight: CGFloat
        let insets: UIEdgeInsets
    }

    private var metrics: LayoutMetrics {
        let font = AppFonts.platformFont(fontSize)
        let lineHeight = ceil(font.lineHeight)
        let lower = max(1, lineLimitRange.lowerBound)
        let upper = max(lower, lineLimitRange.upperBound)
        let extra = lower == 1 ? max(0, minimumHeight - lineHeight) : 0
        let top = floor(extra / 2)
        let bottom = ceil(extra / 2)
        let insets = UIEdgeInsets(top: top, left: 0, bottom: bottom, right: 0)
        let minH = max(minimumHeight, ceil(lineHeight * CGFloat(lower) + top + bottom))
        let maxH = max(minH, ceil(lineHeight * CGFloat(upper) + top + bottom))
        return LayoutMetrics(font: font, minHeight: minH, maxHeight: maxH, insets: insets)
    }

    func makeCoordinator() -> Coordinator {
        Coordinator(parent: self)
    }

    func makeUIView(context: Context) -> ComposerUITextView {
        let m = metrics
        let editable = !disabled && context.environment.isEnabled
        let view = ComposerUITextView()
        view.backgroundColor = .clear
        view.allowsEditingTextAttributes = false
        view.isScrollEnabled = false
        view.clipsToBounds = true
        view.alwaysBounceVertical = false
        view.showsHorizontalScrollIndicator = false
        view.textContainer.lineFragmentPadding = 0
        view.textContainer.widthTracksTextView = true
        view.textContainerInset = m.insets
        view.font = m.font
        view.textColor = UIColor(Theme.nexAgentInk)
        view.tintColor = UIColor(Theme.nexAgentAccent)
        view.returnKeyType = .default
        view.keyboardDismissMode = .none
        view.contentInsetAdjustmentBehavior = .never
        view.isEditable = editable
        view.isUserInteractionEnabled = editable
        view.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        view.setContentHuggingPriority(.defaultLow, for: .horizontal)
        view.minLayoutHeight = m.minHeight
        view.maxLayoutHeight = m.maxHeight
        view.onSubmit = onSubmit
        view.onTab = onTab
        view.onEscape = onEscape
        view.onPasteLongText = onPasteLongText
        view.onPasteImage = onPasteImage
        view.onPasteFiles = onPasteFiles
        view.delegate = context.coordinator
        view.text = text
        view.setPlaceholder(prompt, font: m.font)
        view.accessibilityLabel = prompt
        view.updatePlaceholderVisibility()

        let coordinator = context.coordinator
        coordinator.lastSyncedText = text
        coordinator.lastObservedParentFocus = isFocused
        input.cancelPendingFocusHandler = { [weak coordinator] in
            coordinator?.cancelPendingFocus()
        }
        input.hasPendingFocusHandler = { [weak coordinator] in
            coordinator?.pendingFocus ?? false
        }
        view.onWindowReady = { [weak coordinator, weak view] in
            guard let coordinator, let view, coordinator.pendingFocus else { return }
            coordinator.requestFocus(on: view)
        }
        if isFocused && editable {
            coordinator.requestFocus(on: view)
        }
        return view
    }

    func updateUIView(_ view: ComposerUITextView, context: Context) {
        let coordinator = context.coordinator
        coordinator.isUpdatingUIView = true
        defer { coordinator.isUpdatingUIView = false }

        coordinator.parent = self
        input.cancelPendingFocusHandler = { [weak coordinator] in
            coordinator?.cancelPendingFocus()
        }
        input.hasPendingFocusHandler = { [weak coordinator] in
            coordinator?.pendingFocus ?? false
        }
        let m = metrics
        let editable = !disabled && context.environment.isEnabled

        if view.font?.pointSize != m.font.pointSize {
            view.font = m.font
            view.invalidateHeightCache()
        }
        if view.textContainerInset != m.insets {
            view.textContainerInset = m.insets
            view.invalidateHeightCache()
            view.setNeedsLayout()
        }
        if view.minLayoutHeight != m.minHeight || view.maxLayoutHeight != m.maxHeight {
            view.minLayoutHeight = m.minHeight
            view.maxLayoutHeight = m.maxHeight
            view.invalidateHeightCache()
            view.syncScrollAndIntrinsicHeight()
        }
        view.setPlaceholder(prompt, font: m.font)
        if view.accessibilityLabel != prompt {
            view.accessibilityLabel = prompt
        }
        if view.isEditable != editable {
            view.isEditable = editable
        }
        if view.isUserInteractionEnabled != editable {
            view.isUserInteractionEnabled = editable
        }

        view.onSubmit = onSubmit
        view.onTab = onTab
        view.onEscape = onEscape
        view.onPasteLongText = onPasteLongText
        view.onPasteImage = onPasteImage
        view.onPasteFiles = onPasteFiles

        // Apply only external SwiftUI mutations (restore, clear, dictation, skill insert, card expand).
        // Skip echoes of user edits so cursor, undo stack, and IME marked text stay untouched.
        if (text != coordinator.lastSyncedText || (text.isEmpty && !(view.text ?? "").isEmpty)),
           view.markedTextRange == nil || text.isEmpty {
            coordinator.isSyncingFromSwiftUI = true
            if view.markedTextRange != nil {
                view.unmarkText()
            }
            view.text = text
            let end = text.utf16.count
            view.selectedRange = NSRange(location: end, length: 0)
            coordinator.isSyncingFromSwiftUI = false
            coordinator.lastSyncedText = text
            view.updatePlaceholderVisibility()
            view.invalidateHeightCache()
            view.syncScrollAndIntrinsicHeight()
            if view.isScrollEnabled {
                let target = NSRange(location: end, length: 0)
                Task { @MainActor [weak view] in
                    guard let view, view.isScrollEnabled else { return }
                    view.scrollRangeToVisible(target)
                }
            }
        }

        if editable {
            if isFocused != coordinator.lastObservedParentFocus {
                coordinator.lastObservedParentFocus = isFocused
                if isFocused {
                    coordinator.requestFocus(on: view)
                } else {
                    coordinator.requestBlur(on: view)
                }
            } else if isFocused, coordinator.pendingFocus, !view.isFirstResponder,
                      coordinator.focusTask == nil, view.window != nil {
                coordinator.requestFocus(on: view)
            }
        } else {
            coordinator.cancelPendingFocus()
            coordinator.lastObservedParentFocus = false
            if view.isFirstResponder {
                coordinator.requestBlur(on: view)
            }
        }
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: ComposerUITextView, context: Context) -> CGSize? {
        let m = metrics
        if let proposed = proposal.width, proposed == 0 {
            return CGSize(width: 0, height: m.minHeight)
        }
        let width: CGFloat
        if let proposed = proposal.width, proposed.isFinite, proposed > 0 {
            width = proposed
        } else if uiView.bounds.width > 0 {
            width = uiView.bounds.width
        } else {
            return nil
        }
        let result = uiView.fittingHeight(forWidth: width, minHeight: m.minHeight, maxHeight: m.maxHeight)
        return CGSize(width: width, height: result.height)
    }

    static func dismantleUIView(_ uiView: ComposerUITextView, coordinator: Coordinator) {
        coordinator.dismantle(uiView: uiView)
    }

    @MainActor
    final class Coordinator: NSObject, UITextViewDelegate {
        var parent: IOSComposerTextView
        var lastSyncedText = ""
        var lastObservedParentFocus = false
        var isUpdatingUIView = false
        var isSyncingFromSwiftUI = false
        var pendingFocus = false
        var isDismantled = false
        var focusTask: Task<Void, Never>?
        private var focusGeneration = 0

        init(parent: IOSComposerTextView) {
            self.parent = parent
        }

        func cancelPendingFocus() {
            pendingFocus = false
            focusGeneration &+= 1
            focusTask?.cancel()
            focusTask = nil
        }

        func requestFocus(on textView: ComposerUITextView) {
            guard !isDismantled else { return }
            pendingFocus = true
            focusGeneration &+= 1
            let generation = focusGeneration
            focusTask?.cancel()
            focusTask = Task { @MainActor [weak self, weak textView] in
                defer {
                    if let self, self.focusGeneration == generation {
                        self.focusTask = nil
                    }
                }
                // Retry briefly when returning from a dismissing sheet before giving up cleanly.
                for delayMs in [0, 140, 340] {
                    if delayMs == 0 {
                        await Task.yield()
                    } else {
                        do { try await Task.sleep(for: .milliseconds(delayMs)) } catch { return }
                    }
                    guard let self, let textView, !self.isDismantled,
                          !Task.isCancelled, self.focusGeneration == generation else { return }
                    guard self.pendingFocus, textView.isEditable, textView.isUserInteractionEnabled else {
                        self.pendingFocus = false
                        return
                    }
                    if textView.isFirstResponder {
                        self.pendingFocus = false
                        return
                    }
                    // Keep `pendingFocus` set so `didMoveToWindow` retries once mounted.
                    guard textView.window != nil else { return }
                    if textView.becomeFirstResponder() {
                        self.pendingFocus = false
                        return
                    }
                }
                guard let self, !self.isDismantled, !Task.isCancelled,
                      self.focusGeneration == generation, self.pendingFocus else { return }
                self.pendingFocus = false
                if textView?.isFirstResponder != true {
                    self.lastObservedParentFocus = false
                    if self.parent.isFocused {
                        self.parent.isFocused = false
                    }
                }
            }
        }

        func requestBlur(on textView: ComposerUITextView) {
            cancelPendingFocus()
            guard textView.isFirstResponder else { return }
            Task { @MainActor [weak self, weak textView] in
                guard let self, let textView, !self.isDismantled,
                      !self.lastObservedParentFocus, textView.isFirstResponder else { return }
                textView.resignFirstResponder()
            }
        }

        func dismantle(uiView: ComposerUITextView) {
            isDismantled = true
            cancelPendingFocus()
            uiView.onWindowReady = nil
            uiView.onSubmit = nil
            uiView.onTab = nil
            uiView.onEscape = nil
            uiView.onPasteLongText = nil
            uiView.onPasteImage = nil
            uiView.onPasteFiles = nil
            if parent.input.responder === uiView {
                parent.input.responder = nil
            }
        }

        func textViewDidBeginEditing(_ textView: UITextView) {
            parent.input.responder = textView
            cancelPendingFocus()
            syncParentFocus(true, for: textView)
        }

        func textViewDidEndEditing(_ textView: UITextView) {
            if parent.input.responder === textView {
                parent.input.responder = nil
            }
            guard !pendingFocus else { return }
            syncParentFocus(false, for: textView)
        }

        private func syncParentFocus(_ active: Bool, for textView: UITextView) {
            if isUpdatingUIView {
                lastObservedParentFocus = parent.isFocused
                guard parent.isFocused != active else { return }
                Task { @MainActor [weak self, weak textView] in
                    guard let self, let textView, !self.isDismantled,
                          textView.isFirstResponder == active,
                          active || !self.pendingFocus else { return }
                    self.lastObservedParentFocus = active
                    self.parent.isFocused = active
                }
            } else {
                lastObservedParentFocus = active
                if parent.isFocused != active {
                    parent.isFocused = active
                }
            }
        }

        func textViewDidChange(_ textView: UITextView) {
            guard !isSyncingFromSwiftUI, let composer = textView as? ComposerUITextView else { return }
            if composer.isFirstResponder {
                parent.input.responder = composer
            }
            composer.updatePlaceholderVisibility()
            composer.invalidateHeightCache()
            composer.syncScrollAndIntrinsicHeight()
            let current = composer.text ?? ""
            lastSyncedText = current
            if isUpdatingUIView {
                Task { @MainActor [weak self] in
                    guard let self, !self.isDismantled, self.lastSyncedText == current else { return }
                    self.parent.text = current
                }
            } else {
                parent.text = current
            }
        }
    }
}

/// `UITextView` subclass that intercepts real paste actions synchronously and caches measured heights.
final class ComposerUITextView: UITextView {
    /// Clipboard read exclusively inside user-initiated `paste` / `pasteAndMatchStyle` (or `canPerformAction` metadata).
    var pasteboard: UIPasteboard = .general
    var minLayoutHeight: CGFloat = 24
    var maxLayoutHeight: CGFloat = 109
    var onWindowReady: (() -> Void)?
    var onSubmit: (() -> Void)?
    var onTab: (() -> Bool)?
    var onEscape: (() -> Bool)?
    var onPasteLongText: ((String) -> Bool)?
    var onPasteImage: ((Data, String) -> Void)?
    var onPasteFiles: (([NSItemProvider]) -> Void)?

    private let placeholderLabel = UILabel()
    private var cachedHeight: (width: CGFloat, min: CGFloat, max: CGFloat, height: CGFloat, scrollable: Bool)?
    private var lastMeasuredHeight: CGFloat = -1
    private var lastLayoutWidth: CGFloat = -1
    private var imeEndedAt: TimeInterval = -.infinity
    private var isHandlingPaste = false

    override init(frame: CGRect, textContainer: NSTextContainer?) {
        super.init(frame: frame, textContainer: textContainer)
        configurePlaceholder()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not supported")
    }

    private func configurePlaceholder() {
        placeholderLabel.textColor = .placeholderText
        placeholderLabel.numberOfLines = 1
        placeholderLabel.lineBreakMode = .byTruncatingTail
        placeholderLabel.isUserInteractionEnabled = false
        placeholderLabel.isAccessibilityElement = false
        addSubview(placeholderLabel)
    }

    func setPlaceholder(_ value: String, font: UIFont) {
        var changed = false
        if placeholderLabel.text != value {
            placeholderLabel.text = value
            changed = true
        }
        if placeholderLabel.font.pointSize != font.pointSize {
            placeholderLabel.font = font
            changed = true
        }
        if changed { setNeedsLayout() }
    }

    func updatePlaceholderVisibility() {
        let hidden = !(text ?? "").isEmpty || markedTextRange != nil
        if placeholderLabel.isHidden != hidden {
            placeholderLabel.isHidden = hidden
        }
    }

    func invalidateHeightCache() {
        cachedHeight = nil
    }

    func fittingHeight(forWidth width: CGFloat, minHeight: CGFloat, maxHeight: CGFloat) -> (height: CGFloat, scrollable: Bool) {
        if let cached = cachedHeight,
           abs(cached.width - width) < 0.25,
           abs(cached.min - minHeight) < 0.25,
           abs(cached.max - maxHeight) < 0.25 {
            return (cached.height, cached.scrollable)
        }
        let measured = sizeThatFits(CGSize(width: width, height: .greatestFiniteMagnitude)).height
        let raw = ceil(measured.isFinite ? measured : minHeight)
        let clamped = min(max(raw, minHeight), max(minHeight, maxHeight))
        let scrollable = raw > max(minHeight, maxHeight) + 0.5
        cachedHeight = (width, minHeight, maxHeight, clamped, scrollable)
        return (clamped, scrollable)
    }

    func syncScrollAndIntrinsicHeight() {
        guard bounds.width > 0 else { return }
        let result = fittingHeight(forWidth: bounds.width, minHeight: minLayoutHeight, maxHeight: maxLayoutHeight)
        if isScrollEnabled != result.scrollable {
            isScrollEnabled = result.scrollable
            if result.scrollable {
                let range = selectedRange
                Task { @MainActor [weak self] in
                    guard let self, self.isScrollEnabled else { return }
                    self.scrollRangeToVisible(range)
                }
            } else if contentOffset != .zero {
                setContentOffset(.zero, animated: false)
            }
        }
        if abs(lastMeasuredHeight - result.height) > 0.5 {
            lastMeasuredHeight = result.height
            invalidateIntrinsicContentSize()
        }
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil {
            onWindowReady?()
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let lineHeight = ceil((font ?? placeholderLabel.font).lineHeight)
        let nextFrame = CGRect(
            x: textContainerInset.left + textContainer.lineFragmentPadding,
            y: textContainerInset.top,
            width: max(0, bounds.width - textContainerInset.left - textContainerInset.right - textContainer.lineFragmentPadding * 2),
            height: lineHeight
        )
        if placeholderLabel.frame != nextFrame {
            placeholderLabel.frame = nextFrame
        }
        if bounds.width > 0, abs(lastLayoutWidth - bounds.width) > 0.25 {
            lastLayoutWidth = bounds.width
            syncScrollAndIntrinsicHeight()
        }
    }

    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
        if action == #selector(UIResponderStandardEditActions.paste(_:)),
           isEditable,
           (onPasteImage != nil && pasteboard.hasImages)
               || (onPasteFiles != nil && Self.hasMediaOrFile(in: pasteboard)) {
            return true
        }
        return super.canPerformAction(action, withSender: sender)
    }

    override func paste(_ sender: Any?) {
        guard !isHandlingPaste else { super.paste(sender); return }
        isHandlingPaste = true
        defer { isHandlingPaste = false }
        if handlePaste(allowImage: true) { return }
        super.paste(sender)
    }

    override func pasteAndMatchStyle(_ sender: Any?) {
        guard !isHandlingPaste else { super.pasteAndMatchStyle(sender); return }
        isHandlingPaste = true
        defer { isHandlingPaste = false }
        if handlePaste(allowImage: false) { return }
        super.pasteAndMatchStyle(sender)
    }

    private func handlePaste(allowImage: Bool) -> Bool {
        guard isEditable else { return false }
        let board = pasteboard
        if let onPasteFiles {
            let fileURLProviders = board.itemProviders.filter {
                $0.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier)
            }
            if !fileURLProviders.isEmpty {
                onPasteFiles(fileURLProviders)
                return true
            }
        }
        if allowImage, let onPasteImage, board.hasImages, !board.hasStrings {
            if let jpeg = board.data(forPasteboardType: UTType.jpeg.identifier), !jpeg.isEmpty {
                onPasteImage(jpeg, "粘贴的图片.jpg")
                return true
            }
            if let png = board.data(forPasteboardType: UTType.png.identifier), !png.isEmpty {
                onPasteImage(png, "粘贴的图片.png")
                return true
            }
            if let data = board.image?.pngData(), !data.isEmpty {
                onPasteImage(data, "粘贴的图片.png")
                return true
            }
            return false
        }
        if let onPasteFiles, !board.hasStrings {
            let fileProviders = Self.nonStringFileProviders(in: board)
            if !fileProviders.isEmpty {
                onPasteFiles(fileProviders)
                return true
            }
        }
        guard let onPasteLongText else { return false }
        guard !Self.hasMediaOrFile(in: board) else { return false }
        // Only intercept a single plain-text paste; short pastes and multi-item clipboards keep UIKit behavior.
        guard board.hasStrings, board.numberOfItems == 1, let text = board.string else {
            return false
        }
        guard PastedTextCard.shouldConvert(text) else {
            return false
        }
        return onPasteLongText(text)
    }

    private static func isNonTextFileType(_ type: UTType) -> Bool {
        if type.conforms(to: .plainText)
            || type.conforms(to: .utf8PlainText)
            || type.conforms(to: .rtf)
            || type.conforms(to: .rtfd)
            || type.conforms(to: .html)
            || type.conforms(to: .url)
            || type.conforms(to: .text) {
            return false
        }
        return type.conforms(to: .movie)
            || type.conforms(to: .video)
            || type.conforms(to: .pdf)
            || type.conforms(to: .archive)
            || type.conforms(to: .image)
            || (type.conforms(to: .data) && type != .data && type != .item && type != .content)
    }

    private static func nonStringFileProviders(in board: UIPasteboard) -> [NSItemProvider] {
        board.itemProviders.filter { provider in
            provider.registeredTypeIdentifiers.contains { identifier in
                guard let type = UTType(identifier) else { return false }
                return isNonTextFileType(type)
            }
        }
    }

    private static func hasMediaOrFile(in board: UIPasteboard) -> Bool {
        if board.hasImages { return true }
        for provider in board.itemProviders {
            for identifier in provider.registeredTypeIdentifiers {
                guard let type = UTType(identifier) else { continue }
                if type.conforms(to: .image)
                    || type.conforms(to: .movie)
                    || type.conforms(to: .video)
                    || type.conforms(to: .fileURL)
                    || type.conforms(to: .pdf)
                    || type.conforms(to: .archive)
                    || (!board.hasStrings && isNonTextFileType(type)) {
                    return true
                }
            }
        }
        return false
    }

    override func setMarkedText(_ markedText: String?, selectedRange: NSRange) {
        invalidateHeightCache()
        super.setMarkedText(markedText, selectedRange: selectedRange)
        updatePlaceholderVisibility()
    }

    override func insertText(_ text: String) {
        let wasMarked = markedTextRange != nil
        invalidateHeightCache()
        super.insertText(text)
        if wasMarked && markedTextRange == nil {
            imeEndedAt = ProcessInfo.processInfo.systemUptime
        }
        updatePlaceholderVisibility()
    }

    override func unmarkText() {
        let wasMarked = markedTextRange != nil
        invalidateHeightCache()
        super.unmarkText()
        if wasMarked {
            imeEndedAt = ProcessInfo.processInfo.systemUptime
        }
        updatePlaceholderVisibility()
    }

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        // Soft-keyboard Return never invokes `pressesBegan` and keeps inserting newlines.
        // Forward Return/Tab/Escape to UIKit during active IME composition or system dictation; otherwise plain Return
        // submits once the 150ms post-IME confirmation window passes, plain Tab adopts an inline suggestion when the
        // draft is empty, and plain Escape dismisses the suggestion when empty.
        guard isEditable, (onSubmit != nil || onTab != nil || onEscape != nil), markedTextRange == nil,
              textInputMode?.primaryLanguage != "dictation" else {
            super.pressesBegan(presses, with: event)
            return
        }
        let canAct = ProcessInfo.processInfo.systemUptime - imeEndedAt >= 0.15
        var unhandled = Set<UIPress>()
        var submitted = false
        var tabbed = false
        var escaped = false
        for press in presses {
            if let key = press.key,
               key.modifierFlags.intersection([.shift, .control, .alternate, .command]).isEmpty {
                if onSubmit != nil,
                   (key.keyCode == .keyboardReturnOrEnter || key.keyCode == .keypadEnter) {
                    if canAct, !submitted {
                        submitted = true
                        onSubmit?()
                    }
                    continue
                }
                if let onTab,
                   key.keyCode == .keyboardTab,
                   (text ?? "").isEmpty {
                    if canAct, !tabbed, onTab() {
                        tabbed = true
                        continue
                    }
                }
                if let onEscape,
                   key.keyCode == .keyboardEscape,
                   (text ?? "").isEmpty {
                    if canAct, !escaped, onEscape() {
                        escaped = true
                        continue
                    }
                }
            }
            unhandled.insert(press)
        }
        if !unhandled.isEmpty {
            super.pressesBegan(unhandled, with: event)
        }
    }
}

@MainActor
private enum IOSFirstResponderProbe {
    weak static var current: UIResponder?
}

private extension UIResponder {
    @objc func nexCaptureFirstResponder() {
        IOSFirstResponderProbe.current = self
    }
}

/// Probes the active UIKit first responder and returns it only when it is an editable keyboard text input,
/// avoiding disruption of read-only text selection or edit menus when no keyboard is open.
@MainActor
private func probeActiveIOSKeyboardResponder() -> UIResponder? {
    IOSFirstResponderProbe.current = nil
    UIApplication.shared.sendAction(#selector(UIResponder.nexCaptureFirstResponder), to: nil, from: nil, for: nil)
    let responder = IOSFirstResponderProbe.current
    IOSFirstResponderProbe.current = nil
    guard let responder else { return nil }
    if let textView = responder as? UITextView {
        return textView.isEditable ? textView : nil
    }
    if responder is UITextField {
        return responder
    }
    return (responder is (any UITextInput) || responder is (any UIKeyInput)) ? responder : nil
}
#endif

/// Lightweight non-`@Observable` bridge so transcript gestures can dismiss only the owning panel/window's
/// composer focus on iOS without lifting focus `@State` into the parent view and triggering full redraws.
@MainActor
final class IOSKeyboardDismissBridge {
    #if os(iOS)
    private var owner: ObjectIdentifier?
    private weak var composerInput: ComposerInput?
    private weak var scopeAnchorView: UIView?
    private var onDismissFocus: (() -> Void)?
    private var suppressUntilUptime: TimeInterval = -.infinity
    var overlayOpen = false

    func register(owner: AnyObject, input: ComposerInput? = nil, handler: @escaping () -> Void) {
        self.owner = ObjectIdentifier(owner)
        self.composerInput = input ?? (owner as? ComposerInput)
        onDismissFocus = handler
    }

    func unregister(owner: AnyObject) {
        guard self.owner == ObjectIdentifier(owner) else { return }
        self.owner = nil
        self.composerInput = nil
        onDismissFocus = nil
        overlayOpen = false
    }

    fileprivate func bindScopeView(_ view: UIView) {
        scopeAnchorView = view
    }

    fileprivate func unbindScopeView(_ view: UIView) {
        if scopeAnchorView === view {
            scopeAnchorView = nil
        }
    }

    /// Prevents a simultaneous background tap gesture from undoing a button inside the scroll area
    /// that intentionally focuses the composer in the same touch cycle.
    func suppressBriefly(_ duration: TimeInterval = 0.12) {
        suppressUntilUptime = ProcessInfo.processInfo.systemUptime + duration
    }

    var canDismiss: Bool {
        !overlayOpen && ProcessInfo.processInfo.systemUptime >= suppressUntilUptime
    }

    func hasOwnedActiveKeyboard(in expectedWindow: UIWindow? = nil) -> Bool {
        ownedActiveResponder(in: expectedWindow) != nil || composerInput?.hasPendingFocus == true
    }

    private func ownedActiveResponder(in expectedWindow: UIWindow? = nil) -> UIResponder? {
        guard let responder = probeActiveIOSKeyboardResponder() else { return nil }
        let targetWindow = expectedWindow ?? scopeAnchorView?.window ?? (composerInput?.responder as? UIView)?.window
        if let responderView = responder as? UIView {
            if let targetWindow, responderView.window !== targetWindow {
                return nil
            }
            if let inputResponder = composerInput?.responder, responder === inputResponder {
                return responder
            }
            if let anchor = scopeAnchorView, let anchorWindow = anchor.window, responderView.window === anchorWindow {
                if responderView.isDescendant(of: anchor) {
                    return responder
                }
                let responderFrame = responderView.convert(responderView.bounds, to: anchorWindow)
                let anchorFrame = anchor.convert(anchor.bounds, to: anchorWindow).insetBy(dx: -6, dy: -6)
                return anchorFrame.intersects(responderFrame) ? responder : nil
            }
            return nil
        }
        if let inputResponder = composerInput?.responder {
            return responder === inputResponder ? responder : nil
        }
        return nil
    }

    func dismiss(in expectedWindow: UIWindow? = nil, force: Bool = false, beforeResign: (() -> Void)? = nil) {
        guard force || canDismiss else { return }
        let owned = ownedActiveResponder(in: expectedWindow)
        let pending = composerInput?.hasPendingFocus == true
        guard force || owned != nil || pending else { return }
        onDismissFocus?()
        beforeResign?()
        if let owned {
            UIApplication.shared.sendAction(#selector(UIResponder.resignFirstResponder), to: owned, from: nil, for: nil)
        }
    }
    #endif
}

#if os(iOS)
/// Zero-interaction UIKit anchor placed behind a panel's composer so `IOSKeyboardDismissBridge`
/// can verify that the active keyboard responder belongs to this exact panel and `UIWindow`.
private struct IOSKeyboardScopeAnchor: UIViewRepresentable {
    let bridge: IOSKeyboardDismissBridge

    func makeUIView(context: Context) -> AnchorView {
        let view = AnchorView()
        view.bridge = bridge
        bridge.bindScopeView(view)
        return view
    }

    func updateUIView(_ view: AnchorView, context: Context) {
        view.bridge = bridge
        bridge.bindScopeView(view)
    }

    static func dismantleUIView(_ view: AnchorView, coordinator: ()) {
        view.bridge?.unbindScopeView(view)
        view.bridge = nil
    }

    final class AnchorView: UIView {
        weak var bridge: IOSKeyboardDismissBridge?

        override init(frame: CGRect) {
            super.init(frame: frame)
            backgroundColor = .clear
            isOpaque = false
            isUserInteractionEnabled = false
            isAccessibilityElement = false
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) {
            fatalError("init(coder:) is not supported")
        }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            if window != nil {
                bridge?.bindScopeView(self)
            }
        }
    }
}

/// Non-blocking UIKit tap + downward-pan gesture probe attached to the enclosing host view so
/// blank taps and downward drags (`dy > 12pt && dy > |dx|`) dismiss only the owning panel/window's
/// keyboard without intercepting buttons, Markdown links, text selection, or pull-to-refresh.
private struct IOSKeyboardDismissProbe: UIViewRepresentable {
    let bridge: IOSKeyboardDismissBridge
    let enabled: Bool
    var trailingExclusion: CGFloat = 0
    let onDismiss: @MainActor (UIWindow?) -> Void

    func makeUIView(context: Context) -> ProbeView {
        ProbeView()
    }

    func updateUIView(_ view: ProbeView, context: Context) {
        view.bridge = bridge
        view.dismissEnabled = enabled && context.environment.isEnabled
        view.trailingExclusion = trailingExclusion
        view.onDismiss = onDismiss
        view.attachIfNeeded()
    }

    static func dismantleUIView(_ view: ProbeView, coordinator: ()) {
        view.detach()
        view.bridge = nil
        view.onDismiss = nil
    }

    final class ProbeView: UIView, UIGestureRecognizerDelegate {
        weak var bridge: IOSKeyboardDismissBridge?
        var dismissEnabled = true
        var trailingExclusion: CGFloat = 0
        var onDismiss: (@MainActor (UIWindow?) -> Void)?

        private weak var attachedHost: UIView?
        private lazy var tapRecognizer: UITapGestureRecognizer = {
            let recognizer = UITapGestureRecognizer(target: self, action: #selector(handleTap(_:)))
            recognizer.numberOfTapsRequired = 1
            recognizer.numberOfTouchesRequired = 1
            recognizer.cancelsTouchesInView = false
            recognizer.delaysTouchesBegan = false
            recognizer.delaysTouchesEnded = false
            recognizer.delegate = self
            return recognizer
        }()
        private lazy var panRecognizer: UIPanGestureRecognizer = {
            let recognizer = UIPanGestureRecognizer(target: self, action: #selector(handlePan(_:)))
            recognizer.cancelsTouchesInView = false
            recognizer.delaysTouchesBegan = false
            recognizer.delaysTouchesEnded = false
            recognizer.delegate = self
            return recognizer
        }()
        private var dismissedCurrentPan = false
        private var lockedHorizontal = false
        private var panTouchDownUptime: TimeInterval = 0
        private var panMoved = false

        override init(frame: CGRect) {
            super.init(frame: frame)
            backgroundColor = .clear
            isOpaque = false
            isUserInteractionEnabled = false
            isAccessibilityElement = false
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) {
            fatalError("init(coder:) is not supported")
        }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            if window == nil {
                detach()
            } else {
                attachIfNeeded()
            }
        }

        override func didMoveToSuperview() {
            super.didMoveToSuperview()
            if superview == nil {
                detach()
            } else if window != nil {
                attachIfNeeded()
            }
        }

        func attachIfNeeded() {
            guard window != nil else { return }
            guard let host = resolvedHostView() else { return }
            guard attachedHost !== host else { return }
            detach()
            host.addGestureRecognizer(tapRecognizer)
            host.addGestureRecognizer(panRecognizer)
            attachedHost = host
        }

        func detach() {
            if let host = attachedHost {
                host.removeGestureRecognizer(tapRecognizer)
                host.removeGestureRecognizer(panRecognizer)
                attachedHost = nil
            }
            dismissedCurrentPan = false
            lockedHorizontal = false
            panMoved = false
        }

        private func resolvedHostView() -> UIView? {
            var responder: UIResponder? = next
            while let current = responder {
                if let vc = current as? UIViewController {
                    return vc.view
                }
                responder = current.next
            }
            var top: UIView? = superview
            while let parent = top?.superview, !(parent is UIWindow) {
                top = parent
            }
            return top ?? window
        }

        private func isVisibleInHierarchy() -> Bool {
            var current: UIView? = self
            while let v = current {
                if v.isHidden || v.alpha <= 0.01 { return false }
                current = v.superview
            }
            return true
        }

        private static func textViewHitsLinkOrSelection(_ textView: UITextView, touch: UITouch) -> Bool {
            if textView.selectedRange.length > 0 { return true }
            guard let attributed = textView.attributedText, attributed.length > 0 else { return false }
            let point = touch.location(in: textView)
            guard let position = textView.closestPosition(to: point) else { return false }
            let offset = textView.offset(from: textView.beginningOfDocument, to: position)
            for candidate in [offset, offset - 1] where candidate >= 0 && candidate < attributed.length {
                guard attributed.attribute(.link, at: candidate, effectiveRange: nil) != nil else { continue }
                guard let start = textView.position(from: textView.beginningOfDocument, offset: candidate),
                      let end = textView.position(from: start, offset: 1),
                      let range = textView.textRange(from: start, to: end) else {
                    continue
                }
                let glyphRect = textView.firstRect(for: range)
                if !glyphRect.isNull && !glyphRect.isEmpty && glyphRect.insetBy(dx: -4, dy: -4).contains(point) {
                    return true
                }
            }
            return false
        }

        private static func isInteractiveUIView(_ view: UIView?, touch: UITouch) -> Bool {
            var current = view
            while let v = current {
                if let textView = v as? UITextView {
                    if textView.isEditable || textViewHitsLinkOrSelection(textView, touch: touch) {
                        return true
                    }
                } else if v is UITextField || v is UISearchBar || v is UIControl
                    || v is UINavigationBar || v is UITabBar || v is UIToolbar {
                    return true
                }
                current = v.superview
            }
            return false
        }

        private static let interactiveTraits: UIAccessibilityTraits = [.button, .link, .adjustable, .searchField, .keyboardKey]

        private static func hitsInteractiveAccessibilityControl(in view: UIView?, touch: UITouch) -> Bool {
            guard let view, view.window != nil else { return false }
            let screenPoint = UIAccessibility.convertToScreenCoordinates(
                CGRect(origin: touch.location(in: view), size: .zero),
                in: view
            ).origin
            var remainingBudget = 256
            func inspect(_ object: Any, depth: Int) -> Bool {
                guard remainingBudget > 0, depth < 10 else { return false }
                remainingBudget -= 1
                if let uiView = object as? UIView, uiView.isHidden || uiView.alpha <= 0.01 {
                    return false
                }
                guard let node = object as? NSObject else { return false }
                if node.isAccessibilityElement {
                    let frame = node.accessibilityFrame
                    if frame.contains(screenPoint) && !node.accessibilityTraits.isDisjoint(with: interactiveTraits) {
                        return true
                    }
                }
                if remainingBudget <= 0 { return false }
                if let elements = node.accessibilityElements {
                    for child in elements {
                        if remainingBudget <= 0 { return false }
                        if inspect(child, depth: depth + 1) { return true }
                    }
                } else {
                    let count = node.accessibilityElementCount()
                    if count != NSNotFound && count > 0 {
                        let limit = min(count, 128)
                        for index in 0..<limit {
                            if remainingBudget <= 0 { return false }
                            if let child = node.accessibilityElement(at: index), inspect(child, depth: depth + 1) {
                                return true
                            }
                        }
                    } else if let uiView = object as? UIView {
                        for subview in uiView.subviews.reversed() {
                            if remainingBudget <= 0 { return false }
                            if subview.bounds.contains(touch.location(in: subview)), inspect(subview, depth: depth + 1) {
                                return true
                            }
                        }
                    }
                }
                return false
            }
            return inspect(view, depth: 0)
        }

        func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer, shouldReceive touch: UITouch) -> Bool {
            guard dismissEnabled,
                  let currentWindow = window,
                  bounds.width > 0,
                  bounds.height > 0,
                  isVisibleInHierarchy() else {
                return false
            }
            if let bridge, !(bridge.canDismiss && bridge.hasOwnedActiveKeyboard(in: currentWindow)) {
                return false
            }
            if Self.isInteractiveUIView(touch.view, touch: touch) {
                return false
            }
            let location = touch.location(in: self)
            guard bounds.contains(location) else {
                return false
            }
            if trailingExclusion > 0, location.x > bounds.width - trailingExclusion {
                return false
            }
            if gestureRecognizer === tapRecognizer {
                if Self.hitsInteractiveAccessibilityControl(in: touch.view, touch: touch) {
                    return false
                }
            } else if gestureRecognizer === panRecognizer {
                panTouchDownUptime = ProcessInfo.processInfo.systemUptime
                panMoved = false
            }
            return true
        }

        func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer) -> Bool {
            true
        }

        @objc private func handleTap(_ recognizer: UITapGestureRecognizer) {
            guard recognizer.state == .ended, dismissEnabled else { return }
            onDismiss?(window)
        }

        @objc private func handlePan(_ recognizer: UIPanGestureRecognizer) {
            switch recognizer.state {
            case .began:
                dismissedCurrentPan = false
                lockedHorizontal = false
                evaluatePan(recognizer)
            case .changed:
                evaluatePan(recognizer)
            case .ended, .cancelled, .failed:
                dismissedCurrentPan = false
                lockedHorizontal = false
                panMoved = false
            default:
                break
            }
        }

        private func evaluatePan(_ recognizer: UIPanGestureRecognizer) {
            guard dismissEnabled, !dismissedCurrentPan, !lockedHorizontal else { return }
            let translation = recognizer.translation(in: self)
            if !panMoved && ProcessInfo.processInfo.systemUptime - panTouchDownUptime > 0.45 {
                lockedHorizontal = true
                return
            }
            if hypot(translation.x, translation.y) >= 10 {
                panMoved = true
            }
            if abs(translation.x) > 12 && abs(translation.x) >= abs(translation.y) {
                lockedHorizontal = true
                return
            }
            if translation.y > 12 && translation.y > abs(translation.x) {
                dismissedCurrentPan = true
                onDismiss?(window)
            }
        }
    }
}

extension View {
    func iosKeyboardDismissScope(bridge: IOSKeyboardDismissBridge) -> some View {
        background(IOSKeyboardScopeAnchor(bridge: bridge))
    }

    func iosDismissKeyboardOnTapAndSwipeDown(
        bridge: IOSKeyboardDismissBridge,
        enabled: Bool = true,
        trailingExclusion: CGFloat = 0,
        onDismiss: (@MainActor () -> Void)? = nil
    ) -> some View {
        background(
            IOSKeyboardDismissProbe(
                bridge: bridge,
                enabled: enabled,
                trailingExclusion: trailingExclusion,
                onDismiss: { window in
                    guard enabled else { return }
                    bridge.dismiss(in: window, beforeResign: onDismiss)
                }
            )
        )
    }
}
#endif

extension View {
    func messageComposerSurface(focused: Bool, dictation: DictationController, flat: Bool = false) -> some View {
        modifier(MessageComposerSurface(focused: focused, flat: flat, dictation: dictation))
    }
}

private struct MessageComposerSurface: ViewModifier {
    let focused: Bool
    let flat: Bool
    @ObservedObject var dictation: DictationController
    @Environment(\.colorScheme) private var scheme

    func body(content: Content) -> some View {
        #if os(iOS)
        let radius: CGFloat = flat ? 19 : ToneRadius.xl
        #else
        let radius: CGFloat = 18
        #endif
        let shape = RoundedRectangle(cornerRadius: radius, style: .continuous)
        let dark = scheme == .dark
        content
            .background(Theme.card, in: shape)
            .overlay(
                shape.strokeBorder(Theme.borderStrong, lineWidth: dark ? 0.75 : 1)
                    .allowsHitTesting(false)
            )
            .dictationComposerChrome(controller: dictation, accent: Theme.brand, cornerRadius: radius)
            .shadow(color: flat ? .clear : Theme.shadowInk.opacity(dark ? 0.44 : 0.06), radius: dark ? 14 : 10, y: dark ? 6 : 4)
            .shadow(color: flat ? .clear : Theme.shadowInk.opacity(dark ? 0.30 : 0.04), radius: 1.5, y: 1)
    }
}

struct ComposerAddIcon: View {
    @State private var hovering = false

    var body: some View {
        Image(systemName: "plus")
            #if os(iOS)
            .font(.system(size: 16, weight: .medium))
            .frame(width: 44, height: 44)
            #else
            .font(.system(size: 15, weight: .medium))
            .frame(width: 32, height: 32)
            .background(hovering ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
            .onHover { hovering = $0 }
            #endif
            .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
    }
}

/// Three-state morphing send/stop button matching `src/personal/composer.css` (32pt macOS / 34pt iOS, 10pt radius):
/// disabled (quiet grey), ready (ink + upward arrow), stop (ink + rounded square).
struct ComposerSendButton: View {
    enum Mode: Equatable { case disabled, ready, stop }
    let mode: Mode
    var helpText: String? = nil
    var accessibilityLabelText: String? = nil
    var size: CGFloat? = nil
    let action: () -> Void
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.colorScheme) private var scheme

    private var dimension: CGFloat {
        if let size { return size }
        #if os(iOS)
        return 34
        #else
        return 32
        #endif
    }

    private var resolvedLabel: String {
        if let accessibilityLabelText { return accessibilityLabelText }
        return mode == .stop ? "停止" : "发送"
    }

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        let active = mode != .disabled
        Button(action: action) {
            ZStack {
                shape.fill(active ? Theme.ink : Theme.ink.opacity(scheme == .dark ? 0.09 : 0.06))
                if active && scheme != .dark {
                    shape.strokeBorder(Color.white.opacity(0.14), lineWidth: 0.5)
                }
                Group {
                    if mode == .stop {
                        RoundedRectangle(cornerRadius: 2.5, style: .continuous)
                            .fill(Theme.onInk)
                            .frame(width: dimension * 0.31, height: dimension * 0.31)
                            .transition(reduceMotion ? .opacity : .scale(scale: 0.6).combined(with: .opacity))
                    } else {
                        Image(systemName: "arrow.up")
                            .font(.system(size: dimension * 0.42, weight: .semibold))
                            .foregroundStyle(active ? Theme.onInk : Theme.muted.opacity(0.68))
                            .transition(reduceMotion ? .opacity : .scale(scale: 0.6).combined(with: .opacity))
                    }
                }
            }
            .frame(width: dimension, height: dimension)
            .shadow(color: active ? Theme.shadowInk.opacity(scheme == .dark ? 0.32 : 0.12) : .clear, radius: 1.5, y: 1)
            .contentShape(shape)
            .chatHitTarget()
            .animation(reduceMotion ? .linear(duration: 0.12) : .timingCurve(0.22, 1.08, 0.36, 1, duration: 0.26), value: mode)
        }
        .buttonStyle(TonePressStyle(.icon))
        .disabled(mode == .disabled)
        .help(helpText ?? resolvedLabel)
        .accessibilityLabel(resolvedLabel)
    }
}

struct ComposerContextIndicator: View {
    let fraction: Double?
    let tint: Color
    let open: Bool
    @State private var hovering = false

    var body: some View {
        HStack(spacing: 4) {
            ZStack {
                if let share = fraction {
                    Circle().stroke(Theme.nexAgentBorder, lineWidth: 2.2)
                    Circle().trim(from: 0, to: min(1, max(0.04, share)))
                        .stroke(tint, style: StrokeStyle(lineWidth: 2.2, lineCap: .round))
                        .rotationEffect(.degrees(-90))
                } else {
                    Circle().stroke(Theme.nexAgentMuted.opacity(0.62), style: StrokeStyle(lineWidth: 1.35, dash: [2, 2.2]))
                }
            }
            .frame(width: 15, height: 15)
            if let share = fraction {
                Text("\(Int((share * 100).rounded()))%")
                    #if os(macOS)
                    .font(Theme.font(11.5, weight: .medium).monospacedDigit())
                    #else
                    .font(Theme.font(12, weight: .semibold).monospacedDigit())
                    #endif
                    .foregroundStyle(Theme.nexAgentInk)
            }
        }
        .padding(.horizontal, fraction == nil ? 0 : 8)
        .frame(minWidth: 32).frame(height: 32)
        .background(open ? Theme.nexAgentSoft : (hovering ? Theme.wash : .clear), in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
        #if os(macOS)
        .onHover { hovering = $0 }
        #endif
        .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
    }
}

#if os(macOS)
struct ComposerModelTriggerLabel: View {
    let title: String
    var effort: String? = nil
    var interactive = true
    var open = false
    @State private var hovering = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        let highlighted = interactive && (open || hovering)
        HStack(spacing: 5) {
            Text(title)
                .font(Theme.font(13, weight: .medium))
                .foregroundStyle(Theme.nexAgentInk.opacity(interactive ? (highlighted ? 1 : 0.86) : 0.45))
                .lineLimit(1)
                .truncationMode(.tail)
            if let effort, !effort.isEmpty {
                Text(effort)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.nexAgentMuted.opacity(interactive ? 0.9 : 0.45))
                    .fixedSize()
            }
            if interactive {
                Image(systemName: "chevron.down")
                    .font(.system(size: 8.5, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentMuted.opacity(highlighted ? 0.95 : 0.72))
                    .rotationEffect(.degrees(open ? 180 : 0))
                    .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: open)
                    .fixedSize()
            }
        }
        .padding(.horizontal, 8)
        .frame(height: 32)
        .background(highlighted ? (open ? Theme.nexAgentSoft : Theme.wash) : .clear, in: shape)
        .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: highlighted)
        .contentShape(shape)
        .onHover { hovering = $0 }
    }
}
#endif

/// Multi-line plain text editor that hides its placeholder as soon as IME marked text begins.
struct MultilinePlaceholderEditor: View {
    let placeholder: String
    @Binding var text: String
    var fontSize: CGFloat = 13.5
    var placeholderColor: Color = Theme.muted.opacity(0.65)
    var horizontalInset: CGFloat = 14
    var verticalInset: CGFloat = 11
    var accessibilityLabelText: String? = nil
    @State private var composing = false

    var body: some View {
        ZStack(alignment: .topLeading) {
            if text.isEmpty && !composing {
                Text(placeholder)
                    .font(Theme.font(fontSize))
                    .foregroundStyle(placeholderColor)
                    .padding(.horizontal, horizontalInset)
                    .padding(.vertical, verticalInset)
                    .allowsHitTesting(false)
            }
            #if os(macOS)
            MacPlainTextEditor(
                text: $text,
                font: AppFonts.platformFont(fontSize),
                horizontalInset: horizontalInset,
                verticalInset: verticalInset,
                accessibilityLabel: accessibilityLabelText ?? placeholder,
                onComposing: { composing = $0 }
            )
            #else
            TextEditor(text: $text)
                .font(Theme.font(fontSize))
                .scrollContentBackground(.hidden)
                .padding(.horizontal, max(0, horizontalInset - 4))
                .padding(.vertical, max(0, verticalInset - 5))
                .accessibilityLabel(accessibilityLabelText ?? placeholder)
            #endif
        }
    }
}

#if os(macOS)
private struct MacPlainTextEditor: NSViewRepresentable {
    @Binding var text: String
    var font: NSFont
    var horizontalInset: CGFloat
    var verticalInset: CGFloat
    var accessibilityLabel: String
    var onComposing: (Bool) -> Void

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSScrollView()
        scroll.drawsBackground = false
        scroll.focusRingType = .none
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        let editor = MacPlainNSTextView()
        editor.isRichText = false
        editor.drawsBackground = false
        editor.focusRingType = .none
        editor.allowsUndo = true
        editor.font = font
        editor.textColor = .labelColor
        editor.insertionPointColor = .labelColor
        editor.isVerticallyResizable = true
        editor.isHorizontallyResizable = false
        editor.autoresizingMask = [.width]
        editor.textContainer?.widthTracksTextView = true
        editor.textContainer?.lineFragmentPadding = 0
        editor.textContainer?.containerSize = NSSize(width: 0, height: CGFloat.greatestFiniteMagnitude)
        editor.textContainerInset = NSSize(width: horizontalInset, height: verticalInset)
        editor.setAccessibilityLabel(accessibilityLabel)
        editor.delegate = context.coordinator
        editor.onComposing = onComposing
        editor.string = text
        scroll.documentView = editor
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        context.coordinator.parent = self
        guard let editor = scroll.documentView as? MacPlainNSTextView else { return }
        if editor.font != font { editor.font = font }
        let targetInset = NSSize(width: horizontalInset, height: verticalInset)
        if editor.textContainerInset != targetInset { editor.textContainerInset = targetInset }
        editor.setAccessibilityLabel(accessibilityLabel)
        editor.onComposing = onComposing
        if editor.string != text && !editor.hasMarkedText() {
            editor.string = text
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator(parent: self) }

    final class Coordinator: NSObject, NSTextViewDelegate {
        var parent: MacPlainTextEditor
        init(parent: MacPlainTextEditor) { self.parent = parent }

        func textDidChange(_ notification: Notification) {
            guard let editor = notification.object as? NSTextView else { return }
            parent.onComposing(editor.hasMarkedText())
            if !editor.hasMarkedText() {
                parent.text = editor.string
            }
        }
    }
}

private final class MacPlainNSTextView: NSTextView {
    var onComposing: (Bool) -> Void = { _ in }

    override func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        super.setMarkedText(string, selectedRange: selectedRange, replacementRange: replacementRange)
        onComposing(hasMarkedText())
    }

    override func insertText(_ insertString: Any, replacementRange: NSRange) {
        super.insertText(insertString, replacementRange: replacementRange)
        onComposing(hasMarkedText())
    }

    override func unmarkText() {
        super.unmarkText()
        onComposing(false)
    }
}
#endif
