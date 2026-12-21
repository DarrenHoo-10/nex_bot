import SwiftUI
import NexClientKit

private struct OpenTodoKey: EnvironmentKey {
    static let defaultValue: @MainActor @Sendable (String?) -> Void = { _ in }
}

extension EnvironmentValues {
    var openTodo: @MainActor @Sendable (String?) -> Void {
        get { self[OpenTodoKey.self] }
        set { self[OpenTodoKey.self] = newValue }
    }
}

private struct TodoListLoader: ViewModifier {
    let workspace: WorkspaceStore

    func body(content: Content) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            if let error = workspace.todoLoadError, workspace.state != nil {
                HStack {
                    Text(error).foregroundStyle(Theme.danger)
                    Button("重试") { Task { try? await workspace.loadTodos() } }
                }.font(.caption).padding(8)
            }
            content
        }
        .task(id: workspace.todoListRevision) { try? await workspace.loadTodos() }
    }
}

extension View {
    func todoList(_ workspace: WorkspaceStore) -> some View { modifier(TodoListLoader(workspace: workspace)) }

    func sidebarCount(attention: Bool, hovered: Bool = false) -> some View {
        font(Theme.font(11.5, weight: .medium).monospacedDigit())
            .foregroundStyle(attention ? Theme.approval : hovered ? Theme.ink : Theme.muted)
            .padding(.horizontal, 5)
            .frame(minWidth: 18, minHeight: 18)
            .background(attention ? Color.clear : hovered ? Theme.sidebarAccent : Theme.wash,
                        in: RoundedRectangle(cornerRadius: 5, style: .continuous))
    }
}

struct TodoCountBadge: View {
    let count: Int
    let attention: Bool

    var body: some View {
        if count > 0 {
            Text(count > 99 ? "99+" : "\(count)")
                .sidebarCount(attention: attention)
        }
    }
}

/// Only IDs come from history. Titles, versions and available actions come from the live workspace.
struct TodoCardView: View {
    let workspace: WorkspaceStore
    let entries: [MessageTodo]

    var body: some View {
        if !entries.isEmpty, workspace.state?.todoSummary != nil {
            VStack(alignment: .leading, spacing: 8) {
                ForEach(entries, id: \.id) { entry in
                    if let item = workspace.todoItems?.first(where: { $0.id == entry.id }) {
                        TodoActionRow(workspace: workspace, item: item)
                    } else if workspace.currentTodoItems != nil || entry.action == .delete {
                        Label("这条待办已删除", systemImage: "tray").font(.caption).foregroundStyle(Theme.muted)
                    } else {
                        ProgressView()
                    }
                }
            }
            .padding(10).background(Theme.wash, in: RoundedRectangle(cornerRadius: 12))
            .todoList(workspace)
        }
    }
}

struct TodoActionRow: View {
    let workspace: WorkspaceStore
    let item: TodoItem
    var inspector = false
    var group: DailyTodoGroup?
    var open: ((String) -> Void)?
    @Environment(\.openTodo) private var openTodo
    @State private var busy = false
    @State private var revising = false
    @State private var feedback = ""
    @State private var errorText = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                Button {
                    act(item.status == "done" ? "reopen" : "complete")
                } label: {
                    if item.status == "done" {
                        Image(systemName: "checkmark.circle.fill")
                            .symbolRenderingMode(.palette)
                            .foregroundStyle(Theme.done, Theme.brandSoft)
                    } else {
                        Image(systemName: "circle")
                            .foregroundStyle(Theme.muted)
                    }
                }
                .buttonStyle(.plain).disabled(item.runningAI)
                .accessibilityLabel(item.status == "done" ? "重新打开" : item.status == "review" ? "验收" : "完成")
                Button {
                    if let open { open(item.id) } else { openTodo(item.id) }
                } label: {
                    VStack(alignment: .leading, spacing: 3) {
                        Text(item.title).font(.subheadline.weight(.medium)).strikethrough(item.status == "done")
                        Text([item.owner == "me" ? "我" : workspace.bot(item.owner)?.name ?? "已归档助手",
                              item.date.isEmpty ? "无日期" : item.date == workspace.todoToday ? "今天" : item.date,
                              item.statusTitle,
                              item.attachments.isEmpty ? nil : "\(item.attachments.count) 个附件"].compactMap { $0 }.joined(separator: " · "))
                            .font(.caption).foregroundStyle(Theme.muted)
                    }.multilineTextAlignment(.leading)
                }.buttonStyle(.plain)
                Spacer(minLength: 4)
                if group == .overdue && item.dailyGroup(on: workspace.todoToday) == .overdue {
                    Button("改到今天") { run { _ = try await workspace.saveTodo(item.rescheduled(to: workspace.todoToday)) } }
                        .disabled(item.runningAI)
                } else if item.status == "review" {
                    if inspector { Button("修改") { feedback = ""; revising = true } }
                    Button("验收") { act("complete") }
                } else if inspector {
                    if item.status == "running" { Button("停止") { act("stop") } }
                    else { Button("交给 AI") { act("start") } }
                }
            }
            .controlSize(.small)
            if !errorText.isEmpty { Text(errorText).font(.caption).foregroundStyle(Theme.danger) }
            else if group == .overdue && item.date == workspace.todoToday {
                Text("已改到今天").font(.caption).foregroundStyle(Theme.success)
            }
        }
        .disabled(busy)
        .alert("修改要求", isPresented: $revising) {
            TextField("修改要求", text: $feedback)
            Button("取消", role: .cancel) {}
            Button("提交") { act("start", feedback: feedback.trimmingCharacters(in: .whitespacesAndNewlines)) }
                .disabled(feedback.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
    }

    private func act(_ action: String, feedback: String? = nil) {
        run { try await workspace.actOnTodo(item, action, feedback: feedback) }
    }

    private func run(_ operation: @escaping @MainActor () async throws -> Void) {
        guard !busy else { return }
        busy = true
        errorText = ""
        Task {
            defer { busy = false }
            do { try await operation() }
            catch { errorText = CoreError.wrap(error).message }
        }
    }
}

struct AssistantTodosSection: View {
    let workspace: WorkspaceStore
    let botID: String
    @State private var adding = false
    @State private var busy = false
    @State private var title = ""
    @State private var errorText = ""

    var body: some View {
        if workspace.state?.todoSummary != nil {
            let items = workspace.todoItems?.filter { $0.owner == botID && $0.status != "done" }
            VStack(alignment: .leading, spacing: 10) {
                HStack {
                    Text("待办").font(.subheadline.bold())
                    if let items { Text("\(items.count)").font(.caption).foregroundStyle(Theme.muted) }
                    Spacer()
                    Button { adding.toggle() } label: { Image(systemName: "plus") }
                        .accessibilityLabel("添加待办").buttonStyle(.plain)
                }
                if adding {
                    HStack {
                        TextField("待办标题", text: $title).onSubmit { add() }
                        Button("添加") { add() }.disabled(title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }.disabled(busy)
                }
                if !errorText.isEmpty { Text(errorText).font(.caption).foregroundStyle(Theme.danger) }
                if let items {
                    if items.isEmpty { Text("暂无待办").font(.caption).foregroundStyle(Theme.muted) }
                    ForEach(items) { item in TodoActionRow(workspace: workspace, item: item, inspector: true) }
                } else { ProgressView() }
            }
            .padding(12).background(Theme.wash, in: RoundedRectangle(cornerRadius: 14))
            .todoList(workspace)
        }
    }

    private func add() {
        var item = TodoItem(date: workspace.todoToday)
        item.title = title.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !item.title.isEmpty, !busy else { return }
        item.owner = botID
        busy = true
        errorText = ""
        Task {
            defer { busy = false }
            do {
                try await workspace.saveTodo(item)
                title = ""
                adding = false
            } catch { errorText = CoreError.wrap(error).message }
        }
    }
}
