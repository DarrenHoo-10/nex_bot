import SwiftUI
import NexClientKit

struct DailyPanelToggle: View {
    let workspace: WorkspaceStore
    var inSettings = true
    var labelHidden = false
    @State private var busy = false
    @State private var errorText = ""

    var body: some View {
        if let summary = workspace.state?.todoSummary {
            VStack(alignment: labelHidden ? .trailing : .leading, spacing: 4) {
                if inSettings && !labelHidden { Text("今日待办").font(.headline).accessibilityAddTraits(.isHeader) }
                let toggle = Toggle("每天首次打开时显示", isOn: Binding(get: { summary.dailyPanelEnabled }, set: { enabled in
                    guard !busy else { return }
                    busy = true
                    errorText = ""
                    Task {
                        defer { busy = false }
                        do { try await workspace.setDailyPanel(enabled ? .enable : .disable) }
                        catch { errorText = CoreError.wrap(error).message }
                    }
                })).disabled(busy)
                if labelHidden {
                    toggle.labelsHidden()
                } else {
                    toggle
                }
                if !errorText.isEmpty { Text(errorText).font(.caption).foregroundStyle(Theme.danger) }
            }
        }
    }
}

private struct PanelDay: Identifiable, Hashable {
    let workspace: ObjectIdentifier
    let core: String
    let boot: String
    let privacyEpoch: Int
    let date: String
    var id: Self { self }
}

private struct PanelState: Equatable {
    let day: PanelDay
    let eligible: Bool
}

private struct TodoDestination { let id: String? }

struct DailyTodoPresentation: ViewModifier {
    let workspace: WorkspaceStore
    let open: @MainActor @Sendable (String?) -> Void
    @State private var presented: PanelDay?
    @State private var lastPresented: PanelDay?
    @State private var destination: TodoDestination?

    private var panelState: PanelState? {
        guard let summary = workspace.state?.todoSummary, let sync = workspace.sync else { return nil }
        let day = PanelDay(workspace: ObjectIdentifier(workspace), core: sync.coreId, boot: sync.bootId,
                           privacyEpoch: sync.privacyEpoch, date: summary.date)
        return PanelState(day: day, eligible: summary.dailyPanel)
    }

    func body(content: Content) -> some View {
        content
            .environment(\.openTodo, open)
            .onChange(of: panelState, initial: true) { previous, next in
                guard let next else {
                    presented = nil
                    destination = nil
                    lastPresented = nil
                    return
                }
                if previous?.day != next.day {
                    presented = nil
                    destination = nil
                }
                if next.eligible, lastPresented != next.day {
                    presented = next.day
                } else if !next.eligible, lastPresented != presented {
                    // Another device acknowledged the panel before this sheet became visible.
                    presented = nil
                }
            }
            .sheet(item: $presented, onDismiss: {
                if let destination { open(destination.id) }
                destination = nil
            }) { day in
                if panelState?.day == day {
                    DailyTodoPanel(workspace: workspace, date: day.date, close: { presented = nil }, open: { id in
                        destination = TodoDestination(id: id)
                        presented = nil
                    })
                    .id(day)
                    .onAppear { lastPresented = day }
                }
            }
    }
}

private struct DailyTodoPanel: View {
    let workspace: WorkspaceStore
    let date: String
    let close: () -> Void
    let open: (String?) -> Void
    // Keep completed and moved rows in place until this presentation closes.
    @State private var groups: [DailyTodoGroup: [String]]?
    @State private var errorText = ""
    @State private var markFailed = false
    @State private var moving = false
    @State private var moveResult: TodoMoveResult?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                VStack(alignment: .leading, spacing: 4) {
                    Text("今日待办").font(.headline)
                    Text(date).font(.title2.bold())
                }
                Spacer()
                Button(action: close) { Image(systemName: "xmark") }.accessibilityLabel("关闭今日待办")
            }
            if let summary = workspace.state?.todoSummary {
                HStack {
                    Text("已过期 \(summary.overdue)").foregroundStyle(Theme.danger)
                    Text("今天 \(summary.dueToday)")
                    Text("待验收 \(summary.review)").foregroundStyle(Theme.approval)
                }.font(.caption.bold())
            }
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    if let groups {
                        if workspace.state?.todoSummary?.total == 0 {
                            Text("今天的事都处理完了").foregroundStyle(Theme.success)
                        }
                        ForEach(DailyTodoGroup.allCases, id: \.self) { group in
                            let rows = (groups[group] ?? []).compactMap { id in workspace.todoItems?.first { $0.id == id } }
                            if !rows.isEmpty { section(group, rows: rows) }
                        }
                    } else { ProgressView() }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
            .todoList(workspace)
            if !errorText.isEmpty { Text(errorText).font(.caption).foregroundStyle(Theme.danger) }
            if let moveResult {
                Text(moveResult.message).font(.caption).foregroundStyle(moveResult.failed == 0 ? Theme.success : Theme.danger)
            }
            if markFailed { Button("重试记录已显示") { Task { await markShown() } } }
            Divider()
            DailyPanelToggle(workspace: workspace, inSettings: false)
            HStack {
                Spacer()
                Button("关闭", action: close)
                Button("打开待办") { open(nil) }.buttonStyle(.borderedProminent)
            }
        }
        .padding(20)
        #if os(macOS)
        .frame(minWidth: 460, idealWidth: 520, minHeight: 400, idealHeight: 560)
        #endif
        .onAppear {
            capture(workspace.currentTodoItems)
            Task { await markShown() }
        }
        .onChange(of: workspace.todoPublication) { _, _ in
            capture(workspace.todoItems)
        }
    }

    private func capture(_ items: [TodoItem]?) {
        guard groups == nil, workspace.todoToday == date, let items else { return }
        groups = DailyTodoGroup.snapshot(items, on: date)
    }

    private func section(_ group: DailyTodoGroup, rows: [TodoItem]) -> some View {
        let pending = rows.filter { $0.dailyGroup(on: date) == group }
        return VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("\(group.rawValue) \(pending.count)").font(.subheadline.bold())
                Spacer()
                if group == .overdue {
                    Button("全部改到今天") {
                        moving = true
                        Task {
                            defer { moving = false }
                            moveResult = nil
                            do { moveResult = try await workspace.moveTodosToToday(pending) }
                            catch { errorText = CoreError.wrap(error).message }
                        }
                    }.controlSize(.small).disabled(moving || pending.allSatisfy(\.runningAI))
                }
            }
            ForEach(rows) { item in
                TodoActionRow(workspace: workspace, item: item, group: group, open: { open($0) })
                    .disabled(moving)
                Divider()
            }
        }
    }

    private func markShown() async {
        markFailed = false
        errorText = ""
        do { try await workspace.setDailyPanel(.shown) }
        catch {
            markFailed = true
            errorText = CoreError.wrap(error).message
        }
    }
}
