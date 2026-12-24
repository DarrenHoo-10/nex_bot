import SwiftUI
import NexClientKit
#if os(iOS)
import UIKit
#else
import AppKit
#endif

/// Hosts the full-screen dark press-to-talk overlay (or compact inline bar in floating windows)
/// without hiding or resizing the composer, so a held gesture on the button is never interrupted.
struct DictationComposerMorph<Content: View>: View {
    @ObservedObject var controller: DictationController
    var accent: Color = Theme.brand
    var canSend = true
    var floating = false
    @ViewBuilder let content: () -> Content

    var body: some View {
        content()
            .overlay(alignment: .bottom) {
                if floating && controller.isActive {
                    DictationFloatingBar(controller: controller, accent: accent)
                        .transition(.opacity)
                }
            }
            .background {
                DictationOverlayHost(
                    controller: controller,
                    isActive: !floating && controller.showsOverlay,
                    isInteractive: !floating && controller.isEditing,
                    monitorsKeys: controller.isActive
                )
            }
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

    /// A tap focuses the empty field, a hold starts dictation. The field can keep its own placeholder.
    func dictationHoldField(
        controller: DictationController,
        client: CoreClient?,
        draft: Binding<String>,
        focused: Bool,
        disabled: Bool = false,
        suggestion: String? = nil,
        onAcceptSuggestion: (() -> Void)? = nil,
        keepPlaceholder: Bool = false,
        onTapToType: @escaping @MainActor () -> Void,
        onSend: (@MainActor () -> Void)? = nil,
        onInsert: (@MainActor () -> Void)? = nil,
        onError: @escaping @MainActor (String) -> Void
    ) -> some View {
        #if os(iOS)
        modifier(DictationHoldFieldModifier(
            controller: controller,
            client: client,
            draft: draft,
            focused: focused,
            disabled: disabled,
            suggestion: suggestion,
            onAcceptSuggestion: onAcceptSuggestion,
            keepPlaceholder: keepPlaceholder,
            onTapToType: onTapToType,
            onSend: onSend,
            onInsert: onInsert,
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
    let suggestion: String?
    let onAcceptSuggestion: (() -> Void)?
    let keepPlaceholder: Bool
    let onTapToType: @MainActor () -> Void
    let onSend: (@MainActor () -> Void)?
    /// Called right before the transcript lands in the draft, so the composer does not take it for a paste.
    let onInsert: (@MainActor () -> Void)?
    let onError: @MainActor (String) -> Void

    @State private var holding = false
    @State private var armTask: Task<Void, Never>?
    @State private var pressOrigin: CGPoint?
    @State private var cancelledByMove = false
    @GestureState private var gestureActive = false

    private var showBar: Bool {
        client != nil && draft.isEmpty && !focused && !disabled && !controller.isActive
    }

    private var activeSuggestion: String? {
        guard let trimmed = suggestion?.trimmingCharacters(in: .whitespacesAndNewlines),
              !trimmed.isEmpty else { return nil }
        return trimmed
    }

    func body(content: Content) -> some View {
        let currentSuggestion = activeSuggestion
        content
            .opacity(showBar && !keepPlaceholder ? 0 : 1)
            .accessibilityHidden(showBar)
            .overlay(alignment: currentSuggestion == nil ? .leading : .topLeading) {
                if showBar || holding {
                    HStack(alignment: currentSuggestion == nil ? .center : .top, spacing: 8) {
                        ZStack(alignment: currentSuggestion == nil ? .leading : .topLeading) {
                            if let currentSuggestion {
                                Text(currentSuggestion)
                                    .font(Theme.font(14))
                                    .foregroundStyle(Theme.muted.opacity(0.85))
                                    .lineLimit(2)
                                    .truncationMode(.tail)
                                    .multilineTextAlignment(.leading)
                                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                            } else {
                                HStack(spacing: 8) {
                                    if !keepPlaceholder {
                                        Image(systemName: "waveform")
                                            .font(.system(size: 12, weight: .semibold))
                                            .frame(width: 24, height: 24)
                                            .overlay(Circle().strokeBorder(Color.secondary.opacity(0.65), lineWidth: 1.4))
                                        Text("输入消息，或按住说话")
                                            .font(Theme.font(15))
                                            .lineLimit(1)
                                    }
                                    Spacer(minLength: 0)
                                }
                                .foregroundStyle(Theme.muted)
                                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
                            }
                        }
                        .contentShape(Rectangle())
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
                                        controller.updateDrag(translation: value.translation, location: value.location)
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
                                            location: value.location,
                                            onShortTap: onTapToType
                                        )
                                    } else if !cancelledByMove {
                                        onTapToType()
                                    }
                                    cancelledByMove = false
                                }
                        )
                        .accessibilityElement(children: .ignore)
                        .accessibilityLabel("按住转文字，轻点输入文字")
                        .accessibilityAction { onTapToType() }
                        if currentSuggestion != nil, showBar {
                            Button {
                                if let onAcceptSuggestion { onAcceptSuggestion() } else { onTapToType() }
                            } label: {
                                Text("Tab")
                                    .font(.system(size: 11.5, weight: .medium))
                                    .foregroundStyle(Theme.muted)
                                    .padding(.horizontal, 9)
                                    .frame(minWidth: 40, minHeight: 26)
                                    .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                                    .overlay(
                                        RoundedRectangle(cornerRadius: 7, style: .continuous)
                                            .strokeBorder(Theme.border)
                                    )
                            }
                            .buttonStyle(.plain)
                            .accessibilityLabel("填入下一步建议")
                        }
                    }
                    .padding(.horizontal, currentSuggestion == nil ? 8 : 14)
                    .padding(.vertical, currentSuggestion == nil ? 0 : 10)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: currentSuggestion == nil ? .leading : .topLeading)
                    .opacity(showBar ? 1 : 0)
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
                        if controller.phase == .recording && !gestureActive && controller.inputMode == .hold {
                            controller.interruptHold()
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
                        // Long dictation must not look like a paste: that turned the sent text into a pasted card
                        // that went out again with the next message.
                        onInsert?()
                        draft += text
                        if shouldSend {
                            // Like Web: send once, and only the draft this dictation produced.
                            let expected = draft
                            Task { @MainActor in
                                guard draft == expected else { return }
                                onSend?()
                            }
                        }
                    }
                },
                onError: onError
            )
        }
    }
}
#endif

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

private struct DictationWaveBars: View {
    @ObservedObject var controller: DictationController
    let color: Color
    var barHeight: CGFloat = 18
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var pulse = false

    private static let weights: [Double] = [0.46, 0.82, 1.0, 0.76, 0.50]

    var body: some View {
        let animating = !controller.micReady || controller.isFinishing
        HStack(spacing: 3) {
            ForEach(Array(Self.weights.enumerated()), id: \.offset) { index, weight in
                let activeScale = animating
                    ? (reduceMotion ? 0.5 : (pulse ? (index.isMultiple(of: 2) ? 0.85 : 0.42) : (index.isMultiple(of: 2) ? 0.42 : 0.85)))
                    : 0.28 + min(1.0, controller.level * 1.15) * weight * 0.72
                Capsule()
                    .fill(color)
                    .frame(width: 3, height: max(5, barHeight * activeScale))
            }
        }
        .frame(height: barHeight + 2)
        .animation(reduceMotion ? nil : .easeOut(duration: 0.085), value: controller.level)
        .onAppear {
            guard !reduceMotion else { return }
            withAnimation(.easeInOut(duration: 0.95).repeatForever(autoreverses: true)) {
                pulse = true
            }
        }
        .onDisappear { pulse = false }
    }
}

/// Compact inline dictation card for floating panels (matches Windows `.float-recording`).
private struct DictationFloatingBar: View {
    @ObservedObject var controller: DictationController
    let accent: Color
    @State private var textHeight: CGFloat = 28

    private var hasPreview: Bool {
        !controller.preview.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private var statusPlaceholder: String {
        if controller.phase == .finishing { return "正在识别…" }
        if controller.waitingMic { return "正在启动麦克风…" }
        if controller.slowConnect { return "连接中…" }
        if controller.heardSpeech { return "正在识别…" }
        return "请开始说话…"
    }

    private var elapsedLabel: String {
        let minutes = controller.elapsedSeconds / 60
        let seconds = controller.elapsedSeconds % 60
        return String(format: "%02d:%02d", minutes, seconds)
    }

    var body: some View {
        let canSend = !controller.isFinishing && controller.canSend
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                Image(systemName: "mic")
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(accent)
                Text(controller.isFinishing ? "识别中…" : "听写中")
                    .font(Theme.font(12, weight: .medium))
                    .foregroundStyle(accent)
                Text(elapsedLabel)
                    .font(Theme.font(12).monospacedDigit())
                    .foregroundStyle(Theme.nexAgentMuted)
                Spacer(minLength: 8)
                DictationWaveBars(controller: controller, color: accent, barHeight: 15)
            }

            ScrollViewReader { proxy in
                ScrollView(.vertical, showsIndicators: true) {
                    VStack(alignment: .leading, spacing: 0) {
                        Text(hasPreview ? controller.preview : statusPlaceholder)
                            .font(Theme.font(14))
                            .foregroundStyle(hasPreview ? Theme.nexAgentInk : Theme.nexAgentMuted)
                            .frame(maxWidth: .infinity, alignment: .leading)
                        Color.clear.frame(height: 1).id("dictation-float-end")
                    }
                    .onGeometryChange(for: CGFloat.self) { ceil($0.size.height) } action: { next in
                        guard next > 0 else { return }
                        if abs(textHeight - next) > 0.5 { textHeight = next }
                    }
                }
                .scrollBounceBehavior(.basedOnSize)
                .frame(height: min(130, max(28, textHeight)))
                .onChange(of: controller.preview) { _, _ in
                    proxy.scrollTo("dictation-float-end", anchor: .bottom)
                }
            }

            HStack(spacing: 6) {
                Button {
                    controller.cancel()
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .frame(width: 30, height: 30)
                        .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous)).hitSlop()
                }
                .buttonStyle(.plain)
                .accessibilityLabel("取消听写")
                .help("取消听写")

                Spacer(minLength: 8)

                Button {
                    controller.finish(.draft)
                } label: {
                    Text("填入草稿")
                        .font(Theme.font(12.5, weight: .medium))
                        .foregroundStyle(Theme.nexAgentInk)
                        .padding(.horizontal, 10)
                        .frame(height: 30)
                        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                }
                .buttonStyle(.plain)
                .disabled(controller.isFinishing)
                .opacity(controller.isFinishing ? 0.5 : 1)

                Button {
                    controller.finish(.send)
                } label: {
                    Image(systemName: "arrow.up")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(canSend ? .white : Theme.nexAgentMuted)
                        .frame(width: 32, height: 32)
                        .background(canSend ? accent : Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous)).hitSlop()
                }
                .buttonStyle(.plain)
                .disabled(!canSend)
                .accessibilityLabel("发送听写")
                .help("发送听写")
            }
        }
        .padding(.horizontal, 12)
        .padding(.top, 11)
        .padding(.bottom, 9)
        .frame(maxWidth: .infinity, minHeight: 116, alignment: .topLeading)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .strokeBorder(Theme.nexAgentBorderStrong, lineWidth: 1)
                .allowsHitTesting(false)
        )
        .shadow(color: Color.black.opacity(0.14), radius: 10, y: 2)
        // Let the press surface underneath finish tracking a hold-to-insert gesture before buttons take clicks.
        .allowsHitTesting(controller.inputMode != .hold)
    }
}

private struct DictationBackdropView: View {
    @ObservedObject var controller: DictationController
    @AppStorage(AppAppearance.storageKey) private var appearance = AppAppearance.system.rawValue
    @Environment(\.colorScheme) private var systemScheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @FocusState private var editorFocused: Bool
    @State private var previewHeight: CGFloat = 28

    private var hasPreview: Bool {
        !controller.preview.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private var canCommitEdit: Bool {
        !controller.editText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private var surfaceColor: Color {
        switch controller.zone {
        case .send: return Theme.primary
        case .cancel: return Theme.danger
        case .edit: return Theme.card
        }
    }

    private var surfaceInk: Color {
        switch controller.zone {
        case .send: return Theme.primaryForeground
        case .cancel: return Theme.onDanger
        case .edit: return Theme.foreground
        }
    }

    private var bubbleStatusText: String {
        if controller.phase == .finishing { return "正在识别…" }
        if controller.waitingMic { return "正在启动麦克风…" }
        if controller.slowConnect { return "连接中…" }
        if controller.heardSpeech { return "正在识别…" }
        return "请开始说话…"
    }

    private var cueText: String {
        let base: String
        if controller.phase == .finishing {
            if controller.awaitingEditTranscript { base = "识别后编辑" }
            else { base = controller.zone == .send ? "识别后发送" : "识别后填入" }
        } else {
            switch controller.zone {
            case .cancel: base = "松手 取消"
            case .edit: base = "松手 编辑"
            case .send: base = "松手 发送"
            }
        }
        if controller.phase == .recording && controller.zone == .edit && controller.elapsedSeconds >= DictationController.warnSeconds {
            let remain = max(0, DictationController.maxSeconds - controller.elapsedSeconds)
            return "\(base) · 剩余 \(remain)s"
        }
        return base
    }

    private var cueColor: Color {
        switch controller.zone {
        case .cancel: return Color(red: 0.988, green: 0.647, blue: 0.647)
        case .edit: return Color.white.opacity(0.62)
        case .send: return Theme.primaryForeground
        }
    }

    var body: some View {
        GeometryReader { geo in
            let safeBottom = geo.safeAreaInsets.bottom
            ZStack {
                ZStack {
                    Rectangle().fill(.ultraThinMaterial).opacity(0.22)
                    Color(red: 0.094, green: 0.094, blue: 0.106).opacity(0.88)
                }
                .ignoresSafeArea()

                if controller.isEditing {
                    editStage(geo: geo)
                } else {
                    recordingStage(geo: geo, safeBottom: safeBottom)
                }
            }
            .frame(width: geo.size.width, height: geo.size.height)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        // The overlay has its own hosting view outside the chat's SwiftUI hierarchy.
        .environment(\.colorScheme, AppAppearance(rawValue: appearance)?.colorScheme ?? systemScheme)
        .accessibilityHidden(!controller.isEditing)
        .onAppear {
            if controller.isEditing {
                focusEditorSoon()
            }
        }
        .onChange(of: controller.phase) { _, phase in
            if phase == .editing {
                focusEditorSoon()
            } else {
                editorFocused = false
            }
        }
    }

    private func focusEditorSoon() {
        Task { @MainActor in
            await Task.yield()
            if controller.isEditing {
                editorFocused = true
            }
        }
    }

    private func recordingStage(geo: GeometryProxy, safeBottom: CGFloat) -> some View {
        VStack(spacing: 0) {
            Spacer(minLength: 40)

            VStack(spacing: 16) {
                VStack(alignment: .leading, spacing: 10) {
                    if hasPreview {
                        let maxPreviewHeight = max(28, min(260, geo.size.height * 0.34))
                        ScrollViewReader { proxy in
                            ScrollView(.vertical, showsIndicators: false) {
                                VStack(alignment: .leading, spacing: 0) {
                                    Text(controller.preview)
                                        .font(Theme.font(19, weight: .medium))
                                        .lineSpacing(4)
                                        .foregroundStyle(surfaceInk)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                    Color.clear.frame(height: 1).id("dictation-bubble-end")
                                }
                                .onGeometryChange(for: CGFloat.self) { ceil($0.size.height) } action: { next in
                                    guard next > 0 else { return }
                                    if abs(previewHeight - next) > 0.5 { previewHeight = next }
                                }
                            }
                            .scrollBounceBehavior(.basedOnSize)
                            .frame(height: min(maxPreviewHeight, max(28, previewHeight)))
                            .onChange(of: controller.preview) { _, _ in
                                proxy.scrollTo("dictation-bubble-end", anchor: .bottom)
                            }
                            .onDisappear { previewHeight = 28 }
                        }

                        HStack(spacing: 8) {
                            waveBars
                            Text("识别中")
                                .font(Theme.font(12, weight: .semibold))
                        }
                        .foregroundStyle(surfaceInk.opacity(0.68))
                    } else {
                        HStack(spacing: 12) {
                            waveBars
                            Text(bubbleStatusText)
                                .font(Theme.font(16, weight: .medium))
                                .foregroundStyle(surfaceInk.opacity(0.8))
                        }
                        .frame(maxWidth: .infinity, minHeight: 44, alignment: .center)
                    }
                }
                .padding(.horizontal, 22)
                .padding(.vertical, 18)
                .frame(minHeight: 84)
                .frame(width: min(max(0, geo.size.width - 48), 440))
                .background(surfaceColor, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
                .shadow(color: .black.opacity(0.28), radius: 18, y: 8)

                Text(cueText)
                    .font(Theme.font(14, weight: .medium))
                    .foregroundStyle(cueColor)
            }
            .padding(.horizontal, 24)
            .animation(reduceMotion ? nil : .easeOut(duration: 0.16), value: hasPreview)
            .animation(reduceMotion ? nil : .easeOut(duration: 0.15), value: controller.zone)

            Spacer(minLength: 24)

            VStack(spacing: 14) {
                HStack {
                    zonePill(title: "取消", active: controller.zone == .cancel, activeBg: Theme.danger, activeFg: Theme.onDanger)
                        .rotationEffect(.degrees(-10))
                        .offset(y: controller.zone == .cancel ? 4 : 10)
                        .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: {
                            controller.cancelTarget = $0.insetBy(dx: -18, dy: -18)
                        }
                    Spacer(minLength: 48)
                    zonePill(title: "发送", active: controller.zone == .send, activeBg: Theme.primary, activeFg: Theme.primaryForeground)
                        .rotationEffect(.degrees(10))
                        .offset(y: controller.zone == .send ? 4 : 10)
                        .opacity(controller.canSend ? 1 : 0.42)
                        .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: {
                            controller.sendTarget = $0.insetBy(dx: -18, dy: -18)
                        }
                }
                .frame(maxWidth: 460)
                .padding(.horizontal, 20)

                ZStack {
                    DictationArcShape()
                        .fill(
                            controller.zone == .edit
                                ? AnyShapeStyle(LinearGradient(
                                    colors: [Color(white: 0.83), Color(white: 0.72)],
                                    startPoint: .top,
                                    endPoint: .bottom
                                ))
                                : AnyShapeStyle(Color.white.opacity(0.14))
                        )
                    Image(systemName: "waveform")
                        .font(.system(size: 20, weight: .medium))
                        .foregroundStyle(controller.zone == .edit ? Color(white: 0.12).opacity(0.56) : Color.white.opacity(0.5))
                        .padding(.bottom, safeBottom * 0.45)
                        .offset(y: 6)
                }
                .frame(maxWidth: 640)
                .frame(height: 108 + safeBottom)
            }
            .animation(reduceMotion ? nil : .easeOut(duration: 0.15), value: controller.zone)
        }
        .ignoresSafeArea(edges: .bottom)
    }

    private func editStage(geo: GeometryProxy) -> some View {
        let cardWidth = min(max(0, geo.size.width - 40), 460)
        let maxEditorHeight = max(112, min(260, geo.size.height * 0.36))
        return VStack(spacing: 0) {
            Spacer(minLength: 20)

            VStack(spacing: 16) {
                ZStack(alignment: .topLeading) {
                    if controller.editText.isEmpty {
                        Text("编辑或输入文字…")
                            .font(Theme.font(18, weight: .medium))
                            .foregroundStyle(Theme.muted)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 8)
                            .allowsHitTesting(false)
                    }

                    TextEditor(text: Binding(get: { controller.editText }, set: { controller.updateEditText($0) }))
                        .font(Theme.font(18, weight: .medium))
                        .foregroundStyle(Theme.foreground)
                        .tint(Theme.brand)
                        .scrollContentBackground(.hidden)
                        .focused($editorFocused)
                        .frame(minHeight: 112, maxHeight: maxEditorHeight)
                        .accessibilityLabel("编辑语音文字")
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 14)
                .frame(width: cardWidth)
                .background(Theme.card, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 22, style: .continuous).strokeBorder(Theme.borderStrong))
                .shadow(color: .black.opacity(0.34), radius: 22, y: 10)

                if let error = controller.editError {
                    Text(error).font(.callout).foregroundStyle(.white)
                }

                HStack(spacing: 12) {
                    Button {
                        controller.cancel()
                    } label: {
                        Text("取消")
                            .font(Theme.font(15, weight: .semibold))
                            .foregroundStyle(Color.white.opacity(0.9))
                            .frame(maxWidth: .infinity, minHeight: 46)
                            .background(Color.white.opacity(0.14), in: Capsule())
                    }
                    .buttonStyle(.plain)
                    .keyboardShortcut(.escape, modifiers: [])

                    Button {
                        controller.confirmEdit()
                    } label: {
                        Text("确认")
                            .font(Theme.font(15, weight: .semibold))
                            .foregroundStyle(.white)
                            .frame(maxWidth: .infinity, minHeight: 46)
                            .background(Color.white.opacity(0.24), in: Capsule())
                            .overlay(Capsule().strokeBorder(Color.white.opacity(0.22), lineWidth: 1))
                    }
                    .buttonStyle(.plain)
                    .disabled(!canCommitEdit)
                    .opacity(canCommitEdit ? 1 : 0.42)

                    Button {
                        controller.sendEdit()
                    } label: {
                        Text("发送")
                            .font(Theme.font(15, weight: .semibold))
                            .foregroundStyle(Theme.primaryForeground)
                            .frame(maxWidth: .infinity, minHeight: 46)
                            .background(Theme.primary, in: Capsule())
                            .shadow(color: Theme.primary.opacity(0.24), radius: 12, y: 4)
                    }
                    .buttonStyle(.plain)
                    .disabled(!canCommitEdit || !controller.canSend)
                    .opacity(canCommitEdit && controller.canSend ? 1 : 0.42)
                }
                .frame(width: cardWidth)
            }
            .padding(.horizontal, 20)

            Spacer(minLength: 20)
        }
    }

    private var waveBars: some View {
        DictationWaveBars(controller: controller, color: surfaceInk)
    }

    private func zonePill(title: String, active: Bool, activeBg: Color, activeFg: Color) -> some View {
        Text(title)
            .font(Theme.font(15, weight: .semibold))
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

private final class InteractiveOverlayHostingView<Content: View>: NSHostingView<Content> {
    var isInteractive = false
    var onEscape: (@MainActor () -> Void)?

    override func hitTest(_ point: NSPoint) -> NSView? {
        isInteractive ? super.hitTest(point) : nil
    }

    override func cancelOperation(_ sender: Any?) {
        guard isInteractive else { super.cancelOperation(sender); return }
        onEscape?()
    }
}
#endif

private final class DictationOverlayAnchor: DictationPlatformView {
    weak var controller: DictationController?
    var isActive = false
    var isInteractive = false
    var monitorsKeys = false

    #if os(iOS)
    private var host: UIHostingController<DictationBackdropView>?
    override func didMoveToWindow() { super.didMoveToWindow(); syncOverlay() }
    #else
    private var host: InteractiveOverlayHostingView<DictationBackdropView>?
    private var resizeObservers: [NSObjectProtocol] = []
    private var keyMonitor: Any?
    override func viewDidMoveToWindow() { super.viewDidMoveToWindow(); syncOverlay(); syncKeyMonitor() }
    #endif

    func update(controller: DictationController?, isActive: Bool, isInteractive: Bool, monitorsKeys: Bool) {
        let controllerChanged = self.controller !== controller
        self.controller = controller
        self.isActive = isActive
        self.isInteractive = isInteractive
        self.monitorsKeys = monitorsKeys
        if controllerChanged {
            removeHost()
        }
        syncOverlay()
        #if os(macOS)
        syncKeyMonitor()
        #endif
    }

    private func removeHost() {
        #if os(iOS)
        host?.view.removeFromSuperview()
        #else
        clearResizeObservers()
        host?.removeFromSuperview()
        #endif
        host = nil
    }

    #if os(macOS)
    private func syncKeyMonitor() {
        let active = monitorsKeys && controller != nil && window != nil
        if active {
            guard keyMonitor == nil else { return }
            keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
                let handled = MainActor.assumeIsolated { () -> Bool in
                    guard let self, self.monitorsKeys, let controller = self.controller, controller.isActive,
                          let win = self.window, event.window === win else { return false }
                    if let client = win.firstResponder as? any NSTextInputClient, client.hasMarkedText() {
                        return false
                    }
                    if event.keyCode == 53 {
                        controller.cancel()
                        return true
                    }
                    if controller.isEditing,
                       (event.keyCode == 36 || event.keyCode == 76),
                       event.modifierFlags.intersection(.deviceIndependentFlagsMask) == .command {
                        controller.sendEdit()
                        return true
                    }
                    return false
                }
                return handled ? nil : event
            }
        } else if let monitor = keyMonitor {
            NSEvent.removeMonitor(monitor)
            keyMonitor = nil
        }
    }

    private func observeResize(surface: NSView, window: NSWindow?) {
        surface.postsFrameChangedNotifications = true
        let center = NotificationCenter.default
        resizeObservers.append(
            center.addObserver(forName: NSView.frameDidChangeNotification, object: surface, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.syncOverlayFrame() }
            }
        )
        if let window {
            resizeObservers.append(
                center.addObserver(forName: NSWindow.didResizeNotification, object: window, queue: .main) { [weak self] _ in
                    MainActor.assumeIsolated { self?.syncOverlayFrame() }
                }
            )
        }
    }

    private func clearResizeObservers() {
        let center = NotificationCenter.default
        for token in resizeObservers { center.removeObserver(token) }
        resizeObservers.removeAll()
    }

    private func syncOverlayFrame() {
        guard let overlay = host, let surface = overlay.superview else { return }
        let targetFrame = surface.bounds
        if overlay.frame != targetFrame {
            overlay.frame = targetFrame
        }
        if surface.subviews.last !== overlay {
            surface.addSubview(overlay, positioned: .above, relativeTo: nil)
        }
    }
    #endif

    private func syncOverlay() {
        #if os(iOS)
        let surface: UIView? = window
        #else
        let surface = window?.contentView
        #endif
        guard isActive, let controller, let surface else {
            removeHost()
            return
        }

        #if os(iOS)
        if host == nil {
            host = UIHostingController(rootView: DictationBackdropView(controller: controller))
        }
        guard let overlay = host?.view else { return }
        overlay.isOpaque = false
        overlay.backgroundColor = .clear
        overlay.isUserInteractionEnabled = isInteractive
        overlay.accessibilityElementsHidden = !isInteractive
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
        #else
        if host == nil {
            let hosting = InteractiveOverlayHostingView(rootView: DictationBackdropView(controller: controller))
            // SwiftUI's window contentView is an NSHostingView; disabling sizingOptions and using frame-based
            // sizing prevents Auto Layout conflicts from collapsing the overlay to a tiny strip at top-left.
            hosting.sizingOptions = []
            hosting.translatesAutoresizingMaskIntoConstraints = true
            hosting.autoresizingMask = [.width, .height]
            host = hosting
        }
        guard let overlay = host else { return }
        overlay.isInteractive = isInteractive
        overlay.onEscape = { [weak controller] in controller?.cancel() }
        let targetFrame = surface.bounds
        if overlay.superview !== surface {
            clearResizeObservers()
            overlay.removeFromSuperview()
            overlay.frame = targetFrame
            surface.addSubview(overlay, positioned: .above, relativeTo: nil)
            observeResize(surface: surface, window: window)
            if targetFrame.width <= 0 || targetFrame.height <= 0 {
                Task { @MainActor [weak self] in self?.syncOverlayFrame() }
            }
        } else {
            if overlay.frame != targetFrame {
                overlay.frame = targetFrame
            }
            if surface.subviews.last !== overlay {
                surface.addSubview(overlay, positioned: .above, relativeTo: nil)
            }
        }
        #endif
    }
}

#if os(iOS)
private struct DictationOverlayHost: UIViewRepresentable {
    let controller: DictationController
    let isActive: Bool
    let isInteractive: Bool
    let monitorsKeys: Bool
    func makeUIView(context: Context) -> UIView { DictationOverlayAnchor() }
    func updateUIView(_ view: UIView, context: Context) {
        (view as? DictationOverlayAnchor)?.update(controller: controller, isActive: isActive, isInteractive: isInteractive, monitorsKeys: monitorsKeys)
    }
    static func dismantleUIView(_ view: UIView, coordinator: ()) {
        (view as? DictationOverlayAnchor)?.update(controller: nil, isActive: false, isInteractive: false, monitorsKeys: false)
    }
}
#else
private struct DictationOverlayHost: NSViewRepresentable {
    let controller: DictationController
    let isActive: Bool
    let isInteractive: Bool
    let monitorsKeys: Bool
    func makeNSView(context: Context) -> NSView { DictationOverlayAnchor() }
    func updateNSView(_ view: NSView, context: Context) {
        (view as? DictationOverlayAnchor)?.update(controller: controller, isActive: isActive, isInteractive: isInteractive, monitorsKeys: monitorsKeys)
    }
    static func dismantleNSView(_ view: NSView, coordinator: ()) {
        (view as? DictationOverlayAnchor)?.update(controller: nil, isActive: false, isInteractive: false, monitorsKeys: false)
    }
}
#endif
