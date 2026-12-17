import SwiftUI
import NexClientKit

private struct AgentSheetFrame<Content: View>: View {
    let title: String
    @ViewBuilder let content: () -> Content

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(title).font(.title3.bold())
            content()
        }
        .padding(20)
        #if os(macOS)
        .frame(width: 420)
        #else
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .presentationDetents([.medium, .large])
        #endif
        .background { WorkspaceSurface(kind: .reading) }
    }
}

private struct AgentChip: View {
    let text: String
    let on: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Text(text).font(.system(size: 12)).lineLimit(1)
                .foregroundStyle(on ? Color.white : Theme.foreground)
                .padding(.horizontal, 10).padding(.vertical, 5)
                .background(on ? Theme.nexAgentSolid : Theme.wash, in: Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(on ? .isSelected : [])
    }
}

/// The agent's name over the first message of a reply, with its official harness badge and optional time.
struct AgentByline: View {
    let engine: CliEngine
    var ts: Int? = nil

    private var timeText: String? {
        guard let ts, ts > 0 else { return nil }
        let date = Date(timeIntervalSince1970: Double(ts) / 1000.0)
        return date.formatted(.dateTime.hour(.twoDigits(amPM: .omitted)).minute(.twoDigits))
    }

    var body: some View {
        HStack(spacing: 6) {
            AgentEngineIcon(engine: engine, tone: .idle, size: 17, showStatusDot: false)
            Text(agentName(engine)).font(.system(size: 12, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
            if let timeText {
                Text(timeText).font(.system(size: 11)).monospacedDigit().foregroundStyle(Theme.nexAgentMuted)
            }
        }
    }
}

/// Authentic hand-drawn Claude starburst with calm warm terracotta ember breathing (Option C).
private struct ClaudeEmberStarburst: View {
    let size: CGFloat
    let staticMode: Bool
    let time: TimeInterval
    @Environment(\.colorScheme) private var scheme

    private var color: Color {
        scheme == .dark ? Color(hex: 0xE28666) : Color(hex: 0xD97757)
    }

    var body: some View {
        let phase = (time / 2.2).truncatingRemainder(dividingBy: 1.0)
        let innerPhase = ((time - 0.22) / 2.2 + 10.0).truncatingRemainder(dividingBy: 1.0)
        let wave = staticMode ? 0.5 : (0.5 - 0.5 * cos(phase * 2.0 * .pi))
        let innerWave = staticMode ? 0.5 : (0.5 - 0.5 * cos(innerPhase * 2.0 * .pi))

        ZStack {
            Circle()
                .fill(RadialGradient(colors: [color.opacity(scheme == .dark ? 0.26 : 0.22), .clear], center: .center, startRadius: 0, endRadius: size * 0.68))
                .frame(width: size + 6, height: size + 6)
                .scaleEffect(staticMode ? 1.0 : (0.72 + 0.52 * wave))
                .opacity(staticMode ? 0.35 : (0.25 + 0.67 * wave))

            Circle()
                .fill(RadialGradient(colors: [color.opacity(0.14), .clear], center: .center, startRadius: 0, endRadius: size * 0.56))
                .frame(width: size + 2, height: size + 2)
                .scaleEffect(staticMode ? 1.0 : (0.72 + 0.52 * innerWave))
                .opacity(staticMode ? 0.30 : (0.25 + 0.67 * innerWave))

            Image("HarnessClaude")
                .renderingMode(.template)
                .resizable()
                .scaledToFit()
                .foregroundStyle(color)
                .frame(width: size, height: size)
                .scaleEffect(staticMode ? 1.0 : (0.91 + 0.15 * wave))
                .rotationEffect(.degrees(staticMode ? 0 : (-3.0 + 6.0 * wave)))
                .opacity(staticMode ? 0.88 : (0.74 + 0.26 * wave))
        }
        .frame(width: size, height: size)
    }
}

/// Classic ChatGPT 6-petal blossom with precision damped 60° aperture step (Option B).
private struct CodexStepBlossom: View {
    let size: CGFloat
    let staticMode: Bool
    let time: TimeInterval
    @Environment(\.colorScheme) private var scheme

    private var color: Color {
        scheme == .dark ? Color(hex: 0xECEBE6) : Color(hex: 0x171717)
    }

    private func smoothstep(_ edge0: Double, _ edge1: Double, _ x: Double) -> Double {
        let t = min(1, max(0, (x - edge0) / (edge1 - edge0)))
        return t * t * (3 - 2 * t)
    }

    private func evalStep(_ p: Double) -> (angle: Double, scale: Double, opacity: Double) {
        if staticMode { return (0, 1, 0.9) }
        if p < 0.55 {
            let t = smoothstep(0, 0.55, p)
            return (60.0 * t, 0.95 + 0.10 * t, 0.90 + 0.10 * t)
        }
        let t = smoothstep(0.55, 1.0, p)
        return (60.0, 1.05 - 0.10 * t, 1.0 - 0.10 * t)
    }

    private func evalHalo(_ p: Double) -> (scale: Double, opacity: Double) {
        if staticMode { return (1.0, 0.35) }
        if p < 0.55 {
            let t = smoothstep(0, 0.55, p)
            return (0.78 + 0.40 * t, 0.26 + 0.56 * t)
        }
        let t = smoothstep(0.55, 1.0, p)
        return (1.18 - 0.40 * t, 0.82 - 0.56 * t)
    }

    var body: some View {
        let p = (time / 2.2).truncatingRemainder(dividingBy: 1.0)
        let pInner = ((time - 0.16) / 2.2 + 10.0).truncatingRemainder(dividingBy: 1.0)
        let step = evalStep(p)
        let halo = evalHalo(p)
        let inner = evalHalo(pInner)

        ZStack {
            Circle()
                .fill(RadialGradient(colors: [color.opacity(scheme == .dark ? 0.16 : 0.12), .clear], center: .center, startRadius: 0, endRadius: size * 0.66))
                .frame(width: size + 6, height: size + 6)
                .scaleEffect(halo.scale)
                .opacity(halo.opacity)

            Circle()
                .fill(RadialGradient(colors: [Color(hex: 0x10A37F).opacity(0.14), .clear], center: .center, startRadius: 0, endRadius: size * 0.58))
                .frame(width: size + 4, height: size + 4)
                .scaleEffect(inner.scale)
                .opacity(inner.opacity)

            Image("HarnessCodex")
                .renderingMode(.template)
                .resizable()
                .scaledToFit()
                .foregroundStyle(color)
                .frame(width: size, height: size)
                .rotationEffect(.degrees(step.angle))
                .scaleEffect(step.scale)
                .opacity(step.opacity)
        }
        .frame(width: size, height: size)
    }
}

/// Canonical 4-point concave Google Gemini sparkle shape.
private struct GeminiSparkleShape: Shape {
    func path(in rect: CGRect) -> Path {
        let w = rect.width
        let h = rect.height
        let s = { (x: CGFloat, y: CGFloat) in CGPoint(x: rect.minX + x / 24.0 * w, y: rect.minY + y / 24.0 * h) }
        var p = Path()
        p.move(to: s(12, 1))
        p.addCurve(to: s(1, 12), control1: s(12, 7.075), control2: s(7.075, 12))
        p.addCurve(to: s(12, 23), control1: s(7.075, 12), control2: s(12, 16.925))
        p.addCurve(to: s(23, 12), control1: s(12, 16.925), control2: s(16.925, 12))
        p.addCurve(to: s(12, 1), control1: s(16.925, 12), control2: s(12, 7.075))
        p.closeSubpath()
        return p
    }
}

/// Google Gemini 4-point sparkle with precision damped 90° step (Option A).
private struct GeminiStepSparkle: View {
    let size: CGFloat
    let staticMode: Bool
    let time: TimeInterval
    @Environment(\.colorScheme) private var scheme

    private func smoothstep(_ edge0: Double, _ edge1: Double, _ x: Double) -> Double {
        let t = min(1, max(0, (x - edge0) / (edge1 - edge0)))
        return t * t * (3 - 2 * t)
    }

    private func evalStep(_ p: Double) -> (angle: Double, scale: Double, opacity: Double) {
        if staticMode { return (0, 1, 0.92) }
        let quad = floor(p * 4.0)
        let local = p * 4.0 - quad
        let baseAngle = quad * 90.0
        if local < 0.60 {
            let t = smoothstep(0, 0.60, local)
            return (baseAngle + 90.0 * t, 0.95 + 0.11 * t, 0.90 + 0.10 * t)
        }
        let t = smoothstep(0.60, 1.0, local)
        return (baseAngle + 90.0, 1.06 - 0.11 * t, 1.0 - 0.10 * t)
    }

    private func evalHalo(_ p: Double) -> (scale: Double, opacity: Double) {
        if staticMode { return (1.0, 0.35) }
        if p < 0.55 {
            let t = smoothstep(0, 0.55, p)
            return (0.76 + 0.46 * t, 0.26 + 0.60 * t)
        }
        let t = smoothstep(0.55, 1.0, p)
        return (1.22 - 0.46 * t, 0.86 - 0.60 * t)
    }

    var body: some View {
        let pStep = (time / 4.8).truncatingRemainder(dividingBy: 1.0)
        let pHalo = (time / 1.2).truncatingRemainder(dividingBy: 1.0)
        let pInner = ((time - 0.16) / 1.2 + 10.0).truncatingRemainder(dividingBy: 1.0)
        let step = evalStep(pStep)
        let halo = evalHalo(pHalo)
        let inner = evalHalo(pInner)

        ZStack {
            Circle()
                .fill(RadialGradient(colors: [Color(hex: scheme == .dark ? 0x6AA4FF : 0x4285F4).opacity(scheme == .dark ? 0.28 : 0.24), .clear], center: .center, startRadius: 0, endRadius: size * 0.70))
                .frame(width: size + 8, height: size + 8)
                .scaleEffect(halo.scale)
                .opacity(halo.opacity)

            Circle()
                .fill(RadialGradient(colors: [Color(hex: 0xFBBC04).opacity(0.16), .clear], center: .center, startRadius: 0, endRadius: size * 0.58))
                .frame(width: size + 4, height: size + 4)
                .scaleEffect(inner.scale)
                .opacity(inner.opacity)

            ZStack {
                Color(hex: 0x4285F4)
                RadialGradient(colors: [Color(hex: 0xEA4335).opacity(0.88), .clear], center: UnitPoint(x: 0.79, y: 0.21), startRadius: 0, endRadius: size * 0.55)
                RadialGradient(colors: [Color(hex: 0xFBBC04).opacity(0.88), .clear], center: UnitPoint(x: 0.21, y: 0.21), startRadius: 0, endRadius: size * 0.55)
                RadialGradient(colors: [Color(hex: 0x34A853).opacity(0.88), .clear], center: UnitPoint(x: 0.21, y: 0.79), startRadius: 0, endRadius: size * 0.55)
            }
            .frame(width: size, height: size)
            .clipShape(GeminiSparkleShape())
            .rotationEffect(.degrees(step.angle))
            .scaleEffect(step.scale)
            .opacity(step.opacity)
        }
        .frame(width: size, height: size)
    }
}

/// Canonical NexAgent green companion silhouette matching `nexagent-mark.svg` (512x512).
private struct NexAgentCompanionBodyShape: Shape {
    func path(in rect: CGRect) -> Path {
        let w = rect.width
        let h = rect.height
        let s = { (x: CGFloat, y: CGFloat) in CGPoint(x: rect.minX + x / 512.0 * w, y: rect.minY + y / 512.0 * h) }
        var p = Path()
        p.move(to: s(64, 267))
        p.addCurve(to: s(249, 78), control1: s(64, 153), control2: s(138, 78))
        p.addCurve(to: s(360, 111), control1: s(291, 78), control2: s(330, 91))
        p.addCurve(to: s(419, 64), control1: s(382, 104), control2: s(402, 85))
        p.addCurve(to: s(413, 166), control1: s(430, 100), control2: s(427, 138))
        p.addCurve(to: s(448, 271), control1: s(438, 194), control2: s(450, 230))
        p.addCurve(to: s(257, 440), control1: s(444, 378), control2: s(367, 440))
        p.addCurve(to: s(64, 267), control1: s(143, 440), control2: s(64, 382))
        p.closeSubpath()
        return p
    }
}

/// NexAgent default / ZCode companion with attentive blink and subtle thinking glance (Option A).
private struct NexAgentCompanionThinking: View {
    let size: CGFloat
    let staticMode: Bool
    let time: TimeInterval
    @Environment(\.colorScheme) private var scheme

    private func smoothstep(_ edge0: Double, _ edge1: Double, _ x: Double) -> Double {
        let t = min(1, max(0, (x - edge0) / (edge1 - edge0)))
        return t * t * (3 - 2 * t)
    }

    private func evalEyes(_ p: Double) -> (dx: Double, scaleY: Double) {
        if staticMode { return (0, 1) }
        var scaleY = 1.0
        if p >= 0.28 && p < 0.33 {
            scaleY = 1.0 - 0.88 * smoothstep(0.28, 0.33, p)
        } else if p >= 0.33 && p < 0.38 {
            scaleY = 0.12 + 0.88 * smoothstep(0.33, 0.38, p)
        }
        var dx = 0.0
        if p >= 0.55 && p < 0.68 {
            dx = 18.0 * smoothstep(0.55, 0.68, p)
        } else if p >= 0.68 && p < 0.82 {
            dx = 18.0 - 32.0 * smoothstep(0.68, 0.82, p)
        } else if p >= 0.82 && p < 0.94 {
            dx = -14.0 + 14.0 * smoothstep(0.82, 0.94, p)
        }
        return (dx / 512.0 * size, scaleY)
    }

    var body: some View {
        let pBody = (time / 2.6).truncatingRemainder(dividingBy: 1.0)
        let pInner = ((time - 0.22) / 2.6 + 10.0).truncatingRemainder(dividingBy: 1.0)
        let pEyes = (time / 3.2).truncatingRemainder(dividingBy: 1.0)
        let wave = staticMode ? 0.5 : (0.5 - 0.5 * cos(pBody * 2.0 * .pi))
        let innerWave = staticMode ? 0.5 : (0.5 - 0.5 * cos(pInner * 2.0 * .pi))
        let eyes = evalEyes(pEyes)
        let haloColor = scheme == .dark ? Color(hex: 0x4ADE80) : Color(hex: 0x0E7A5F)

        ZStack {
            Circle()
                .fill(RadialGradient(colors: [haloColor.opacity(scheme == .dark ? 0.22 : 0.20), .clear], center: .center, startRadius: 0, endRadius: size * 0.68))
                .frame(width: size + 8, height: size + 8)
                .scaleEffect(staticMode ? 1.0 : (0.78 + 0.44 * wave))
                .opacity(staticMode ? 0.35 : (0.24 + 0.58 * wave))

            Circle()
                .fill(RadialGradient(colors: [Color(hex: 0x38BA72).opacity(0.14), .clear], center: .center, startRadius: 0, endRadius: size * 0.58))
                .frame(width: size + 4, height: size + 4)
                .scaleEffect(staticMode ? 1.0 : (0.78 + 0.44 * innerWave))
                .opacity(staticMode ? 0.30 : (0.24 + 0.58 * innerWave))

            ZStack {
                NexAgentCompanionBodyShape()
                    .fill(LinearGradient(colors: [Color(hex: 0x38BA72), Color(hex: 0x097246)], startPoint: UnitPoint(x: 0.29, y: 0.17), endPoint: UnitPoint(x: 0.68, y: 0.85)))
                HStack(spacing: size * (68.0 / 512.0)) {
                    Capsule(style: .continuous)
                        .fill(Color(hex: 0xF4FFF6))
                        .frame(width: max(1.6, size * (43.0 / 512.0)), height: max(3.2, size * (82.0 / 512.0)))
                    Capsule(style: .continuous)
                        .fill(Color(hex: 0xF4FFF6))
                        .frame(width: max(1.6, size * (43.0 / 512.0)), height: max(3.2, size * (82.0 / 512.0)))
                }
                .scaleEffect(x: 1.0, y: eyes.scaleY)
                .offset(x: size * (-4.5 / 512.0) + eyes.dx, y: size * (-3.0 / 512.0))
            }
            .frame(width: size, height: size)
            .scaleEffect(staticMode ? 1.0 : (0.96 + 0.07 * wave))
            .offset(y: staticMode ? 0 : (0.8 - 2.4 * wave))
        }
        .frame(width: size, height: size)
    }
}

/// Style 1: soft luminance shimmer sweep with clean two-phase non-overlapping swap.
private struct LiveWorkingCommandText: View {
    let text: String
    var mutedColor: Color = Theme.nexAgentMuted
    var inkColor: Color = Theme.nexAgentInk
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.isEnabled) private var isEnabled
    @Environment(\.scenePhase) private var scenePhase
    @State private var displayedText: String
    @State private var swapOpacity: Double = 1.0
    @State private var swapOffsetY: CGFloat = 0
    @State private var swapTask: Task<Void, Never>?

    init(text: String, mutedColor: Color = Theme.nexAgentMuted, inkColor: Color = Theme.nexAgentInk) {
        self.text = text
        self.mutedColor = mutedColor
        self.inkColor = inkColor
        _displayedText = State(initialValue: text)
    }

    var body: some View {
        Group {
            if reduceMotion || !isEnabled || scenePhase != .active {
                Text(displayedText)
                    .font(.system(size: 13, weight: .regular))
                    .foregroundStyle(mutedColor)
                    .lineLimit(1)
            } else {
                TimelineView(.animation(minimumInterval: 1.0 / 20.0)) { context in
                    let p = (context.date.timeIntervalSinceReferenceDate / 2.4).truncatingRemainder(dividingBy: 1.0)
                    let center = -0.35 + p * 1.70
                    let base = mutedColor.opacity(0.88)
                    let peak = inkColor
                    Text(displayedText)
                        .font(.system(size: 13, weight: .regular))
                        .lineLimit(1)
                        .foregroundStyle(
                            LinearGradient(
                                stops: [
                                    .init(color: base, location: max(0, center - 0.24)),
                                    .init(color: peak, location: min(1, max(0, center))),
                                    .init(color: base, location: min(1, center + 0.24)),
                                ],
                                startPoint: .leading,
                                endPoint: .trailing
                            )
                        )
                }
            }
        }
        .opacity(swapOpacity)
        .offset(y: swapOffsetY)
        .padding(.trailing, 18)
        .mask {
            GeometryReader { geo in
                let fadeFraction = geo.size.width > 0 ? min(0.18, 20.0 / geo.size.width) : 0.12
                LinearGradient(
                    stops: [
                        .init(color: .black, location: 0),
                        .init(color: .black, location: max(0, 1 - fadeFraction)),
                        .init(color: .clear, location: 1),
                    ],
                    startPoint: .leading,
                    endPoint: .trailing
                )
            }
        }
        .onChange(of: text) { _, next in
            swapTask?.cancel()
            if reduceMotion || next.hasPrefix(displayedText) {
                displayedText = next
                swapOpacity = 1.0
                swapOffsetY = 0
                return
            }
            swapTask = Task { @MainActor in
                withAnimation(.easeIn(duration: 0.11)) {
                    swapOpacity = 0
                    swapOffsetY = -4
                }
                try? await Task.sleep(for: .milliseconds(115))
                guard !Task.isCancelled else { return }
                displayedText = next
                swapOpacity = 0
                swapOffsetY = 5
                withAnimation(.easeOut(duration: 0.18)) {
                    swapOpacity = 1
                    swapOffsetY = 0
                }
            }
        }
        .onDisappear { swapTask?.cancel() }
    }
}

/// The agent is working on the turn: Claude uses authentic hand-drawn starburst with warm ember breathing;
/// Codex uses classic ChatGPT blossom with damped 60° step; Antigravity uses Gemini sparkle with damped 90° step;
/// ZCode and default engines use the NexAgent companion with attentive blink and subtle thinking glance.
struct AgentWorkingRow: View {
    let engine: CliEngine
    let label: String
    var byline = false
    var preview: String? = nil
    var openDetails: (() -> Void)? = nil
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.isEnabled) private var isEnabled
    @Environment(\.scenePhase) private var scenePhase

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            if byline { AgentByline(engine: engine) }
            if let preview {
                MarkdownText(source: preview, fontSize: 14, pending: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            // Keep the animation in the same view when details become available.
            Button { openDetails?() } label: { indicator }
                .buttonStyle(.plain)
                .allowsHitTesting(openDetails != nil)
                .accessibilityRemoveTraits(openDetails == nil ? .isButton : [])
                .accessibilityLabel(openDetails == nil ? label : label + "，执行详情")
                .help(openDetails == nil ? label : "执行详情")
        }
    }

    private var indicator: some View {
        let paused = reduceMotion || !isEnabled || scenePhase != .active
        return HStack(spacing: 9) {
            if engine == .claude {
                if paused {
                    ClaudeEmberStarburst(size: 22, staticMode: true, time: 0)
                } else {
                    TimelineView(.animation(minimumInterval: 1.0 / 24.0)) { context in
                        ClaudeEmberStarburst(size: 22, staticMode: false, time: context.date.timeIntervalSinceReferenceDate)
                    }
                }
            } else if engine == .codex {
                if paused {
                    CodexStepBlossom(size: 21, staticMode: true, time: 0)
                } else {
                    TimelineView(.animation(minimumInterval: 1.0 / 24.0)) { context in
                        CodexStepBlossom(size: 21, staticMode: false, time: context.date.timeIntervalSinceReferenceDate)
                    }
                }
            } else if engine == .agy {
                if paused {
                    GeminiStepSparkle(size: 22, staticMode: true, time: 0)
                } else {
                    TimelineView(.animation(minimumInterval: 1.0 / 24.0)) { context in
                        GeminiStepSparkle(size: 22, staticMode: false, time: context.date.timeIntervalSinceReferenceDate)
                    }
                }
            } else {
                if paused {
                    NexAgentCompanionThinking(size: 23, staticMode: true, time: 0)
                } else {
                    TimelineView(.animation(minimumInterval: 1.0 / 24.0)) { context in
                        NexAgentCompanionThinking(size: 23, staticMode: false, time: context.date.timeIntervalSinceReferenceDate)
                    }
                }
            }
            LiveWorkingCommandText(text: label)
        }
        .padding(.vertical, 5)
        .padding(.horizontal, 2)
        .contentShape(Rectangle())
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(label)
    }
}

/// NexBot blue companion with attentive blink and subtle thinking glance (Option A).
private struct NexBotCompanionThinking: View {
    let size: CGFloat
    let staticMode: Bool
    let time: TimeInterval
    @Environment(\.colorScheme) private var scheme

    private func smoothstep(_ edge0: Double, _ edge1: Double, _ x: Double) -> Double {
        let t = min(1, max(0, (x - edge0) / (edge1 - edge0)))
        return t * t * (3 - 2 * t)
    }

    private func evalEyes(_ p: Double) -> (dx: Double, scaleY: Double) {
        if staticMode { return (0, 1) }
        var scaleY = 1.0
        if p >= 0.28 && p < 0.33 {
            scaleY = 1.0 - 0.88 * smoothstep(0.28, 0.33, p)
        } else if p >= 0.33 && p < 0.38 {
            scaleY = 0.12 + 0.88 * smoothstep(0.33, 0.38, p)
        }
        var dx = 0.0
        if p >= 0.55 && p < 0.68 {
            dx = 18.0 * smoothstep(0.55, 0.68, p)
        } else if p >= 0.68 && p < 0.82 {
            dx = 18.0 - 32.0 * smoothstep(0.68, 0.82, p)
        } else if p >= 0.82 && p < 0.94 {
            dx = -14.0 + 14.0 * smoothstep(0.82, 0.94, p)
        }
        return (dx / 512.0 * size, scaleY)
    }

    var body: some View {
        let pBody = (time / 2.6).truncatingRemainder(dividingBy: 1.0)
        let pInner = ((time - 0.22) / 2.6 + 10.0).truncatingRemainder(dividingBy: 1.0)
        let pEyes = (time / 3.2).truncatingRemainder(dividingBy: 1.0)
        let wave = staticMode ? 0.5 : (0.5 - 0.5 * cos(pBody * 2.0 * .pi))
        let innerWave = staticMode ? 0.5 : (0.5 - 0.5 * cos(pInner * 2.0 * .pi))
        let eyes = evalEyes(pEyes)
        let haloColor = scheme == .dark ? Color(hex: 0x6B9AFF) : Color(hex: 0x306CFF)

        ZStack {
            Circle()
                .fill(RadialGradient(colors: [haloColor.opacity(scheme == .dark ? 0.30 : 0.24), .clear], center: .center, startRadius: 0, endRadius: size * 0.68))
                .frame(width: size + 8, height: size + 8)
                .scaleEffect(staticMode ? 1.0 : (0.78 + 0.44 * wave))
                .opacity(staticMode ? 0.35 : (0.24 + 0.60 * wave))

            Circle()
                .fill(RadialGradient(colors: [Color(hex: 0x5285FF).opacity(0.16), .clear], center: .center, startRadius: 0, endRadius: size * 0.58))
                .frame(width: size + 4, height: size + 4)
                .scaleEffect(staticMode ? 1.0 : (0.78 + 0.44 * innerWave))
                .opacity(staticMode ? 0.30 : (0.24 + 0.60 * innerWave))

            ZStack {
                NexAgentCompanionBodyShape()
                    .fill(LinearGradient(colors: [Color(hex: 0x5285FF), Color(hex: 0x2859DC)], startPoint: UnitPoint(x: 0.29, y: 0.17), endPoint: UnitPoint(x: 0.68, y: 0.85)))
                HStack(spacing: size * (68.0 / 512.0)) {
                    Capsule(style: .continuous)
                        .fill(Color(hex: 0xF2F6FF))
                        .frame(width: max(1.6, size * (43.0 / 512.0)), height: max(3.2, size * (82.0 / 512.0)))
                    Capsule(style: .continuous)
                        .fill(Color(hex: 0xF2F6FF))
                        .frame(width: max(1.6, size * (43.0 / 512.0)), height: max(3.2, size * (82.0 / 512.0)))
                }
                .scaleEffect(x: 1.0, y: eyes.scaleY)
                .offset(x: size * (-4.5 / 512.0) + eyes.dx, y: size * (-3.0 / 512.0))
            }
            .frame(width: size, height: size)
            .scaleEffect(staticMode ? 1.0 : (0.96 + 0.07 * wave))
            .offset(y: staticMode ? 0 : (0.8 - 2.4 * wave))
        }
        .frame(width: size, height: size)
    }
}

/// NexBot chat thinking row (Option A): attentive blue companion + Style 1 shimmer status text.
struct NexBotThinkingRow: View {
    let name: String
    let phrase: String
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.isEnabled) private var isEnabled
    @Environment(\.scenePhase) private var scenePhase

    var body: some View {
        HStack(spacing: 10) {
            if reduceMotion || !isEnabled || scenePhase != .active {
                NexBotCompanionThinking(size: 24, staticMode: true, time: 0)
            } else {
                TimelineView(.animation(minimumInterval: 1.0 / 24.0)) { context in
                    NexBotCompanionThinking(size: 24, staticMode: false, time: context.date.timeIntervalSinceReferenceDate)
                }
            }
            if !phrase.isEmpty {
                LiveWorkingCommandText(text: phrase, mutedColor: Theme.muted, inkColor: Theme.foreground)
            }
        }
        .padding(.vertical, 6)
        .padding(.horizontal, 2)
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(phrase.isEmpty ? "\(name) 正在处理消息" : "\(name) \(phrase)")
    }
}

/// The user's message, as the transcript shows one.
struct AgentEchoBubble: View {
    let text: String
    var messageID: String? = nil
    var localImages: [CliImageUpload] = []
    let loadImage: (String) async throws -> Data
    var loadOriginalImage: ((String) async throws -> (data: Data, contentType: String?))? = nil
    var loadVideo: ((String, String) async throws -> (url: URL, contentType: String?))? = nil

    var body: some View {
        HStack {
            Spacer(minLength: 40)
            AgentImageMessage(text: text, messageID: messageID, localImages: localImages, load: loadImage, loadOriginal: loadOriginalImage, loadVideo: loadVideo)
        }
    }
}

/// 交给助手: hands the session's record to one of the person's assistants.
struct AgentForkSheet: View {
    let model: CliAgentsModel
    let workspace: WorkspaceStore
    let session: CliSession
    var itemId: String? = nil
    let done: (CliForkResult) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var botId = ""
    @State private var busy = false
    @State private var error = ""

    var body: some View {
        let title = itemId == nil ? "交给助手" : "分支到新聊天"
        AgentSheetFrame(title: title) {
            Text(CliSessions.title(session)).font(.system(size: 13)).foregroundStyle(Theme.muted).lineLimit(2)
            OutlineFlow {
                ForEach(workspace.bots, id: \.id) { bot in AgentChip(text: bot.name, on: bot.id == botId) { botId = bot.id } }
            }
            if !error.isEmpty { Text(error).font(.footnote).foregroundStyle(Theme.danger) }
            HStack {
                Spacer()
                Button("取消") { dismiss() }.buttonStyle(.bordered)
                Button(busy ? "正在创建…" : title) { Task { await fork() } }
                    .buttonStyle(.borderedProminent).tint(Theme.nexAgentSolid).disabled(busy || botId.isEmpty)
            }
        }
        .onAppear {
            if botId.isEmpty { botId = workspace.selectedBotID.flatMap { workspace.bot($0) }?.id ?? workspace.bots.first?.id ?? "" }
        }
    }

    private func fork() async {
        busy = true; error = ""
        do {
            let result = try await model.fork(session.key, botId: botId, itemId: itemId)
            done(result)
        } catch {
            self.error = itemId == nil ? CliAgentsModel.forkErrorText(error)
                : CoreError.wrap(error).code == "not_found" ? "找不到这条回复" : CliErrorText.text(for: error, fallback: "没能创建分支")
        }
        busy = false
    }
}

/// 自动处理设置: what Core does for sessions on its own.
struct AgentSupervisionSheet: View {
    let model: CliAgentsModel
    @Environment(\.dismiss) private var dismiss
    @State private var loading = true
    @State private var error = ""

    var body: some View {
        AgentSheetFrame(title: "自动处理设置") {
            if let value = model.supervision {
                toggle("临时错误后自动继续", value.settings.transientRetry) { try await model.setSupervision(transientRetry: $0) }
                toggle("额度恢复后继续", value.settings.usageLimit) { try await model.setSupervision(usageLimit: $0) }
                toggle("唤醒", value.settings.wakeup) { try await model.setSupervision(wakeup: $0) }
                toggle("自动分类结果", value.settings.triage) { try await model.setSupervision(triage: $0) }
                toggle("自动决定下一步", value.settings.decide) { try await model.setSupervision(decide: $0) }
                toggle("结果就绪时唤醒", value.settings.wake) { try await model.setSupervision(wake: $0) }
                if value.pending > 0 { Text("\(value.pending) 项待执行").font(.footnote).foregroundStyle(Theme.muted) }
                if value.overrides > 0 { Text("\(value.overrides) 个目录单独设置").font(.footnote).foregroundStyle(Theme.muted) }
            } else if loading {
                Text("正在读取…").font(.footnote).foregroundStyle(Theme.muted)
            } else {
                Button("重试") { Task { await load() } }.buttonStyle(.bordered)
            }
            if !error.isEmpty { Text(error).font(.footnote).foregroundStyle(Theme.danger) }
            HStack { Spacer(); Button("完成") { dismiss() }.buttonStyle(.borderedProminent).tint(Theme.nexAgentSolid) }
        }
        .task { await load() }
    }

    private func load() async {
        loading = true
        await model.loadSupervision()
        loading = false
    }

    private func toggle(_ title: String, _ on: Bool, save: @escaping (Bool) async throws -> Void) -> some View {
        Toggle(title, isOn: Binding(get: { on }, set: { next in
            error = ""
            Task { do { try await save(next) } catch { self.error = CliErrorText.text(for: error, fallback: "没能保存") } }
        }))
    }
}
