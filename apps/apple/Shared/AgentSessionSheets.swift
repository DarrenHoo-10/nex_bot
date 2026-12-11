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
    var running: Bool = false

    private var timeText: String? {
        guard let ts, ts > 0 else { return nil }
        let date = Date(timeIntervalSince1970: Double(ts) / 1000.0)
        return date.formatted(.dateTime.hour(.twoDigits(amPM: .omitted)).minute(.twoDigits))
    }

    var body: some View {
        HStack(spacing: 6) {
            AgentEngineIcon(engine: engine, tone: running ? .running : .idle, size: 17, showStatusDot: false)
            Text(agentName(engine)).font(.system(size: 12, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
            if let timeText {
                Text(timeText).font(.system(size: 11)).monospacedDigit().foregroundStyle(Theme.nexAgentMuted)
            }
        }
    }
}

/// The agent is working on the turn: signature per-harness animated glyph + borderless fluid three-dot breathing wave.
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
            if byline { AgentByline(engine: engine, running: true) }
            HStack(spacing: 8) {
                if !byline {
                    AgentHarnessAnimatedGlyph(engine: engine, size: 15, animated: true, adaptiveBareTint: true)
                }
                if reduceMotion {
                    dotsRow(at: 0, staticMode: true)
                } else {
                    TimelineView(.animation(minimumInterval: 1.0 / 60.0)) { context in
                        dotsRow(at: context.date.timeIntervalSinceReferenceDate, staticMode: false)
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
