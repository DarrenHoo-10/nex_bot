import SwiftUI
import NexClientKit
#if os(macOS)
import AppKit
import UserNotifications
#endif

let reminderKindNames = [
    "todo": "待办", "review": "待验收结果", "chapter": "收藏更新",
    "connection": "相关资料", "audit": "知识复核"
]

enum ReminderRequest {
    case reload
    case save(KnowledgeReminderOptions)
    case item(Int, String, KnowledgeReminderAction)
}

/// Each surface owns its request lifetime. Never carry private titles across sessions.
struct ReminderContent<Content: View>: View {
    let workspace: WorkspaceStore
    let active: Bool
    let inSettings: Bool
    @ViewBuilder let content: (KnowledgeRemindersView, Bool, @escaping (ReminderRequest) -> Void) -> Content

    @State private var snapshot: KnowledgeRemindersView?
    @State private var unsupported = false
    @State private var error = ""
    @State private var busy = false
    @State private var requestTask: Task<Void, Never>?
    @State private var generation = 0

    private var scope: String {
        "\(active)|\(ObjectIdentifier(workspace))|\(workspace.connection == .connected)|\(workspace.workspaceGeneration)|\(workspace.currentSessionID ?? "")|\(workspace.state?.sync.coreId ?? "")|\(workspace.state?.sync.bootId ?? "")|\(workspace.state?.sync.privacyEpoch ?? 0)"
    }

    private static func isUnsupported(_ error: CoreError) -> Bool {
        error.kind == .http && [404, 405, 501].contains(error.status ?? 0)
    }

    private static func errorText(_ error: CoreError, fallback: String) -> String {
        let trimmed = error.message.trimmingCharacters(in: .whitespacesAndNewlines)
        if error.status == 409 {
            return (trimmed.isEmpty || trimmed == CoreError.statusText(409)) ? "提醒已变化，请刷新后重试" : trimmed
        }
        return trimmed.isEmpty ? fallback : trimmed
    }

    @ViewBuilder var body: some View {
        if unsupported && inSettings && error.isEmpty {
            EmptyView()
                .onChange(of: scope) { _, _ in
                    if active { reset() }
                }
        } else {
            VStack(alignment: .leading, spacing: 12) {
                if unsupported {
                    Text("当前无法查看主动提醒。").foregroundStyle(Theme.muted)
                } else if let snapshot {
                    content(snapshot, busy, request)
                } else if error.isEmpty {
                    ProgressView().controlSize(.small)
                }
                if !error.isEmpty {
                    HStack {
                        Text(error).font(.caption).foregroundStyle(Theme.danger)
                        Spacer()
                        Button("刷新") { request(.reload) }.disabled(busy)
                    }
                }
            }
            .task(id: scope) {
                reset()
                request(.reload)
            }
            .onChange(of: workspace.bots.map(\.id)) { _, _ in
                if !unsupported && !busy { request(.reload) }
            }
            .onDisappear {
                if !(unsupported && inSettings && error.isEmpty) {
                    reset()
                }
            }
        }
    }

    private func reset() {
        requestTask?.cancel()
        generation += 1
        snapshot = nil
        unsupported = false
        busy = false
        error = ""
    }

    private func request(_ action: ReminderRequest) {
        guard active, !busy, workspace.connection == .connected else { return }
        let mine = generation
        busy = true
        error = ""
        requestTask = Task {
            defer {
                if generation == mine {
                    busy = false
                    requestTask = nil
                }
            }
            do {
                let next: KnowledgeRemindersView
                switch action {
                case .reload: next = try await workspace.knowledgeReminders()
                case .save(let options): next = try await workspace.saveKnowledgeReminders(options)
                case .item(let version, let key, let action):
                    next = try await workspace.actOnKnowledgeReminder(version: version, key: key, action: action)
                }
                guard !Task.isCancelled, generation == mine else { return }
                snapshot = next
            } catch {
                guard !Task.isCancelled, generation == mine else { return }
                let e = CoreError.wrap(error)
                if Self.isUnsupported(e) || e.status == 401 || e.status == 403 {
                    snapshot = nil
                    unsupported = true
                    return
                }
                if e.status == 409 {
                    let latest = try? await workspace.knowledgeReminders()
                    guard !Task.isCancelled, generation == mine else { return }
                    if let latest { snapshot = latest }
                }
                self.error = Self.errorText(e, fallback: "暂时无法更新主动提醒")
            }
        }
    }
}

struct KnowledgeReminderSettings: View {
    let workspace: WorkspaceStore
    let active: Bool

    var body: some View {
        ReminderContent(workspace: workspace, active: active, inSettings: true) { view, busy, send in
            ReminderOptionsForm(view: view, busy: busy) { send(.save($0)) }
                .librarySettingsCard()
        }
    }
}

private struct ReminderOptionsForm: View {
    let view: KnowledgeRemindersView
    let busy: Bool
    let save: (KnowledgeReminderOptions) -> Void

    private var validBot: Bool { view.bots.contains { $0.id == view.botId } }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Toggle(isOn: Binding(get: { view.enabled }, set: { update(enabled: $0) })) {
                VStack(alignment: .leading, spacing: 4) {
                    Text("主动提醒").font(.subheadline.weight(.semibold))
                    Text("重要待办、待验收结果和收藏更新")
                        .font(.caption).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                }
            }
            .toggleStyle(.switch).tint(Theme.brand)
            .disabled(!view.enabled && !validBot)

            if view.bots.isEmpty {
                Text(view.enabled ? "当前无可用助手，请先创建助手或关闭提醒。" : "当前无可用助手，创建助手后即可开启提醒。")
                    .font(.caption).foregroundStyle(Theme.muted)
            } else if view.enabled || !validBot {
                assistant
            }
            if view.enabled {
                time.disabled(!validBot)
                tags.disabled(!validBot)
                #if os(macOS)
                MacReminderNotificationNotice()
                #endif
            }
        }
        .disabled(busy)
    }

    private var assistant: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text("提醒助手").font(.subheadline).fixedSize()
                Spacer(minLength: 8)
                Picker("提醒助手", selection: Binding(get: { view.botId }, set: { update(botId: $0) })) {
                    if !validBot { Text(view.botId.isEmpty ? "请选择" : "请重新选择").tag(view.botId) }
                    ForEach(view.bots) { bot in Text(verbatim: bot.name).tag(bot.id) }
                }
                .pickerStyle(.menu).labelsHidden().lineLimit(1)
            }
            if !validBot {
                Text(view.enabled ? "原助手不可用，请重新选择或关闭提醒" : "原助手不可用，重新选择后才可开启")
                    .font(.caption).foregroundStyle(Theme.approval)
            }
        }
    }

    private var time: some View {
        HStack {
            Text("提醒时间").font(.subheadline).fixedSize()
            Spacer(minLength: 8)
            Picker("提醒时间", selection: Binding(get: { view.hour }, set: { update(hour: $0) })) {
                ForEach(8...20, id: \.self) { hour in
                    Text(verbatim: Self.hourWindowLabel(hour)).tag(hour)
                }
            }
            .pickerStyle(.menu).labelsHidden()
        }
    }

    private static func hourText(_ hour: Int) -> String {
        let clamped = min(20, max(8, hour))
        return clamped < 10 ? "0\(clamped):00" : "\(clamped):00"
    }

    private static func hourWindowLabel(_ hour: Int) -> String {
        let clamped = min(20, max(8, hour))
        let start = hourText(clamped)
        let next = clamped + 1
        let end = next < 10 ? "0\(next):00" : "\(next):00"
        return "\(start)–\(end)"
    }

    private func keywords(_ text: String) -> [String] {
        text.components(separatedBy: CharacterSet(charactersIn: ",，、;；\r\n"))
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
    }

    @ViewBuilder private var tags: some View {
        let kinds = view.mutedKinds ?? []
        let muted = keywords(view.muted)
        let focus = keywords(view.focus)
        if !kinds.isEmpty || !muted.isEmpty {
            Text("不提醒").font(.subheadline)
            OutlineFlow {
                ForEach(kinds, id: \.self) { kind in
                    tag(reminderKindNames[kind] ?? kind) { update(mutedKinds: kinds.filter { $0 != kind }) }
                }
                ForEach(muted.indices, id: \.self) { i in
                    tag(muted[i]) { update(muted: muted.filter { $0 != muted[i] }.joined(separator: "，")) }
                }
            }
        }
        if !focus.isEmpty {
            Text("重点").font(.subheadline)
            OutlineFlow {
                ForEach(focus.indices, id: \.self) { i in
                    tag(focus[i]) { update(focus: focus.filter { $0 != focus[i] }.joined(separator: "，")) }
                }
            }
        }
    }

    private func tag(_ label: String, remove: @escaping () -> Void) -> some View {
        Button(action: remove) {
            HStack(spacing: 6) {
                Text(verbatim: label)
                Image(systemName: "xmark").font(.caption2)
            }
            .font(.caption).padding(.horizontal, 10).padding(.vertical, 7)
            .background(Theme.inset, in: Capsule())
        }
        .buttonStyle(.plain).accessibilityLabel("移除\(label)")
    }

    private func update(enabled: Bool? = nil, botId: String? = nil, hour: Int? = nil,
                        focus: String? = nil, muted: String? = nil, mutedKinds: [String]? = nil) {
        let enabling = enabled == true
        let zone = (enabling || view.timeZone.isEmpty) ? TimeZone.current.identifier : view.timeZone
        save(KnowledgeReminderOptions(
            version: view.version, enabled: enabled ?? view.enabled, botId: botId ?? view.botId,
            hour: hour ?? view.hour, timeZone: zone, days: view.days,
            focus: focus, muted: muted, discover: enabling ? true : nil, audit: enabling ? true : nil,
            mutedKinds: mutedKinds
        ))
    }
}

#if os(macOS)
private struct MacReminderNotificationNotice: View {
    @State private var status: UNAuthorizationStatus?
    @State private var requesting = false

    var body: some View {
        Group {
            if status == .notDetermined {
                HStack(alignment: .center, spacing: 8) {
                    Text("尚未开启本机通知权限，后台不会收到 Mac 提醒。")
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 8)
                    Button {
                        guard !requesting else { return }
                        requesting = true
                        Task {
                            _ = await AgentNotifier.requestAuthorization()
                            status = await Self.readStatus()
                            requesting = false
                        }
                    } label: {
                        Text(requesting ? "请求中…" : "允许本机通知")
                            .lineLimit(1)
                            .fixedSize(horizontal: true, vertical: false)
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .disabled(requesting)
                }
            } else if status == .denied {
                Text("本机通知权限已关闭，请前往「系统设置 → 通知 → NexBot」开启。")
                    .font(.caption)
                    .foregroundStyle(Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .task { status = await Self.readStatus() }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            Task { status = await Self.readStatus() }
        }
    }

    private static func readStatus() async -> UNAuthorizationStatus {
        await withCheckedContinuation { continuation in
            UNUserNotificationCenter.current().getNotificationSettings { settings in
                continuation.resume(returning: settings.authorizationStatus)
            }
        }
    }
}
#endif
