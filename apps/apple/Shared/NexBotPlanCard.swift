import SwiftUI
import NexClientKit

/// Tone-styled task plan card for NexBot (docs/plans/2026-12-16-tone-ui-redesign.md §4.2).
/// Waiting plans show the full step list with 拒绝 / 批准; running plans tick through the same card
/// with a live timer, comet step ring and 停止; finished plans fold into one summary line that expands on tap.
struct NexBotPlanCard: View {
    let plan: NexBotPlan
    var onDecide: (@MainActor (Bool) async throws -> Void)? = nil
    var onStop: (@MainActor () async throws -> Void)? = nil
    var onError: ((String) -> Void)? = nil

    var body: some View {
        Group {
            switch plan.status {
            case .waiting:
                WaitingPlanCard(plan: plan, onDecide: onDecide, onError: onError)
            case .running:
                RunningPlanCard(plan: plan, onStop: onStop, onError: onError)
            case .done, .stopped, .rejected, .failed:
                EndedPlanCard(plan: plan)
            }
        }
        .frame(maxWidth: 540, alignment: .leading)
    }
}

private enum PlanPalette {
    static let doneFill = Theme.done
    static let onDone = Theme.onDone
    static let inkPrimary = Theme.ink
    static let onInkPrimary = Theme.onInk
    static let summaryBackground = Theme.assistantBubble
    static let cardBackground = Theme.card
    static let stoppedMark = Theme.dynamic(light: 0x504F4A, dark: 0xB3B1A9, lightAlpha: 0.70, darkAlpha: 0.70)
}

// MARK: - Waiting

private struct WaitingPlanCard: View {
    let plan: NexBotPlan
    let onDecide: (@MainActor (Bool) async throws -> Void)?
    let onError: ((String) -> Void)?
    @State private var deciding: Bool? = nil // true = allow, false = reject
    @State private var localError: String?

    var body: some View {
        PlanCardShell(
            title: plan.title,
            timer: nil,
            statusText: "等你批准",
            statusColor: Theme.brandInk,
            statusWeight: .medium,
            steps: plan.steps
        ) {
            VStack(alignment: .leading, spacing: 6) {
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 8) {
                        noteLabel
                        Spacer(minLength: 8)
                        actionButtons
                    }
                    VStack(alignment: .leading, spacing: 10) {
                        noteLabel
                        HStack(spacing: 8) {
                            Spacer(minLength: 0)
                            actionButtons
                        }
                    }
                }
                if let localError {
                    Text(localError)
                        .font(Theme.font(12))
                        .foregroundStyle(Theme.danger)
                        .textSelection(.enabled)
                }
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("nexbot-plan-waiting")
    }

    private var noteLabel: some View {
        HStack(spacing: 6) {
            Image(systemName: "checkmark.shield")
                .font(.system(size: 13))
            Text(plan.note ?? "批准后才会开始执行")
                .font(Theme.font(13))
                .fixedSize(horizontal: false, vertical: true)
        }
        .foregroundStyle(Theme.muted)
    }

    private var actionButtons: some View {
        HStack(spacing: 8) {
            Button { decide(false) } label: {
                Text(deciding == false ? "正在拒绝…" : "拒绝")
                    .font(Theme.font(13, weight: .medium))
                    .foregroundStyle(Theme.muted)
                    .padding(.horizontal, 12)
                    .frame(height: 32)
                    .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
            }
            .buttonStyle(TonePressStyle(.button, expandTarget: true))
            .disabled(deciding != nil || onDecide == nil)

            Button { decide(true) } label: {
                Text(deciding == true ? "正在批准…" : "批准")
                    .font(Theme.font(13, weight: .semibold))
                    .foregroundStyle(PlanPalette.onInkPrimary)
                    .padding(.horizontal, 14)
                    .frame(height: 32)
                    .background(PlanPalette.inkPrimary, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                    .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
            }
            .buttonStyle(TonePressStyle(.button, expandTarget: true))
            .disabled(deciding != nil || onDecide == nil)
        }
        .opacity(deciding != nil ? 0.65 : 1)
        .chatFeedback(.confirmation, trigger: deciding != nil) { _, started in started }
    }

    private func decide(_ allow: Bool) {
        guard deciding == nil, let onDecide else { return }
        deciding = allow
        localError = nil
        Task {
            defer { deciding = nil }
            do {
                try await onDecide(allow)
            } catch {
                let text = CoreError.wrap(error).message
                localError = text.isEmpty ? "操作失败" : text
                onError?(localError ?? "操作失败")
            }
        }
    }
}

// MARK: - Running

private struct RunningPlanCard: View {
    let plan: NexBotPlan
    let onStop: (@MainActor () async throws -> Void)?
    let onError: ((String) -> Void)?
    @State private var stopping = false
    @State private var localError: String?

    var body: some View {
        TimelineView(.periodic(from: .now, by: 1)) { context in
            let elapsedMs = plan.startedAtMs > 0
                ? max(0, context.date.timeIntervalSince1970 * 1000 - plan.startedAtMs)
                : 0
            let timerText = plan.startedAtMs > 0 ? NexBotPlan.formatElapsed(milliseconds: elapsedMs) : nil
            PlanCardShell(
                title: plan.title,
                timer: timerText,
                statusText: "运行中",
                statusColor: Theme.muted,
                statusWeight: .regular,
                steps: plan.steps
            ) {
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 8) {
                        Text("第 \(plan.currentStepNumber) / \(plan.steps.count) 步")
                            .font(Theme.font(13).monospacedDigit())
                            .foregroundStyle(Theme.muted)
                            .contentTransition(.numericText())
                        Spacer(minLength: 8)
                        Button { stop() } label: {
                            HStack(spacing: 7) {
                                RoundedRectangle(cornerRadius: 2, style: .continuous)
                                    .fill(Theme.foreground)
                                    .frame(width: 9, height: 9)
                                Text(stopping ? "正在停止…" : "停止")
                                    .font(Theme.font(13, weight: .medium))
                                    .foregroundStyle(Theme.foreground)
                            }
                            .padding(.horizontal, 12)
                            .frame(height: 32)
                            .background(Color.clear, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.borderStrong, lineWidth: 0.75))
                            .contentShape(Rectangle())
                        }
                        .chatPress()
                        .disabled(stopping || onStop == nil)
                        .opacity(stopping ? 0.65 : 1)
                    }
                    if let localError {
                        Text(localError)
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.danger)
                            .textSelection(.enabled)
                    }
                }
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("nexbot-plan-running")
    }

    private func stop() {
        guard !stopping, let onStop else { return }
        stopping = true
        localError = nil
        Task {
            do {
                try await onStop()
            } catch {
                stopping = false
                let text = CoreError.wrap(error).message
                localError = text.isEmpty ? "停止失败" : text
                onError?(localError ?? "停止失败")
            }
        }
    }
}

// MARK: - Ended (folded into one result line, expandable)

private struct EndedPlanCard: View {
    let plan: NexBotPlan
    @State private var open = false

    private var duration: String? {
        guard plan.status != .rejected, let ended = plan.endedAtMs, plan.startedAtMs > 0 else { return nil }
        return NexBotPlan.formatElapsed(milliseconds: max(0, ended - plan.startedAtMs))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Button {
                withAnimation(.easeOut(duration: 0.18)) { open.toggle() }
            } label: {
                HStack(spacing: 10) {
                    summaryMark
                    Text(plan.endedSummaryLine)
                        .font(Theme.font(14))
                        .foregroundStyle(Theme.foreground.opacity(0.86))
                        .lineLimit(1)
                        .truncationMode(.tail)
                    Spacer(minLength: 6)
                    HStack(spacing: 3) {
                        Text("\(plan.steps.count) 步")
                            .monospacedDigit()
                        Image(systemName: "chevron.down")
                            .font(.system(size: 11, weight: .medium))
                            .rotationEffect(.degrees(open ? 180 : 0))
                    }
                    .font(Theme.font(13))
                    .foregroundStyle(Theme.muted)
                }
                .padding(.leading, 10)
                .padding(.trailing, 12)
                .padding(.vertical, 8)
                .frame(maxWidth: .infinity, minHeight: 42, alignment: .leading)
                .background(PlanPalette.summaryBackground, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                .contentShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
            }
            .chatPress(.row)
            .accessibilityValue(open ? "已展开" : "已收起")

            if open {
                PlanCardShell(
                    title: plan.title,
                    timer: duration,
                    statusText: plan.status.label,
                    statusColor: plan.status == .failed ? Theme.danger : Theme.foreground.opacity(0.78),
                    statusWeight: .regular,
                    steps: plan.steps
                ) {
                    EmptyView()
                }
            }
        }
    }

    private var summaryMark: some View {
        let fill: Color = switch plan.status {
        case .done: PlanPalette.doneFill
        case .failed: Theme.danger
        case .rejected, .stopped, .waiting, .running: PlanPalette.stoppedMark
        }
        return ZStack {
            Circle().fill(fill)
            switch plan.status {
            case .done:
                Image(systemName: "checkmark")
                    .font(.system(size: 10.5, weight: .bold))
                    .foregroundStyle(PlanPalette.onDone)
            case .rejected:
                Image(systemName: "xmark")
                    .font(.system(size: 10.5, weight: .bold))
                    .foregroundStyle(PlanPalette.onDone)
            case .failed:
                RoundedRectangle(cornerRadius: 1.5, style: .continuous)
                    .fill(Color.white)
                    .frame(width: 7, height: 7)
            default:
                RoundedRectangle(cornerRadius: 1.5, style: .continuous)
                    .fill(PlanPalette.onDone)
                    .frame(width: 7, height: 7)
            }
        }
        .frame(width: 22, height: 22)
        .accessibilityHidden(true)
    }
}

// MARK: - Shared shell & step marks

private struct PlanCardShell<Footer: View>: View {
    let title: String
    let timer: String?
    let statusText: String
    let statusColor: Color
    let statusWeight: Font.Weight
    let steps: [NexBotPlanStep]
    @ViewBuilder let footer: () -> Footer

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: "checklist")
                    .font(.system(size: 14, weight: .medium))
                    .foregroundStyle(Theme.muted)
                    .accessibilityHidden(true)
                Text(title)
                    .font(Theme.font(15, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
                    .lineLimit(1)
                Spacer(minLength: 8)
                HStack(spacing: 10) {
                    if let timer {
                        Text(timer)
                            .font(Theme.font(13).monospacedDigit())
                            .foregroundStyle(Theme.muted)
                    }
                    Text(statusText)
                        .font(Theme.font(13, weight: statusWeight))
                        .foregroundStyle(statusColor)
                }
            }
            .padding(.horizontal, 16)
            .padding(.top, 14)
            .padding(.bottom, 8)

            VStack(alignment: .leading, spacing: 2) {
                ForEach(Array(steps.enumerated()), id: \.offset) { index, step in
                    PlanStepRow(step: step, index: index)
                }
            }
            .padding(.horizontal, 8)
            .padding(.bottom, 8)

            if Footer.self != EmptyView.self {
                Divider().overlay(Theme.border)
                footer()
                    .padding(.leading, 16)
                    .padding(.trailing, 12)
                    .padding(.vertical, 10)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous), fill: PlanPalette.cardBackground)
    }
}

private struct PlanStepRow: View {
    let step: NexBotPlanStep
    let index: Int

    private var titleColor: Color {
        switch step.state {
        case .todo, .stopped: Theme.muted
        case .done, .running, .failed: Theme.foreground
        }
    }

    var body: some View {
        HStack(alignment: .top, spacing: 12) {
            PlanStepMark(state: step.state, number: index + 1)
                .padding(.top, 1)
            VStack(alignment: .leading, spacing: 2) {
                Text(step.title)
                    .font(Theme.font(14))
                    .foregroundStyle(titleColor)
                    .fixedSize(horizontal: false, vertical: true)
                if let detail = step.detail {
                    Text(detail)
                        .font(Theme.font(13))
                        .foregroundStyle(Theme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            if let note = step.note {
                Text(note)
                    .font(Theme.font(13))
                    .foregroundStyle(Theme.muted)
                    .multilineTextAlignment(.trailing)
                    .frame(maxWidth: 180, alignment: .trailing)
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
        .accessibilityElement(children: .combine)
        .accessibilityLabel("\(step.title)，\(step.state.label)")
    }
}

private struct PlanStepMark: View {
    let state: PlanStepState
    let number: Int
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        ZStack {
            switch state {
            case .done:
                Circle().fill(PlanPalette.doneFill)
                Image(systemName: "checkmark")
                    .font(.system(size: 10.5, weight: .bold))
                    .foregroundStyle(PlanPalette.onDone)
            case .running:
                cometRing
                Text("\(number)")
                    .font(Theme.font(11, weight: .semibold).monospacedDigit())
                    .foregroundStyle(Theme.foreground)
            case .todo:
                Circle()
                    .strokeBorder(Theme.muted.opacity(0.65), style: StrokeStyle(lineWidth: 1.5, dash: [3, 2.5]))
            case .failed:
                Circle().fill(Theme.danger)
                Image(systemName: "xmark")
                    .font(.system(size: 10.5, weight: .bold))
                    .foregroundStyle(Color.white)
            case .stopped:
                Circle()
                    .strokeBorder(Theme.muted.opacity(0.65), lineWidth: 1.5)
                RoundedRectangle(cornerRadius: 1.5, style: .continuous)
                    .fill(Theme.muted)
                    .frame(width: 7, height: 7)
            }
        }
        .frame(width: 22, height: 22)
        .accessibilityHidden(true)
    }

    @ViewBuilder private var cometRing: some View {
        if reduceMotion {
            Circle()
                .strokeBorder(Theme.foreground.opacity(0.5), lineWidth: 2)
        } else {
            #if os(iOS)
            PhoneCometRing()
            #else
            TimelineView(.animation) { context in
                let angle = context.date.timeIntervalSinceReferenceDate.truncatingRemainder(dividingBy: 1.1) / 1.1 * 360
                ZStack {
                    Circle().strokeBorder(Theme.foreground.opacity(0.08), lineWidth: 2)
                    Circle()
                        .strokeBorder(
                            AngularGradient(
                                stops: [
                                    .init(color: .clear, location: 0.0),
                                    .init(color: .clear, location: 0.22),
                                    .init(color: Theme.foreground.opacity(0.32), location: 0.70),
                                    .init(color: Theme.foreground, location: 1.0),
                                ],
                                center: .center
                            ),
                            lineWidth: 2
                        )
                        .rotationEffect(.degrees(angle))
                }
            }
            #endif
        }
    }
}

#if os(iOS)
/// The running step's comet ring, turned by the render server.
private struct PhoneCometRing: View {
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        let size: CGFloat = 22
        let ink = UIColor(Theme.foreground).resolvedColor(with: UITraitCollection(userInterfaceStyle: scheme == .dark ? .dark : .light))
        ZStack {
            Circle().strokeBorder(Theme.foreground.opacity(0.08), lineWidth: 2)
            PhoneLoopArtwork(id: "comet:\(scheme == .dark)", size: size) {
                let box = CGRect(x: 0, y: 0, width: size, height: size)
                let comet = CAGradientLayer()
                comet.type = .conic
                comet.bounds = box
                comet.startPoint = CGPoint(x: 0.5, y: 0.5)
                comet.endPoint = CGPoint(x: 1, y: 0.5)
                comet.colors = [0, 0, 0.32, 1].map { ink.withAlphaComponent($0).cgColor }
                comet.locations = [0, 0.22, 0.70, 1]
                let ring = CAShapeLayer()
                ring.frame = box
                ring.path = UIBezierPath(ovalIn: box.insetBy(dx: 1, dy: 1)).cgPath
                ring.fillColor = nil
                ring.strokeColor = UIColor.black.cgColor
                ring.lineWidth = 2
                comet.mask = ring
                return [PhoneLoopArtwork.Track(layer: comet, period: 1.1) { .init(angle: $0 / 1.1 * 360) }]
            }
        }
    }
}
#endif
