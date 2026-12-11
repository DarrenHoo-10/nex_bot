import SwiftUI
import NexClientKit
#if os(iOS)
import UIKit
#else
import AppKit
#endif

/// Hosts the full-screen dark press-to-talk overlay without hiding or resizing the composer,
/// so the held gesture on the button or idle field is never interrupted.
struct DictationComposerMorph<Content: View>: View {
    @ObservedObject var controller: DictationController
    var accent: Color = Theme.brand
    var canSend = true
    @ViewBuilder let content: () -> Content

    private var overlayState: DictationOverlayState? {
        guard controller.isActive else { return nil }
        return DictationOverlayState(
            phase: controller.phase,
            zone: controller.zone,
            micReady: controller.micReady,
            waitingMic: controller.waitingMic,
            slowConnect: controller.slowConnect,
            level: controller.level,
            preview: controller.preview,
            elapsedSeconds: controller.elapsedSeconds,
            canSend: canSend
        )
    }

    var body: some View {
        content()
            .background { DictationOverlayHost(state: overlayState) }
            .onAppear { controller.canSend = canSend }
            .onChange(of: canSend) { _, value in controller.canSend = value }
    }
}

/// Applies a brief confirmation ring on the composer after dictating into the draft (Edit zone).
struct DictationComposerChrome: ViewModifier {
    @ObservedObject var controller: DictationController
    var accent: Color = Theme.brand
    var cornerRadius: CGFloat = 24
    @State private var flashing = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    func body(content: Content) -> some View {
        content
            .overlay {
                RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                    .strokeBorder(flashing ? accent.opacity(0.55) : .clear, lineWidth: flashing ? 1.5 : 0)
                    .allowsHitTesting(false)
            }
            .shadow(color: flashing ? accent.opacity(0.24) : .clear, radius: flashing ? 10 : 0, y: 0)
            .onChange(of: controller.flashToken) { _, token in
                guard token > 0, !reduceMotion else { return }
                withAnimation(.easeOut(duration: 0.16)) { flashing = true }
                Task { @MainActor in
                    try? await Task.sleep(for: .milliseconds(700))
                    withAnimation(.easeOut(duration: 0.28)) { flashing = false }
                }
            }
    }
}

extension View {
    func dictationComposerChrome(controller: DictationController, accent: Color = Theme.brand, cornerRadius: CGFloat = 24) -> some View {
        modifier(DictationComposerChrome(controller: controller, accent: accent, cornerRadius: cornerRadius))
    }

    /// On iOS, turns an empty unfocused text field into a press-to-talk bar ("可按住 转文字")
    /// where a quick tap focuses the field for typing and a short hold launches full-screen dictation.
    func dictationHoldField(
        controller: DictationController,
        client: CoreClient?,
        draft: Binding<String>,
        focused: Bool,
        disabled: Bool = false,
        onTapToType: @escaping () -> Void,
        onSend: (() -> Void)? = nil,
        onError: @escaping (String) -> Void
    ) -> some View {
        #if os(iOS)
        modifier(DictationHoldFieldModifier(
            controller: controller,
            client: client,
            draft: draft,
            focused: focused,
            disabled: disabled,
            onTapToType: onTapToType,
            onSend: onSend,
            onError: onError
        ))
        #else
        self
        #endif
    }
}

#if os(iOS)
private struct DictationHoldFieldModifier: ViewModifier {
    @ObservedObject var controller: DictationController
    let client: CoreClient?
    @Binding var draft: String
    let focused: Bool
    let disabled: Bool
    let onTapToType: () -> Void
    let onSend: (() -> Void)?
    let onError: (String) -> Void

    @State private var holding = false
    @State private var armTask: Task<Void, Never>?
    @State private var pressOrigin: CGPoint?
    @State private var cancelledByMove = false
    @GestureState private var gestureActive = false

    private var showBar: Bool {
        client != nil && draft.isEmpty && !focused && !disabled && !controller.isActive
    }

    func body(content: Content) -> some View {
        content
            .opacity(showBar ? 0 : 1)
            .overlay(alignment: .leading) {
                if showBar || holding {
                    HStack(spacing: 8) {
                        Image(systemName: "waveform")
                            .font(.system(size: 12, weight: .semibold))
                            .frame(width: 24, height: 24)
                            .overlay(Circle().strokeBorder(Color.secondary.opacity(0.65), lineWidth: 1.4))
                        Text("可按住 转文字")
                            .font(.system(size: 15))
                            .lineLimit(1)
                        Spacer(minLength: 0)
                    }
                    .foregroundStyle(Theme.muted)
                    .padding(.horizontal, 8)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
                    .contentShape(Rectangle())
                    .opacity(showBar ? 1 : 0)
                    .gesture(
                        DragGesture(minimumDistance: 0, coordinateSpace: .global)
                            .updating($gestureActive) { _, state, _ in state = true }
                            .onChanged { value in
                                if pressOrigin == nil {
                                    pressOrigin = value.startLocation
                                    cancelledByMove = false
                                    armHold()
                                }
                                if holding {
                                    controller.updateDrag(
                                        translation: value.translation,
                                        locationX: value.location.x,
                                        screenWidth: currentWindowWidth()
                                    )
                                } else if hypot(value.translation.width, value.translation.height) >= DictationController.shortTapMove {
                                    cancelledByMove = true
                                    armTask?.cancel()
                                    armTask = nil
                                }
                            }
                            .onEnded { value in
                                armTask?.cancel()
                                armTask = nil
                                pressOrigin = nil
                                if holding {
                                    holding = false
                                    controller.endHold(
                                        translation: value.translation,
                                        locationX: value.location.x,
                                        screenWidth: currentWindowWidth(),
                                        onShortTap: onTapToType
                                    )
                                } else if !cancelledByMove {
                                    onTapToType()
                                }
                                cancelledByMove = false
                            }
                    )
                    .accessibilityLabel("按住转文字，轻点输入文字")
                    .accessibilityAction { onTapToType() }
                    .accessibilityHidden(!showBar)
                }
            }
            .onChange(of: gestureActive) { _, active in
                guard !active else { return }
                armTask?.cancel()
                armTask = nil
                pressOrigin = nil
                if holding {
                    holding = false
                    Task { @MainActor in
                        await Task.yield()
                        if controller.isActive && !gestureActive && controller.inputMode == .hold && !controller.isFinishing {
                            if controller.zone == .cancel || controller.awaitingPermission {
                                controller.cancel()
                            } else {
                                controller.finish(send: false)
                            }
                        }
                    }
                }
            }
            .onDisappear {
                armTask?.cancel()
                armTask = nil
            }
    }

    private func armHold() {
        armTask?.cancel()
        guard let client, !disabled, !controller.isActive else { return }
        armTask = Task { @MainActor in
            do { try await Task.sleep(for: .milliseconds(180)) } catch { return }
            guard pressOrigin != nil, !cancelledByMove, !disabled, !controller.isActive else { return }
            holding = true
            controller.begin(
                client: client,
                existingDraft: draft,
                mode: .hold,
                onComplete: { text, shouldSend in
                    if !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                        draft += text
                        if shouldSend {
                            Task { @MainActor in onSend?() }
                        }
                    }
                },
                onError: onError
            )
        }
    }
}
#endif

private struct DictationOverlayState: Equatable {
    var phase: DictationController.Phase
    var zone: DictationController.Zone
    var micReady: Bool
    var waitingMic: Bool
    var slowConnect: Bool
    var level: Double
    var preview: String
    var elapsedSeconds: Int
    var canSend: Bool
}

private struct DictationArcShape: Shape {
    func path(in rect: CGRect) -> Path {
        var path = Path()
        let curveDepth: CGFloat = min(44, rect.height * 0.42)
        path.move(to: CGPoint(x: 0, y: curveDepth))
        path.addQuadCurve(
            to: CGPoint(x: rect.width, y: curveDepth),
            control: CGPoint(x: rect.midX, y: -curveDepth * 0.35)
        )
        path.addLine(to: CGPoint(x: rect.width, y: rect.height))
        path.addLine(to: CGPoint(x: 0, y: rect.height))
        path.closeSubpath()
        return path
    }
}

private struct DictationBackdropView: View {
    let state: DictationOverlayState
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var pulse = false

    private static let sendColor = Color(red: 0.584, green: 0.925, blue: 0.412) // #95EC69
    private static let sendInk = Color(red: 0.067, green: 0.094, blue: 0.153)
    private static let cancelColor = Color(red: 0.949, green: 0.333, blue: 0.333) // #F25555
    private static let editColor = Color.white
    private static let editInk = Color(red: 0.094, green: 0.094, blue: 0.106)

    private var hasPreview: Bool {
        !state.preview.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private var surfaceColor: Color {
        switch state.zone {
        case .send: return Self.sendColor
        case .cancel: return Self.cancelColor
        case .edit: return Self.editColor
        }
    }

    private var surfaceInk: Color {
        switch state.zone {
        case .send: return Self.sendInk
        case .cancel: return .white
        case .edit: return Self.editInk
        }
    }

    private var cueText: String {
        let base: String
        if state.phase == .finishing {
            base = "整理中…"
        } else {
            switch state.zone {
            case .cancel: base = "松手 取消"
            case .edit: base = "松手 编辑"
            case .send:
                if state.waitingMic { base = "请允许使用麦克风" }
                else if state.slowConnect { base = "连接中…" }
                else { base = state.canSend ? "松手 发送" : "松手 填入" }
            }
        }
        if state.phase != .finishing && state.zone == .send && state.elapsedSeconds >= DictationController.warnSeconds {
            let remain = max(0, DictationController.maxSeconds - state.elapsedSeconds)
            return "\(base) · 剩余 \(remain)s"
        }
        return base
    }

    private var cueColor: Color {
        switch state.zone {
        case .cancel: return Color(red: 0.988, green: 0.647, blue: 0.647)
        case .edit: return Color.white.opacity(0.92)
        case .send: return Color.white.opacity(0.62)
        }
    }

    var body: some View {
        GeometryReader { geo in
            let safeBottom = geo.safeAreaInsets.bottom
            ZStack {
                Rectangle().fill(.ultraThinMaterial).opacity(0.22)
                Color(red: 0.094, green: 0.094, blue: 0.106).opacity(0.88)

                VStack(spacing: 0) {
                    Spacer(minLength: 40)

                    VStack(spacing: 16) {
                        if hasPreview {
                            ScrollViewReader { proxy in
                                ScrollView(.vertical, showsIndicators: false) {
                                    VStack(alignment: .leading, spacing: 0) {
                                        Text(state.preview)
                                            .font(.system(size: 19, weight: .medium))
                                            .lineSpacing(4)
                                            .foregroundStyle(surfaceInk)
                                            .frame(maxWidth: .infinity, alignment: .leading)
                                        Color.clear.frame(height: 1).id("dictation-bubble-end")
                                    }
                                }
                                .frame(minHeight: 28, maxHeight: min(260, geo.size.height * 0.34))
                                .onChange(of: state.preview) { _, _ in
                                    proxy.scrollTo("dictation-bubble-end", anchor: .bottom)
                                }
                            }
                            .padding(.horizontal, 22)
                            .padding(.vertical, 16)
                            .frame(minWidth: 140, maxWidth: min(geo.size.width * 0.84, 440))
                            .background(surfaceColor, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
                            .shadow(color: .black.opacity(0.28), radius: 18, y: 8)
                            .transition(.scale(scale: 0.92).combined(with: .opacity))
                        } else {
                            let scale = state.micReady
                                ? 1.0 + min(0.48, state.level * 0.48)
                                : (reduceMotion ? 1.0 : (pulse ? 1.08 : 0.92))
                            Circle()
                                .fill(surfaceColor)
                                .frame(width: 56, height: 56)
                                .scaleEffect(scale)
                                .shadow(color: surfaceColor.opacity(0.4), radius: 16)
                                .animation(reduceMotion ? nil : .easeOut(duration: 0.085), value: state.level)
                        }

                        Text(cueText)
                            .font(.system(size: 14, weight: .medium))
                            .foregroundStyle(cueColor)
                    }
                    .padding(.horizontal, 24)
                    .animation(reduceMotion ? nil : .easeOut(duration: 0.16), value: hasPreview)
                    .animation(reduceMotion ? nil : .easeOut(duration: 0.15), value: state.zone)

                    Spacer(minLength: 24)

                    // Bottom angled Cancel / Edit pills + curved hold dock (no center pill)
                    VStack(spacing: 14) {
                        HStack {
                            zonePill(title: "取消", active: state.zone == .cancel, activeBg: Self.cancelColor, activeFg: .white)
                                .rotationEffect(.degrees(-10))
                                .offset(y: state.zone == .cancel ? 4 : 10)
                            Spacer(minLength: 48)
                            zonePill(title: "编辑", active: state.zone == .edit, activeBg: Self.editColor, activeFg: Self.editInk)
                                .rotationEffect(.degrees(10))
                                .offset(y: state.zone == .edit ? 4 : 10)
                        }
                        .frame(maxWidth: 460)
                        .padding(.horizontal, 20)

                        ZStack {
                            DictationArcShape()
                                .fill(
                                    state.zone == .send
                                        ? AnyShapeStyle(LinearGradient(
                                            colors: [Color(white: 0.83), Color(white: 0.72)],
                                            startPoint: .top,
                                            endPoint: .bottom
                                        ))
                                        : AnyShapeStyle(Color.white.opacity(0.14))
                                )
                            Image(systemName: "waveform")
                                .font(.system(size: 20, weight: .medium))
                                .foregroundStyle(state.zone == .send ? Color(white: 0.12).opacity(0.56) : Color.white.opacity(0.5))
                                .padding(.bottom, safeBottom * 0.45)
                                .offset(y: 6)
                        }
                        .frame(maxWidth: 640)
                        .frame(height: 108 + safeBottom)
                    }
                    .animation(reduceMotion ? nil : .easeOut(duration: 0.15), value: state.zone)
                }
            }
            .ignoresSafeArea()
        }
        .accessibilityHidden(true)
        .onAppear {
            guard !reduceMotion else { return }
            withAnimation(.easeInOut(duration: 0.95).repeatForever(autoreverses: true)) {
                pulse = true
            }
        }
    }

    private func zonePill(title: String, active: Bool, activeBg: Color, activeFg: Color) -> some View {
        Text(title)
            .font(.system(size: 15, weight: .semibold))
            .foregroundStyle(active ? activeFg : Color.white.opacity(0.88))
            .frame(minWidth: 108, minHeight: 54)
            .padding(.horizontal, 14)
            .background(active ? activeBg : Color.white.opacity(0.14), in: Capsule())
            .scaleEffect(active ? 1.08 : 1.0)
            .shadow(color: active ? activeBg.opacity(0.32) : .clear, radius: 14, y: 6)
    }
}

// Present in the composer's own window, including sheets, without moving the control
// that owns the ongoing drag or imposing a minimum size on the chat toolbar.
#if os(iOS)
private typealias DictationPlatformView = UIView
#else
private typealias DictationPlatformView = NSView

private final class PassthroughHostingView<Content: View>: NSHostingView<Content> {
    override func hitTest(_ point: NSPoint) -> NSView? { nil }
}
#endif

private final class DictationOverlayAnchor: DictationPlatformView {
    var state: DictationOverlayState? { didSet { if oldValue != state { present() } } }

    #if os(iOS)
    private var host: UIHostingController<DictationBackdropView>?
    override func didMoveToWindow() { super.didMoveToWindow(); present() }
    #else
    private var host: PassthroughHostingView<DictationBackdropView>?
    override func viewDidMoveToWindow() { super.viewDidMoveToWindow(); present() }
    #endif

    private func present() {
        #if os(iOS)
        let surface: UIView? = window
        #else
        let surface = window?.contentView
        #endif
        guard let state, let surface else {
            #if os(iOS)
            host?.view.removeFromSuperview()
            #else
            host?.removeFromSuperview()
            #endif
            host = nil
            return
        }

        let content = DictationBackdropView(state: state)
        #if os(iOS)
        if let host { host.rootView = content } else { host = UIHostingController(rootView: content) }
        guard let overlay = host?.view else { return }
        overlay.isOpaque = false
        overlay.backgroundColor = .clear
        overlay.isUserInteractionEnabled = false
        overlay.accessibilityElementsHidden = true
        #else
        if let host { host.rootView = content } else { host = PassthroughHostingView(rootView: content) }
        guard let overlay = host else { return }
        #endif
        guard overlay.superview !== surface else { return }
        overlay.removeFromSuperview()
        overlay.translatesAutoresizingMaskIntoConstraints = false
        surface.addSubview(overlay)
        NSLayoutConstraint.activate([
            overlay.leadingAnchor.constraint(equalTo: surface.leadingAnchor),
            overlay.trailingAnchor.constraint(equalTo: surface.trailingAnchor),
            overlay.topAnchor.constraint(equalTo: surface.topAnchor),
            overlay.bottomAnchor.constraint(equalTo: surface.bottomAnchor)
        ])
    }
}

#if os(iOS)
private struct DictationOverlayHost: UIViewRepresentable {
    let state: DictationOverlayState?
    func makeUIView(context: Context) -> UIView { DictationOverlayAnchor() }
    func updateUIView(_ view: UIView, context: Context) { (view as? DictationOverlayAnchor)?.state = state }
    static func dismantleUIView(_ view: UIView, coordinator: ()) { (view as? DictationOverlayAnchor)?.state = nil }
}
#else
private struct DictationOverlayHost: NSViewRepresentable {
    let state: DictationOverlayState?
    func makeNSView(context: Context) -> NSView { DictationOverlayAnchor() }
    func updateNSView(_ view: NSView, context: Context) { (view as? DictationOverlayAnchor)?.state = state }
    static func dismantleNSView(_ view: NSView, coordinator: ()) { (view as? DictationOverlayAnchor)?.state = nil }
}
#endif
