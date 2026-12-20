import SwiftUI
import NexClientKit

struct WecomLogo: View {
    let size: CGFloat

    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: size * 0.27, style: .continuous)
                .fill(Color.white)
                .overlay {
                    RoundedRectangle(cornerRadius: size * 0.27, style: .continuous)
                        .strokeBorder(Theme.border)
                }
            Image(systemName: "bubble.left.fill")
                .font(.system(size: size * 0.44, weight: .regular))
                .foregroundStyle(LinearGradient(colors: [Color(red: 0.23, green: 0.58, blue: 1.0), Color(red: 0.11, green: 0.40, blue: 0.90)], startPoint: .topLeading, endPoint: .bottomTrailing))
                .offset(x: -size * 0.10, y: -size * 0.08)
            Image(systemName: "bubble.right.fill")
                .font(.system(size: size * 0.34, weight: .regular))
                .foregroundStyle(Color.white)
                .offset(x: size * 0.12, y: size * 0.11)
            Image(systemName: "bubble.right.fill")
                .font(.system(size: size * 0.28, weight: .regular))
                .foregroundStyle(LinearGradient(colors: [Color(red: 0.28, green: 0.82, blue: 0.42), Color(red: 0.13, green: 0.66, blue: 0.29)], startPoint: .topLeading, endPoint: .bottomTrailing))
                .offset(x: size * 0.12, y: size * 0.11)
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}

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
                HStack(spacing: 12) {
                    WecomLogo(size: 44)
                    VStack(alignment: .leading, spacing: 2) {
                        Text("企业微信").font(.title2.bold())
                        Text(apps.isEmpty ? "未连接" : "\(apps.count) 个机器人").font(.caption).foregroundStyle(Theme.muted)
                    }
                }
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
                        HStack(spacing: 5) {
                            Circle()
                                .fill(app.connection == "connected" ? Theme.success : app.connection == "error" ? Theme.danger : Theme.muted)
                                .frame(width: 6, height: 6)
                            Text(app.statusLabel).font(.caption).foregroundStyle(app.connection == "connected" ? Theme.success : app.connection == "error" ? Theme.danger : Theme.muted)
                        }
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
                            Text("在企微私聊机器人发送绑定码，15 分钟内有效。").font(.caption).foregroundStyle(Theme.muted)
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
            if app == nil {
                Text("在企业微信「工作台 → 智能机器人」新建，选 API 模式 → 使用长连接，填入 BotID 与 Secret。")
                    .font(.caption)
                    .foregroundStyle(Theme.muted)
            }
            TextField("BotID", text: $wecomBotID).disabled(app != nil)
            SecureField(app == nil ? "Secret" : "Secret（留空保留）", text: $secret)
            TextField("名称（选填）", text: $name)
            Picker("接收助手", selection: $botID) {
                Text("请选择助手").tag("")
                ForEach(bots) { bot in Text(bot.name).tag(bot.id) }
            }
            HStack {
                if app == nil, let url = URL(string: "https://work.weixin.qq.com/wework_admin/frame#apps") {
                    Link(destination: url) {
                        Label("打开企微后台", systemImage: "arrow.up.right").font(.caption)
                    }
                    Spacer()
                }
                Button(app == nil ? "保存并连接" : "保存") { save(wecomBotID, secret, name, botID) }
                    .disabled(wecomBotID.isEmpty || botID.isEmpty || (app == nil && secret.isEmpty))
                if canCancel { Button("取消", action: cancel) }
            }
        }
        .textFieldStyle(.roundedBorder)
    }
}
