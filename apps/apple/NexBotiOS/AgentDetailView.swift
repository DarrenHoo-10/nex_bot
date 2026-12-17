import SwiftUI
import NexClientKit

/// The agent's 助手详情 screen: header plus 工作 / 设置 tabs (`Navigation.detailTab`).
struct AgentDetailView: View {
    let workspace: WorkspaceStore
    let botID: String
    @Environment(Navigation.self) private var nav
    @Environment(ContactPreferences.self) private var preferences
    @State private var sheet: Sheet?
    @State private var errorText: String?
    @State private var busyTask: String?

    enum Sheet: Identifiable {
        case avatar, identity, routine(Routine), occurrence(RoutineOccurrence), job(String)
        var id: String {
            switch self {
            case .occurrence(let o): "occurrence-\(o.id)"
            case .avatar: "avatar"
            case .identity: "identity"
            case .routine(let r): "routine-\(r.id)"
            case .job(let id): "job-\(id)"
            }
        }
    }

    private var bot: Bot? { workspace.bot(botID) }
    private var tasks: [AgentTask] { workspace.state?.unfinishedTasks(botID: botID) ?? [] }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                header
                PillTabs(items: AgentDetailTab.allCases, title: { $0.rawValue }, selection: Bindable(nav).detailTab)
                switch nav.detailTab {
                case .work: work
                    .onAppear { workspace.setResourceVisible("work", true) }
                    .onDisappear { workspace.setResourceVisible("work", false) }
                case .settings: AgentSettingsTab(workspace: workspace, botID: botID)
                }
            }
            .padding(.horizontal, 16).padding(.top, 12).padding(.bottom, 32)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .background(Theme.canvas.ignoresSafeArea())
        .navigationTitle("助手详情")
        .navigationBarTitleDisplayMode(.inline)
        .toolbarRole(.editor)
        .toolbarBackground(Theme.canvas, for: .navigationBar)
        .toolbarBackground(.visible, for: .navigationBar)
        .refreshable { await workspace.refresh() }
        .sheet(item: $sheet) { sheet in
            switch sheet {
            case .occurrence(let o):
                RoutineOccurrenceDetailView(workspace: workspace, occurrence: o)
                    .presentationDetents([.medium, .large])
                    .presentationDragIndicator(.visible)
                    .presentationCornerRadius(IOSToneRadius.xl)
            case .avatar: AvatarPickerSheet(workspace: workspace, botID: botID)
            case .identity: AgentEditorSheet(workspace: workspace, botID: botID)
            case .routine(let routine):
                RoutinePlanDetailView(workspace: workspace, routine: routine)
                    .presentationDetents([.medium, .large])
                    .presentationDragIndicator(.visible)
                    .presentationCornerRadius(IOSToneRadius.xl)
            case .job(let id):
                JobDetailView(workspace: workspace, jobID: id)
                    .presentationDetents([.medium, .large])
                    .presentationDragIndicator(.visible)
                    .presentationCornerRadius(IOSToneRadius.xl)
            }
        }
        .errorAlert($errorText)
        .debugCommand { command, _ in
            switch command {
            case "avatarpicker": sheet = .avatar
            case "pin": preferences.togglePin(botID)
            case "workstop": if let t = tasks.first { Task { await run(t.id) { try await workspace.cancelTask(t.id) } } }
            case "resume": if let t = tasks.first(where: { $0.status == "paused" }) { Task { await run(t.id) { try await workspace.resumeTask(t.id) } } }
            default: break
            }
        }
    }

    // MARK: Header

    private var state: CompanionState { workspace.companionState(of: botID) }

    /// 在线, the current task phrase, or the label of the avatar state.
    private var heroState: String {
        if workspace.connection == .resyncing { return CompanionState.offline.label }
        if let first = tasks.first { return first.phrase }
        return state == .idle ? "在线" : state.label
    }

    private var heroDot: Color {
        switch state {
        case .approval, .offline, .paused: Theme.approval
        case .failed: Theme.danger
        default: Theme.success
        }
    }

    /// A large avatar with a soft halo, the name and the status; the pin sits in the corner.
    private var header: some View {
        VStack(spacing: 4) {
            if let bot {
                Button { sheet = .avatar } label: {
                    if case .plush = workspace.appearance(of: bot) {
                        workspace.avatar(of: bot, size: 144, animated: true)
                    } else {
                        workspace.avatar(of: bot, size: 96, animated: true)
                    }
                }
                .iosTonePress(.button)
                .accessibilityLabel("更换 \(bot.name) 的头像")
            }
            Button { sheet = .identity } label: {
                Text(bot?.name ?? "").font(Theme.font(20, weight: .semibold)).tracking(-0.3).lineLimit(2).multilineTextAlignment(.center)
                    .padding(.horizontal, 8).padding(.vertical, 2).contentShape(Rectangle())
            }
            .iosTonePress(.button)
            .accessibilityLabel("修改 \(bot?.name ?? "") 的名称")
            HStack(spacing: 6) {
                Circle().fill(heroDot).frame(width: 7, height: 7).overlay(Circle().stroke(heroDot.opacity(0.2), lineWidth: 3))
                Text(heroState).font(.footnote).foregroundStyle(Theme.muted).lineLimit(1)
            }
            .accessibilityElement(children: .combine)
        }
        .frame(maxWidth: .infinity)
        .overlay(alignment: .topTrailing) {
            let pinned = preferences.isPinned(botID)
            Button { preferences.togglePin(botID) } label: {
                Image(systemName: pinned ? "pin.fill" : "pin").font(.system(size: 14, weight: .medium))
                    .foregroundStyle(pinned ? Theme.onInk : Theme.foreground)
                    .frame(width: 36, height: 36)
                    .iosToneRaised(Circle(), fill: pinned ? Theme.ink : Theme.card)
                    .contentShape(Circle())
            }
            .iosTonePress(.icon)
            .accessibilityLabel(pinned ? "取消置顶" : "置顶联系人")
        }
    }

    // MARK: 工作

    private func title(_ text: String, trailing: (icon: String, label: String, action: () -> Void)? = nil) -> some View {
        HStack {
            Text(text).font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.muted)
            Spacer()
            if let trailing {
                Button(action: trailing.action) { Image(systemName: trailing.icon).font(.system(size: 15, weight: .medium)).frame(width: 32, height: 28) }
                    .iosTonePress(.icon).foregroundStyle(Theme.foreground).accessibilityLabel(trailing.label)
            }
        }
        .padding(.horizontal, 2).padding(.top, 8)
    }

    @ViewBuilder private var work: some View {
        let state = workspace.state
        if let preview = PreviewCenter.shared.items[botID] {
            PreviewCard(item: preview) { PreviewCenter.shared.items[botID] = nil }
        }

        AssistantTodosSection(workspace: workspace, botID: botID).id(botID)

        BotWorkLinksSection(workspace: workspace, botID: botID).id(botID)

        let openJobs = state?.openJobs(botID: botID) ?? []
        if !openJobs.isEmpty {
            VStack(alignment: .leading, spacing: 0) {
                title("后台任务")
                VStack(spacing: 0) {
                    ForEach(Array(openJobs.enumerated()), id: \.element.id) { index, job in
                        if index > 0 { Divider().overlay(Theme.hairline).padding(.leading, 14) }
                        JobListEntry(job: job) { sheet = .job(job.id) }
                    }
                }
                .cardStyle(radius: IOSToneRadius.lg)
                .accessibilityLabel("后台任务列表")
            }
        }

        VStack(alignment: .leading, spacing: 0) {
            let routines = state?.routines(botID: botID) ?? []
            if routines.isEmpty {
                title("定时任务")
                HStack {
                    Text("暂无定时任务").font(.footnote).foregroundStyle(Theme.muted)
                    Spacer()
                }
                .padding(.leading, 14).padding(.trailing, 10).padding(.vertical, 10)
                .cardStyle(radius: IOSToneRadius.lg)
            } else {
                title("定时任务")
                VStack(spacing: 0) {
                    ForEach(Array(routines.enumerated()), id: \.element.id) { index, routine in
                        if index > 0 { Divider().overlay(Theme.hairline).padding(.leading, 14) }
                        routineRow(routine)
                    }
                }
                .cardStyle(radius: IOSToneRadius.lg)
                .accessibilityLabel("定时任务列表")
            }
        }
    }

    private func routineRow(_ routine: Routine) -> some View {
        let latest = workspace.state?.occurrences.first { $0.routineID == routine.id }
        return RoutineListEntry(routine: routine, latest: latest,
            showPlan: { sheet = .routine(routine) },
            showResult: { if let latest { sheet = .occurrence(latest) } })
    }

    // MARK: Actions

    private func run(_ id: String, _ action: () async throws -> Void) async {
        busyTask = id
        defer { busyTask = nil }
        do { try await action() } catch { errorText = message(of: error) }
    }

    private func section<C: View>(_ title: String, trailing: (icon: String, label: String, action: () -> Void)? = nil, @ViewBuilder content: () -> C) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            SectionHeader(title: title, trailing: trailing)
            content()
        }
    }
}
