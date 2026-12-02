import SwiftUI
import NexClientKit

struct WecomConnectorView: View {
    let workspace: WorkspaceStore
    @State private var adding = false
    @State private var editing: WecomAppView?
    @State private var removing: WecomAppView?
    @State private var busy = false
    @State private var errorText: String?
    private var apps: [WecomAppView] { workspace.state?.wecom?.apps ?? [] }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                #if os(macOS)
                Text("企业微信").font(.title2.bold())
                Spacer()
                #endif
                if !apps.isEmpty && !adding {
                    Button("添加机器人", systemImage: "plus") { editing = nil; adding = true }
                }
            }
            if let errorText { Text(errorText).foregroundStyle(Theme.danger) }
            if adding || apps.isEmpty { editor(nil) }
            ForEach(apps) { app in
                VStack(alignment: .leading, spacing: 10) {
                    HStack {
                        Text(app.displayName).font(.headline)
                        Spacer()
                        Text(app.statusLabel).font(.caption).foregroundStyle(app.connection == "connected" ? Theme.success : Theme.muted)
                    }
                    if let error = app.error { Text(error).foregroundStyle(Theme.danger) }
                    if let editing, editing.id == app.id {
                        if editing.version != app.version {
                            HStack {
                                Text("配置已在其他位置更新")
                                Button("重新加载") { self.editing = app; errorText = nil }
                            }
                        }
                        editor(editing)
                    } else {
                        LabeledContent("BotID", value: app.wecomBotID)
                        LabeledContent("接收助手", value: app.botName)
                        if app.ownerBound { LabeledContent("主人", value: "已绑定") }
                        else if app.enabled {
                            if let expiry = app.bindExpiresAt, let code = app.bindCode, expiry > Date.now {
                                TimelineView(.explicit([Date.now, expiry])) { time in
                                    LabeledContent("私聊绑定码", value: time.date < expiry ? code : "已失效").textSelection(.enabled)
                                }
                            } else { LabeledContent("私聊绑定码", value: "已失效") }
                            Button("刷新绑定码") { run { try await workspace.refreshWecomCode(app) } }
                        }
                        HStack {
                            Button("编辑") { editing = app; adding = false }
                            Button(app.enabled ? "停用" : "启用") { run { try await workspace.toggleWecom(app) } }
                            Button("移除", role: .destructive) { removing = app }
                        }
                    }
                }.padding().modifier(ConnectorCatalogCard())
            }
        }.frame(maxWidth: .infinity, alignment: .leading).disabled(busy)
        .confirmationDialog("移除机器人？", isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }),
                            titleVisibility: .visible, presenting: removing) { app in
            Button("确认移除", role: .destructive) { run { try await workspace.removeWecom(app) } }
        }
    }

    private func editor(_ app: WecomAppView?) -> some View {
        WecomEditor(app: app, bots: workspace.state?.bots ?? [], canCancel: !apps.isEmpty, cancel: {
            adding = false; editing = nil
        }) { wecomBotID, secret, name, botID in
            run {
                try await workspace.saveWecom(app, wecomBotID: wecomBotID, secret: secret, name: name, botID: botID)
                adding = false; editing = nil
            }
        }.id(app.map { "\($0.id):\($0.version)" } ?? "new")
    }

    private func run(_ action: @escaping @MainActor () async throws -> Void) {
        guard !busy else { return }
        busy = true; errorText = nil
        Task { @MainActor in
            defer { busy = false }
            do { try await action() } catch { errorText = error.localizedDescription }
        }
    }
}

private struct WecomEditor: View {
    let app: WecomAppView?
    let bots: [Bot]
    let canCancel: Bool
    let cancel: () -> Void
    let save: (String, String, String, String) -> Void
    @State private var wecomBotID: String
    @State private var secret = ""
    @State private var name: String
    @State private var botID: String

    init(app: WecomAppView?, bots: [Bot], canCancel: Bool, cancel: @escaping () -> Void, save: @escaping (String, String, String, String) -> Void) {
        self.app = app; self.bots = bots; self.canCancel = canCancel; self.cancel = cancel; self.save = save
        _wecomBotID = State(initialValue: app?.wecomBotID ?? "")
        _name = State(initialValue: app?.name ?? "")
        _botID = State(initialValue: app?.botID ?? "")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            TextField("BotID", text: $wecomBotID).disabled(app != nil)
            SecureField(app == nil ? "Secret" : "Secret（留空保留）", text: $secret)
            TextField("名称（选填）", text: $name)
            Picker("接收助手", selection: $botID) {
                Text("请选择助手").tag("")
                ForEach(bots) { bot in Text(bot.name).tag(bot.id) }
            }
            HStack {
                Button(app == nil ? "保存并连接" : "保存") { save(wecomBotID, secret, name, botID) }
                    .disabled(wecomBotID.isEmpty || botID.isEmpty || (app == nil && secret.isEmpty))
                if canCancel { Button("取消", action: cancel) }
            }
        }
        .textFieldStyle(.roundedBorder)
    }
}
