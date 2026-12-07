import SwiftUI

/// Scheme A: Inline Composer Morph — replaces the old full-screen dark backdrop with an
/// in-place glowing waveform & live streaming transcript inside the composer capsule.
struct DictationComposerMorph<Content: View>: View {
    @ObservedObject var controller: DictationController
    var accent: Color = Theme.brand
    var canSend = true
    @ViewBuilder let content: () -> Content

    private var holdingGesture: Bool {
        controller.isActive && controller.inputMode == .hold && !controller.isFinishing
    }

    var body: some View {
        ZStack(alignment: .bottom) {
            content()
                .opacity(controller.isActive ? 0 : 1)
                .allowsHitTesting(!controller.isActive || holdingGesture)
                .accessibilityHidden(controller.isActive)
            if controller.isActive {
                DictationInlinePanel(controller: controller, accent: accent, canSend: canSend)
                    .allowsHitTesting(!holdingGesture)
                    .transition(.opacity)
            }
        }
        .animation(.easeOut(duration: 0.16), value: controller.isActive)
    }
}

/// Applies the glowing composer border, post-insert confirmation flash, and drag-up cancel badge
/// around the composer capsule itself without dimming the conversation above.
struct DictationComposerChrome: ViewModifier {
    @ObservedObject var controller: DictationController
    var accent: Color = Theme.brand
    var cornerRadius: CGFloat = 24
    @State private var flashing = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var strokeColor: Color {
        if controller.cancelling { return Theme.danger.opacity(0.75) }
        if controller.isFinishing { return accent.opacity(0.45) }
        if controller.isActive { return accent.opacity(0.65) }
        if flashing { return accent.opacity(0.55) }
        return .clear
    }

    private var glowColor: Color {
        if controller.cancelling { return Theme.danger.opacity(0.22) }
        if controller.isActive { return accent.opacity(0.20) }
        if flashing { return accent.opacity(0.24) }
        return .clear
    }

    func body(content: Content) -> some View {
        content
            .overlay {
                RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                    .strokeBorder(strokeColor, lineWidth: controller.isActive || flashing ? 1.5 : 0)
                    .allowsHitTesting(false)
            }
            .shadow(color: glowColor, radius: controller.isActive || flashing ? 10 : 0, y: 0)
            .overlay(alignment: .top) {
                if controller.isActive && controller.inputMode == .hold && !controller.isFinishing && controller.cancelProgress > 0.12 {
                    HStack(spacing: 5) {
                        Image(systemName: "xmark")
                            .font(.system(size: 11, weight: .bold))
                        Text(controller.cancelling ? "松开取消" : "上滑取消")
                            .font(.system(size: 12, weight: .semibold))
                    }
                    .foregroundStyle(controller.cancelling ? Color.white : Theme.danger)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 5)
                    .background(
                        Capsule().fill(controller.cancelling ? Theme.danger : Theme.glassStrong)
                    )
                    .overlay(
                        Capsule().strokeBorder(controller.cancelling ? Color.clear : Theme.danger.opacity(0.32), lineWidth: 1)
                    )
                    .shadow(color: Theme.shadowInk.opacity(0.14), radius: 8, y: 3)
                    .offset(y: -38)
                    .allowsHitTesting(false)
                    .transition(.opacity.combined(with: .scale(scale: 0.94)))
                }
            }
            .onChange(of: controller.flashToken) { _, token in
                guard token > 0, !reduceMotion else { return }
                withAnimation(.easeOut(duration: 0.16)) { flashing = true }
                Task { @MainActor in
                    try? await Task.sleep(for: .milliseconds(700))
                    withAnimation(.easeOut(duration: 0.28)) { flashing = false }
                }
            }
            .animation(reduceMotion ? nil : .easeOut(duration: 0.16), value: controller.cancelling)
    }
}

extension View {
    func dictationComposerChrome(controller: DictationController, accent: Color = Theme.brand, cornerRadius: CGFloat = 24) -> some View {
        modifier(DictationComposerChrome(controller: controller, accent: accent, cornerRadius: cornerRadius))
    }
}

private struct DictationInlinePanel: View {
    @ObservedObject var controller: DictationController
    let accent: Color
    let canSend: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var pulse = false
    @State private var shimmerPhase: CGFloat = -1

    private static let barEnvelope: [Double] = (0..<DictationController.barCount).map { index in
        let t = Double(index) / Double(max(1, DictationController.barCount - 1))
        return 0.45 + 0.55 * sin(t * .pi)
    }

    private var activeColor: Color { controller.cancelling ? Theme.danger : accent }
    private var activeHiColor: Color {
        controller.cancelling
            ? Color(red: 1.0, green: 0.52, blue: 0.54)
            : Color(red: 0.22, green: 0.74, blue: 0.97)
    }
    private var nearLimit: Bool { !controller.isFinishing && controller.elapsedSeconds >= DictationController.warnSeconds }
    private var remainSeconds: Int { max(0, DictationController.maxSeconds - controller.elapsedSeconds) }

    private var showActions: Bool {
        controller.inputMode == .handsFree || controller.inputMode == .accessible
    }

    private var statusText: String {
        if controller.cancelling { return "松开取消" }
        if controller.isFinishing { return "整理定稿中" }
        if controller.waitingMic { return "等待麦克风" }
        if controller.slowConnect { return "聆听中 · 连接较慢" }
        return "聆听中"
    }

    private var hintText: String {
        if controller.cancelling { return "放手丢弃本次录音" }
        if controller.isFinishing { return "正在完成识别" }
        switch controller.inputMode {
        case .hold: return "松开填入 · 上滑取消"
        case .keyboard: return "松开填入 · Esc 取消"
        case .handsFree, .accessible:
            #if os(macOS)
            return "Esc 取消"
            #else
            return ""
            #endif
        }
    }

    private var timerText: String {
        if nearLimit { return "剩余 \(remainSeconds)s" }
        let m = controller.elapsedSeconds / 60
        let s = controller.elapsedSeconds % 60
        return String(format: "%02d:%02d", m, s)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            // 1. Status & elapsed header
            HStack(spacing: 6) {
                Circle()
                    .fill(activeColor)
                    .frame(width: 7, height: 7)
                    .opacity(controller.isFinishing || reduceMotion ? 1 : (pulse ? 0.38 : 1))
                Text(statusText)
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(activeColor)
                Text(timerText)
                    .font(.system(size: 12).monospacedDigit())
                    .foregroundStyle(nearLimit ? Theme.approval : Theme.muted)
                Spacer(minLength: 8)
                if !hintText.isEmpty {
                    Text(hintText)
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.muted)
                        .lineLimit(1)
                }
            }
            .padding(.horizontal, 4)

            // 2. Live streaming transcript preview
            ScrollViewReader { proxy in
                ScrollView(.vertical, showsIndicators: false) {
                    VStack(alignment: .leading, spacing: 0) {
                        transcriptText
                            .font(.system(size: 14))
                            .lineSpacing(3)
                            .frame(maxWidth: .infinity, alignment: .leading)
                        Color.clear.frame(height: 1).id("dictation-preview-end")
                    }
                }
                .frame(minHeight: 40, maxHeight: 104)
                .padding(.horizontal, 4)
                .onChange(of: controller.preview) { _, _ in
                    proxy.scrollTo("dictation-preview-end", anchor: .bottom)
                }
            }

            // 3. Inline waveform + hands-free actions (hidden during hold so nothing appears under the thumb)
            HStack(spacing: 8) {
                if showActions {
                    Button { controller.cancel() } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 14, weight: .semibold))
                            .foregroundStyle(Theme.foreground)
                            .frame(width: 34, height: 34)
                            .background(Theme.wash, in: Circle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("取消听写")
                }

                ZStack {
                    Capsule()
                        .fill(activeColor.opacity(controller.cancelling ? 0.14 : 0.12))
                    HStack(spacing: 2.5) {
                        ForEach(controller.levels.indices, id: \.self) { index in
                            let raw = controller.levels[index]
                            let shaped = raw * Self.barEnvelope[index]
                            let waitingBoost = !controller.micReady && !reduceMotion
                                ? (pulse ? (index.isMultiple(of: 2) ? 6.0 : 4.0) : (index.isMultiple(of: 2) ? 4.0 : 6.0))
                                : 4.0
                            let height = CGFloat(max(waitingBoost, 4 + 24 * shaped))
                            Capsule()
                                .fill(LinearGradient(colors: [activeHiColor, activeColor], startPoint: .top, endPoint: .bottom))
                                .frame(minWidth: 2, maxWidth: 3.5, minHeight: height, maxHeight: height)
                        }
                    }
                    .padding(.horizontal, 10)
                    .animation(reduceMotion ? nil : .easeOut(duration: 0.085), value: controller.levels)
                    .opacity(controller.isFinishing ? 0.25 : 1)

                    if controller.isFinishing {
                        GeometryReader { geo in
                            LinearGradient(
                                colors: [.clear, activeColor.opacity(0.28), activeHiColor.opacity(0.36), .clear],
                                startPoint: .leading,
                                endPoint: .trailing
                            )
                            .frame(width: max(60, geo.size.width * 0.55))
                            .offset(x: shimmerPhase * geo.size.width)
                        }
                        .clipShape(Capsule())
                        Text("正在整理定稿…")
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(accent)
                    }
                }
                .frame(height: 36)
                .frame(maxWidth: .infinity)
                .accessibilityHidden(true)

                if showActions {
                    Button { controller.finish(send: false) } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "checkmark")
                                .font(.system(size: 12, weight: .bold))
                            Text("填入")
                                .font(.system(size: 12.5, weight: .semibold))
                        }
                        .foregroundStyle(Theme.foreground)
                        .padding(.horizontal, 12)
                        .frame(height: 34)
                        .background(Theme.wash, in: Capsule())
                    }
                    .buttonStyle(.plain)
                    .disabled(controller.isFinishing)
                    .opacity(controller.isFinishing ? 0.45 : 1)
                    .accessibilityLabel("填入草稿")

                    if canSend {
                        Button { controller.finish(send: true) } label: {
                            Image(systemName: "arrow.up")
                                .font(.system(size: 15, weight: .semibold))
                                .foregroundStyle(Theme.primaryForeground)
                                .frame(width: 34, height: 34)
                                .background(accent, in: Circle())
                        }
                        .buttonStyle(.plain)
                        .disabled(controller.isFinishing)
                        .opacity(controller.isFinishing ? 0.45 : 1)
                        .accessibilityLabel("直接发送")
                    }
                }
            }
        }
        .padding(.vertical, 2)
        .onKeyPress(.escape) {
            controller.cancel()
            return .handled
        }
        .onAppear {
            guard !reduceMotion else { return }
            withAnimation(.easeInOut(duration: 0.95).repeatForever(autoreverses: true)) {
                pulse = true
            }
            if controller.isFinishing {
                shimmerPhase = -0.6
                withAnimation(.linear(duration: 1.25).repeatForever(autoreverses: false)) {
                    shimmerPhase = 1.2
                }
            }
        }
        .onChange(of: controller.isFinishing) { _, finishing in
            guard finishing, !reduceMotion else { shimmerPhase = -1; return }
            shimmerPhase = -0.6
            withAnimation(.linear(duration: 1.25).repeatForever(autoreverses: false)) {
                shimmerPhase = 1.2
            }
        }
    }

    private var transcriptText: Text {
        let existing = controller.existingDraft
        let live = controller.preview
        if live.isEmpty {
            let prompt = controller.waitingMic ? "请允许使用麦克风…" : "请开始说话…"
            if existing.isEmpty {
                return Text(prompt).foregroundStyle(Theme.muted)
            }
            return Text(existing).foregroundStyle(Theme.muted) + Text(" " + prompt).foregroundStyle(Theme.muted.opacity(0.75))
        }
        if existing.isEmpty {
            return Text(live).foregroundStyle(Theme.foreground)
        }
        return Text(existing).foregroundStyle(Theme.muted) + Text(live).foregroundStyle(Theme.foreground)
    }
}
