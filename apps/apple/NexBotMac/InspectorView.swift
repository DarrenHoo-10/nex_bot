import SwiftUI
import NexClientKit

/// Right panel "助手详情": a large avatar, the Agent's name and status, and the 工作 / 设置 tabs.
/// The selected tab lives in `UIState.inspectorTab`.
struct InspectorView: View {
    let workspace: WorkspaceStore
    let botID: String
    @Environment(UIState.self) private var ui
    @Environment(ContactPreferences.self) private var preferences
    private var tab: InspectorTab { ui.inspectorTab }

    private var bot: Bot? { workspace.bot(botID) }
    private var state: CompanionState { workspace.companionState(botID) }
    private var tasks: [AgentTask] { (workspace.state?.unfinishedTasks(botID: botID) ?? []).filter { !$0.isExternalGroup } }

    /// 在线, the current task phrase, or the avatar state's label.
    private var heroState: String {
        if workspace.connection != .connected { return CompanionState.offline.label }
        if let first = tasks.first { return ToolLabels.taskPhrase(first) }
        return state == .idle ? "在线" : state.label
    }

    private var heroDot: Color {
        switch state {
        case .approval, .offline, .paused: Theme.approval
        case .failed: Theme.danger
        default: Theme.success
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            heading
            profile
            PillTabs(items: InspectorTab.allCases, title: { $0.rawValue }, selection: Bindable(ui).inspectorTab)
                .padding(.horizontal, 4).padding(.bottom, 6)
            ScrollView {
                VStack(alignment: .leading, spacing: 4) {
                    switch tab {
                    case .work: InspectorWorkTab(workspace: workspace, botID: botID)
                    case .settings: InspectorSettingsTab(workspace: workspace, botID: botID)
                    }
                }
                .padding(.horizontal, 4).padding(.bottom, 12)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .scrollIndicators(.never)
        }
        .padding(.horizontal, 14).padding(.top, 8)
    }

    private var heading: some View {
        let pinned = preferences.isPinned(botID)
        return HStack {
            RoundIconButton(symbol: pinned ? "pin.fill" : "pin", help: pinned ? "取消置顶" : "置顶联系人", selected: pinned, size: 30) {
                preferences.togglePin(botID)
            }
            Spacer()
            RoundIconButton(symbol: "xmark", help: "收起资料", size: 30) { ui.inspectorVisible = false }
        }
        .frame(height: 34)
    }

    private var profile: some View {
        VStack(spacing: 4) {
            if bot?.externalLinkedDeviceID != nil {
                ExternalBotDeviceMenu(workspace: workspace, botID: botID, onOpenDevices: { ui.openSettings(.devices) }, onEditAvatar: { AgentUI.shared.pickAvatar(botID) }) {
                    Group {
                        if let bot, case .plush = workspace.appearance(bot) {
                            AgentAvatar(appearance: workspace.appearance(bot), state: state, size: 144, animated: preferences.motionEnabled)
                        } else {
                            HeroHalo(accent: bot.map { workspace.appearance($0).accent } ?? Color(hex: Theme.defaultAccent)) {
                                if let bot { AgentAvatar(appearance: workspace.appearance(bot), state: state, size: 96, animated: preferences.motionEnabled) }
                            }
                        }
                    }
                    .contentShape(Circle())
                }
                .help("设备操作或更换头像")
            } else {
                Button {
                    AgentUI.shared.pickAvatar(botID)
                } label: {
                    Group {
                        if let bot, case .plush = workspace.appearance(bot) {
                            AgentAvatar(appearance: workspace.appearance(bot), state: state, size: 144, animated: preferences.motionEnabled)
                        } else {
                            HeroHalo(accent: bot.map { workspace.appearance($0).accent } ?? Color(hex: Theme.defaultAccent)) {
                                if let bot { AgentAvatar(appearance: workspace.appearance(bot), state: state, size: 96, animated: preferences.motionEnabled) }
                            }
                        }
                    }
                    .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .help("更换头像")
                .accessibilityLabel("更换 \(bot?.name ?? "") 的头像")
            }
            Button { AgentUI.shared.editIdentity(botID) } label: {
                Text(bot?.name ?? "").font(Theme.font(17, weight: .semibold)).tracking(-0.3).lineLimit(2).multilineTextAlignment(.center)
                    .padding(.horizontal, 8).padding(.vertical, 2).contentShape(Rectangle())
            }
            .buttonStyle(.plain).help("修改名称").accessibilityLabel("修改 \(bot?.name ?? "") 的名称")
            HStack(spacing: 6) {
                Circle().fill(heroDot).frame(width: 7, height: 7)
                    .overlay(Circle().stroke(heroDot.opacity(0.2), lineWidth: 3))
                Text(heroState).font(Theme.font(12)).foregroundStyle(Theme.muted).lineLimit(1)
            }
            .accessibilityElement(children: .combine)
        }
        .frame(maxWidth: .infinity)
        .padding(.top, -6).padding(.bottom, 12)
    }
}

/// A section title, optionally with a trailing "+" button.
struct InspectorSectionTitle: View {
    let title: String
    var addLabel: String?
    var add: (() -> Void)?

    var body: some View {
        HStack {
            Text(title).font(Theme.font(11.5, weight: .semibold)).foregroundStyle(Theme.muted)
            Spacer()
            if let addLabel, let add {
                Button(action: add) {
                    Image(systemName: "plus").font(.system(size: 13)).foregroundStyle(Theme.foreground).frame(width: 24, height: 24).contentShape(Rectangle())
                }
                .buttonStyle(.plain).help(addLabel).accessibilityLabel(addLabel)
            }
        }
        .padding(.horizontal, 2).padding(.top, 10)
    }
}

// MARK: - 工作

struct InspectorWorkTab: View {
    let workspace: WorkspaceStore
    let botID: String
    @Environment(UIState.self) private var ui
    @State private var selectedOccurrence: RoutineOccurrence?
    @State private var selectedRoutine: Routine?

    private var routineList: [Routine] { workspace.state?.routines(botID: botID) ?? [] }

    // Open background jobs, silent external group chats and scheduled routines live in the work tab.
    var body: some View {
        Group {
            if let item = AgentUI.shared.preview, AgentUI.shared.previewBotID == botID { PreviewCard(item: item) { AgentUI.shared.preview = nil } }
            AssistantTodosSection(workspace: workspace, botID: botID).id(botID)
            JobWorkPanel(workspace: workspace, botID: botID) { AgentUI.shared.job = JobSheetItem(id: $0) }.id(botID)
            InspectorGroupChatsView(
                workspace: workspace,
                botID: botID,
                activeTopicID: ui.openTopics[botID]
            ) { topicID in
                ui.openTopic(botID: botID, topicID: topicID)
            }
            .id("groups:\(botID)")
            if !routineList.isEmpty { routines }
        }
        .onAppear { workspace.setResourceVisible("work", true) }
        .onDisappear { workspace.setResourceVisible("work", false) }
        .sheet(item: $selectedRoutine) { RoutinePlanDetailView(workspace: workspace, routine: $0) }
        .sheet(item: $selectedOccurrence) { RoutineOccurrenceDetailView(workspace: workspace, occurrence: $0) }
    }

    private var routines: some View {
        VStack(alignment: .leading, spacing: 6) {
            InspectorSectionTitle(title: "定时任务")
            VStack(spacing: 0) {
                ForEach(routineList) { routine in
                    let latest = workspace.state?.occurrences.first { $0.routineID == routine.id }
                    RoutineListEntry(routine: routine, latest: latest,
                        showPlan: { selectedRoutine = routine }, showResult: { selectedOccurrence = latest })
                }
            }.background(Theme.wash, in: RoundedRectangle(cornerRadius: 14))
                .accessibilityLabel("定时任务列表")
        }
    }
}
