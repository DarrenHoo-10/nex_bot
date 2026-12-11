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

/// Official-inspired 3-layer morphing Claude starburst (gather → 6-point spark → 60° spring bloom → serene hold).
private struct ClaudeMorphingStarburst: View {
    let size: CGFloat
    let staticMode: Bool
    let time: TimeInterval
    @Environment(\.colorScheme) private var scheme

    private var color: Color {
        scheme == .dark ? Color(hex: 0xE38867) : Color(hex: 0xD97757)
    }

    private func smoothstep(_ edge0: Double, _ edge1: Double, _ x: Double) -> Double {
        let t = min(1, max(0, (x - edge0) / (edge1 - edge0)))
        return t * t * (3 - 2 * t)
    }

    private func evalPrimary(_ p: Double) -> (angle: Double, scale: Double, opacity: Double) {
        if staticMode { return (0, 1, 0.92) }
        if p < 0.26 {
            let t = smoothstep(0, 0.26, p)
            return (-10 * t, 1.0 - 0.34 * t, 0.95 - 0.17 * t)
        } else if p < 0.54 {
            let t = smoothstep(0.26, 0.54, p)
            return (-10 + 74 * t, 0.66 + 0.40 * t, 0.78 + 0.22 * t)
        } else if p < 0.68 {
            let t = smoothstep(0.54, 0.68, p)
            return (64 - 4 * t, 1.06 - 0.06 * t, 1.0 - 0.05 * t)
        }
        return (60, 1.0, 0.95)
    }

    private func evalSecondary(_ p: Double) -> (angle: Double, scale: Double, opacity: Double) {
        if staticMode { return (0, 1, 0.85) }
        if p < 0.26 {
            let t = smoothstep(0, 0.26, p)
            return (-14 * t, 1.0 - 0.74 * t, 0.88 - 0.58 * t)
        } else if p < 0.56 {
            let t = smoothstep(0.26, 0.56, p)
            return (-14 + 79 * t, 0.26 + 0.82 * t, 0.30 + 0.70 * t)
        } else if p < 0.70 {
            let t = smoothstep(0.56, 0.70, p)
            return (65 - 5 * t, 1.08 - 0.08 * t, 1.0 - 0.12 * t)
        }
        return (60, 1.0, 0.88)
    }

    var body: some View {
        let pA = (time / 2.4).truncatingRemainder(dividingBy: 1.0)
        let pB = ((time - 0.09) / 2.4 + 10.0).truncatingRemainder(dividingBy: 1.0)
        let coreWave = staticMode ? 0.5 : (0.5 - 0.5 * cos(pA * 2.0 * .pi))
        let a = evalPrimary(pA)
        let b = evalSecondary(pB)

        ZStack {
            // Layer 1: Warm ambient halo + core seed
            ZStack {
                Circle()
                    .fill(color.opacity(0.16))
                    .frame(width: size * 0.48, height: size * 0.48)
                Circle()
                    .fill(color)
                    .frame(width: size * 0.17, height: size * 0.17)
            }
            .scaleEffect(staticMode ? 1.0 : (0.92 + 0.22 * coreWave))
            .opacity(staticMode ? 0.9 : (0.80 + 0.20 * coreWave))

            // Layer 2: 6 primary organic rays
            raysLayer(angles: [0, 60, 120, 180, 240, 300], lengthRatio: 0.37, widthRatio: 0.075, insetRatio: 0.06)
                .rotationEffect(.degrees(a.angle))
                .scaleEffect(a.scale)
                .opacity(a.opacity)

            // Layer 3: 6 shorter interleaved rays (tuck deep inward during gather)
            raysLayer(angles: [30, 90, 150, 210, 270, 330], lengthRatio: 0.29, widthRatio: 0.065, insetRatio: 0.06)
                .rotationEffect(.degrees(b.angle))
                .scaleEffect(b.scale)
                .opacity(b.opacity)
        }
        .frame(width: size, height: size)
    }

    private func raysLayer(angles: [Double], lengthRatio: CGFloat, widthRatio: CGFloat, insetRatio: CGFloat) -> some View {
        let len = size * lengthRatio
        let w = max(1.4, size * widthRatio)
        let offset = size * insetRatio + len / 2
        return ZStack {
            ForEach(angles, id: \.self) { deg in
                Capsule(style: .continuous)
                    .fill(color)
                    .frame(width: w, height: len)
                    .offset(y: -offset)
                    .rotationEffect(.degrees(deg))
            }
        }
    }
}

/// The agent is working on the turn: for Claude, the official-inspired 3-layer morphing starburst;
/// for other engines, a borderless fluid three-dot breathing wave.
struct AgentWorkingRow: View {
    let engine: CliEngine
    let label: String
    var byline = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var dotColor: Color {
        switch engine {
        case .claude: Color(hex: 0xD97757)
        case .codex: Color(hex: 0x10A37F)
        case .agy: Color(hex: 0x3186FF)
        case .zcode: Theme.nexAgentInk.opacity(0.68)
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            if byline { AgentByline(engine: engine) }
            HStack(spacing: 8) {
                if engine == .claude {
                    if reduceMotion {
                        ClaudeMorphingStarburst(size: 24, staticMode: true, time: 0)
                    } else {
                        TimelineView(.animation(minimumInterval: 1.0 / 60.0)) { context in
                            ClaudeMorphingStarburst(size: 24, staticMode: false, time: context.date.timeIntervalSinceReferenceDate)
                        }
                    }
                } else {
                    if reduceMotion {
                        dotsRow(at: 0, staticMode: true)
                    } else {
                        TimelineView(.animation(minimumInterval: 1.0 / 60.0)) { context in
                            dotsRow(at: context.date.timeIntervalSinceReferenceDate, staticMode: false)
                        }
                    }
                }
                if engine != .codex {
                    Text(label)
                        .font(.system(size: 12.5, weight: .medium))
                        .foregroundStyle(Theme.nexAgentMuted)
                }
            }
            .padding(.vertical, 5)
            .padding(.horizontal, 2)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(label)
        }
    }

    private func dotsRow(at time: TimeInterval, staticMode: Bool) -> some View {
        let cycle = (time / 1.35).truncatingRemainder(dividingBy: 1.0)
        return HStack(spacing: 6) {
            ForEach(0..<3, id: \.self) { index in
                let offset = Double(index) * 0.12
                let local = (cycle - offset + 1.0).truncatingRemainder(dividingBy: 1.0)
                // Smooth pulse peak over the first 68% of the cycle, calm rest for the tail.
                let wave = staticMode ? 0.55 : (local < 0.68 ? 0.5 - 0.5 * cos((local / 0.68) * 2.0 * .pi) : 0.0)
                let scale = staticMode ? 1.0 : (0.72 + 0.40 * wave)
                let opacity = staticMode ? 0.68 : (0.26 + 0.69 * wave)
                let yOffset = staticMode ? 0.0 : (-2.5 * wave)
                Circle()
                    .fill(dotColor.opacity(0.84))
                    .frame(width: 5.5, height: 5.5)
                    .scaleEffect(scale)
                    .opacity(opacity)
                    .offset(y: yOffset)
            }
        }
    }
}

/// The user's message, as the transcript shows one.
struct AgentEchoBubble: View {
    let text: String
    var localImages: [CliImageUpload] = []
    let loadImage: (String) async throws -> Data
    var loadOriginalImage: ((String) async throws -> (data: Data, contentType: String?))? = nil
    var loadVideo: ((String, String) async throws -> (url: URL, contentType: String?))? = nil

    var body: some View {
        HStack {
            Spacer(minLength: 40)
            AgentImageMessage(text: text, localImages: localImages, load: loadImage, loadOriginal: loadOriginalImage, loadVideo: loadVideo)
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
