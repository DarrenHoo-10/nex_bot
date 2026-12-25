import SwiftUI
import NexClientKit

struct FeishuLogo: View {
    let size: CGFloat

    var body: some View {
        Group {
#if os(macOS)
            if let url = Bundle.main.url(forResource: "feishu-logo", withExtension: "png"),
               let image = NSImage(contentsOf: url) {
                Image(nsImage: image).resizable().scaledToFit()
            }
#else
            if let url = Bundle.main.url(forResource: "feishu-logo", withExtension: "png"),
               let image = UIImage(contentsOfFile: url.path) {
                Image(uiImage: image).resizable().scaledToFit()
            }
#endif
        }
        .padding(size * 0.13)
        .frame(width: size, height: size)
        .background(.white, in: RoundedRectangle(cornerRadius: size * 0.25, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: size * 0.25, style: .continuous)
                .strokeBorder(Theme.border)
        }
        .accessibilityHidden(true)
    }
}
struct FeishuAvatar: View {
    let app: FeishuAppView
    var size: CGFloat = 36
    var body: some View {
        AsyncImage(url: app.avatarURL) { phase in
            if let image = phase.image {
                image.resizable().scaledToFill()
            } else {
                Text(String(app.displayName.prefix(1)))
                    .font(Theme.font(size * 0.42, weight: .semibold)).foregroundStyle(.white)
                    .frame(width: size, height: size).background(Color(hex: 0x3370FF), in: Circle())
            }
        }
        .frame(width: size, height: size)
        .clipShape(Circle())
        .accessibilityHidden(true)
    }
}

extension FeishuAppView {
    var profileStatusLabel: String? {
        switch profileStatus {
        case "pending": "正在同步应用资料"
        case "publication": "应用资料待在飞书发布"
        case "unsupported": "此应用需在飞书修改资料"
        case "error": "应用资料同步失败"
        default: nil
        }
    }

    var statusTint: Color {
        switch status {
        case "connected": Theme.success
        case "error": Theme.danger
        case "busy": Theme.approval
        default: Theme.muted
        }
    }
}

struct FeishuAppOverview: View {
    let workspace: WorkspaceStore
    let app: FeishuAppView
    let busy: Bool
    let onSave: (String) -> Void
    @State private var selection: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .center, spacing: 12) {
                FeishuAvatar(app: app, size: 40)
                VStack(alignment: .leading, spacing: 3) {
                    Text(app.displayName).font(.headline)
                    if app.displayName != app.appID {
                        Text(app.appID + (app.brand == "lark" ? " · Lark" : ""))
                            .font(.caption).foregroundStyle(Theme.muted).textSelection(.enabled)
                    }
                    if let status = app.profileStatusLabel {
                        Text(status).font(.caption).foregroundStyle(Theme.muted)
                    }
                }
                Spacer(minLength: 0)
                Text(app.statusLabel).font(.caption.weight(.medium)).foregroundStyle(app.statusTint)
                    .fixedSize(horizontal: true, vertical: false)
            }
            .padding(12)
            Divider().overlay(Theme.border)
            HStack(spacing: 10) {
                Text("接收助手").foregroundStyle(Theme.muted)
                Text(app.botName.isEmpty ? "未选择" : app.botName).fontWeight(.medium)
                Spacer(minLength: 0)
                Button(selection == nil ? "更换" : "收起") {
                    selection = selection == nil ? app.botID : nil
                }
                .accessibilityLabel(selection == nil ? "更换接收助手" : "收起接收助手设置")
                .disabled(busy)
            }
            .font(.subheadline)
            .padding(.horizontal, 12)
            .frame(minHeight: 44)
            if let selection {
                HStack(spacing: 10) {
                    Picker("选择接收助手", selection: Binding(get: { self.selection ?? app.botID }, set: { self.selection = $0 })) {
                        if !workspace.bots.contains(where: { $0.id == selection }) {
                            Text("请选择助手").tag(selection)
                        }
                        ForEach(workspace.bots) { bot in Text(bot.name).tag(bot.id) }
                    }
                    .labelsHidden()
                    .pickerStyle(.menu)
                    Spacer(minLength: 0)
                    Button("取消") { self.selection = nil }
                    Button("保存") { onSave(selection) }
                        .disabled(selection.isEmpty || selection == app.botID)
                }
                .font(.subheadline)
                .padding(.horizontal, 12).padding(.bottom, 12)
                .disabled(busy)
            }
        }
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 14))
        .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(Theme.border).allowsHitTesting(false))
        .onChange(of: app.botID) { _, _ in selection = nil }
    }
}

private struct FeishuGroupAvatar: View {
    let workspace: WorkspaceStore
    let group: FeishuGroup
    @State private var avatar: Image?

    var body: some View {
        Group {
            if let avatar { avatar.resizable().scaledToFill() }
            else {
                Image(systemName: group.isTopicGroup ? "bubble.left.and.bubble.right" : "person.2")
                    .font(.system(size: 13)).foregroundStyle(Theme.muted)
            }
        }
        .frame(width: 34, height: 34)
        .background(Theme.secondary)
        .clipShape(Circle())
        .accessibilityHidden(true)
        .task(id: group.avatarPath) {
            avatar = nil
            guard let path = group.avatarPath, let data = try? await workspace.feishuGroupAvatar(path: path),
                  !Task.isCancelled else { return }
#if os(macOS)
            if let image = NSImage(data: data) { avatar = Image(nsImage: image) }
#else
            if let image = UIImage(data: data) { avatar = Image(uiImage: image) }
#endif
        }
    }
}

/// One Feishu app: the groups its bot is in, each with its reply mode and the owner's context.
struct FeishuGroupsView: View {
    let workspace: WorkspaceStore
    let app: FeishuAppView
    @State private var groups: [FeishuGroup]?
    @State private var open: String?
    @State private var errorText: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let errorText { Text(errorText).font(.footnote).foregroundStyle(Theme.danger).textSelection(.enabled) }
            HStack(alignment: .firstTextBaseline) {
                Text("群聊").font(.subheadline.weight(.semibold)).accessibilityAddTraits(.isHeader)
                Spacer()
                if let groups { Text("\(groups.count) 个群").font(.caption).foregroundStyle(Theme.muted) }
            }
            .padding(.horizontal, 10)
            VStack(spacing: 0) {
                if let groups {
                    if groups.isEmpty {
                        Text("把机器人拉进飞书群后，群会出现在这里").font(.footnote).foregroundStyle(Theme.muted)
                            .frame(maxWidth: .infinity).padding(.vertical, 24)
                    }
                    ForEach(Array(groups.enumerated()), id: \.element.chatID) { index, group in
                        if index > 0 { Divider().overlay(Theme.border) }
                        row(group)
                    }
                } else {
                    ProgressView().frame(maxWidth: .infinity).padding(.vertical, 24)
                }
            }
            .overlay(alignment: .top) { Divider().overlay(Theme.border) }
        }
        .task(id: "\(app.id):\(app.status)") { await load() }
    }

    @ViewBuilder private func row(_ group: FeishuGroup) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            Button { open = open == group.chatID ? nil : group.chatID } label: {
                HStack(spacing: 12) {
                    FeishuGroupAvatar(workspace: workspace, group: group)
                    VStack(alignment: .leading, spacing: 3) {
                        Text(group.name).font(Theme.font(14, weight: .medium)).foregroundStyle(Theme.foreground)
                        Text(group.summary(showConnection: false)).font(Theme.font(12)).foregroundStyle(Theme.muted).multilineTextAlignment(.leading)
                    }
                    Spacer(minLength: 0)
                    if !group.claimed { Text("未开放").font(.caption).foregroundStyle(Theme.muted) }
                    Image(systemName: "chevron.right").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.muted)
                        .rotationEffect(.degrees(open == group.chatID ? 90 : 0))
                }
                .padding(.horizontal, 12).padding(.vertical, 10).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityHint(open == group.chatID ? "收起设置" : "展开设置")
            if open == group.chatID {
                FeishuGroupEditor(workspace: workspace, app: app, group: group, cancel: { open = nil }) { saved in
                    groups = groups?.map { $0.chatID == saved.chatID ? saved : $0 }
                    open = nil
                }
                .id(group.version)
                .padding(.horizontal, 16).padding(.bottom, 16)
            }
        }
    }

    private func load() async {
        do {
            let list = try await workspace.feishuGroups(appID: app.id)
            groups = list.groups; errorText = list.error
        } catch {
            errorText = error.localizedDescription
            if groups == nil { groups = [] }
        }
    }
}

private struct FeishuGroupEditor: View {
    let workspace: WorkspaceStore
    let app: FeishuAppView
    let group: FeishuGroup
    let cancel: () -> Void
    let saved: (FeishuGroup) -> Void
    @State private var trigger: String
    @State private var replyMode: String
    @State private var context: String
    @State private var aliasesText: String
    @State private var directThresholdText: String
    @State private var interactionStyle: String
    @State private var observeSocial: Bool
    @State private var banterEnabled: Bool
    @State private var banterThresholdText: String
    @State private var jevContextCount: Int
    @State private var botContextCount: Int
    @State private var shortAckMaxLen: Int
    @State private var stopwordsText: String
    @State private var ignoreMentionOthers: Bool
    @State private var ignoreOtherBots: Bool
    @State private var advancedOpen = false
    @State private var busy = false
    @State private var errorText: String?

    init(workspace: WorkspaceStore, app: FeishuAppView, group: FeishuGroup, cancel: @escaping () -> Void, saved: @escaping (FeishuGroup) -> Void) {
        self.workspace = workspace; self.app = app; self.group = group; self.cancel = cancel; self.saved = saved
        let jev = group.jevConfig
        _trigger = State(initialValue: group.trigger)
        _replyMode = State(initialValue: group.replyMode)
        _context = State(initialValue: group.context)
        _aliasesText = State(initialValue: jev.aliases.joined(separator: ", "))
        _directThresholdText = State(initialValue: String(format: "%.2f", jev.directThreshold))
        _interactionStyle = State(initialValue: jev.interactionStyle)
        _observeSocial = State(initialValue: jev.observeSocial)
        _banterEnabled = State(initialValue: jev.banterEnabled)
        _banterThresholdText = State(initialValue: String(format: "%.2f", jev.banterThreshold))
        _jevContextCount = State(initialValue: jev.jevContextCount)
        _botContextCount = State(initialValue: jev.botContextCount)
        _shortAckMaxLen = State(initialValue: jev.shortAckMaxLen)
        _stopwordsText = State(initialValue: jev.shortAckStopwords.joined(separator: ", "))
        _ignoreMentionOthers = State(initialValue: jev.ignoreMentionOthers)
        _ignoreOtherBots = State(initialValue: jev.ignoreOtherBots)
    }

    private func splitList(_ raw: String) -> [String] {
        raw.components(separatedBy: CharacterSet(charactersIn: ",，、\n\r"))
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
    }

    private var draftJevConfig: FeishuJevConfig {
        let base = group.jevConfig
        let direct = Double(directThresholdText.trimmingCharacters(in: .whitespaces)) ?? base.directThreshold
        let banter = Double(banterThresholdText.trimmingCharacters(in: .whitespaces)) ?? base.banterThreshold
        return FeishuJevConfig(
            aliases: splitList(aliasesText),
            directThreshold: min(0.99, max(0.05, direct)),
            banterThreshold: min(1.0, max(0.05, banter)),
            interactionStyle: interactionStyle,
            observeSocial: observeSocial,
            banterEnabled: banterEnabled,
            jevContextCount: min(20, max(1, jevContextCount)),
            botContextCount: min(30, max(1, botContextCount)),
            shortAckMaxLen: min(10, max(0, shortAckMaxLen)),
            shortAckStopwords: splitList(stopwordsText),
            ignoreMentionOthers: ignoreMentionOthers,
            ignoreOtherBots: ignoreOtherBots
        )
    }

    private var jevDirty: Bool { draftJevConfig != group.jevConfig }
    private var dirty: Bool { !group.claimed || trigger != group.trigger || replyMode != group.replyMode || context != group.context || jevDirty }

    private var canOpen: Bool { group.claimed || (app.ownerBound && app.enabled) }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            setting("回复时机", options: FeishuGroup.triggers, selection: $trigger)
            if trigger == "jev" {
                setting("互动风格", options: [
                    ("quiet", "安静", "以文字答疑为主，偶尔回应点名"),
                    ("natural", "自然", "合适时点赞或发表情包"),
                    ("lively", "活跃", "更常参与群里的轻松互动")
                ], selection: $interactionStyle)
                if !group.jevKeyConfigured {
                    Text("未配置 TYPESAFE_API_KEY，当前仅 @ 与回复触发。")
                        .font(.caption).foregroundStyle(Theme.danger).padding(.bottom, 6)
                }
                Divider().overlay(Theme.border)
                Text("群内别名").font(.subheadline.weight(.medium)).padding(.top, 8).padding(.bottom, 4)
                TextField("可选，逗号分隔，例如：Man, 暴躁老哥", text: $aliasesText)
                    .font(.subheadline).textFieldStyle(.roundedBorder).disabled(busy)
                    .accessibilityLabel("群内别名")
                DisclosureGroup("高级规则", isExpanded: $advancedOpen) {
                    VStack(alignment: .leading, spacing: 8) {
                        HStack(spacing: 10) {
                            VStack(alignment: .leading, spacing: 2) {
                                Text("点名/追问阈值").font(.caption).foregroundStyle(Theme.muted)
                                TextField("0.35", text: $directThresholdText).font(.subheadline).textFieldStyle(.roundedBorder).disabled(busy)
                            }
                            VStack(alignment: .leading, spacing: 2) {
                                Text("插科打诨阈值").font(.caption).foregroundStyle(Theme.muted)
                                TextField("0.81", text: $banterThresholdText).font(.subheadline).textFieldStyle(.roundedBorder).disabled(busy || !banterEnabled)
                            }
                        }
                        Stepper("Jev 上下文条数：\(jevContextCount)", value: $jevContextCount, in: 1...20).font(.caption).disabled(busy)
                        Stepper("助手上下文条数：\(botContextCount)", value: $botContextCount, in: 1...30).font(.caption).disabled(busy)
                        Stepper("短应答字数上限：\(shortAckMaxLen)", value: $shortAckMaxLen, in: 0...10).font(.caption).disabled(busy)
                        Toggle("仅记录点赞、表情包和接话建议", isOn: $observeSocial).font(.caption).disabled(busy)
                        Toggle("允许插科打诨", isOn: $banterEnabled).font(.caption).disabled(busy)
                        Toggle("只 @ 别人时不插话", isOn: $ignoreMentionOthers).font(.caption).disabled(busy)
                        Toggle("忽略其他机器人", isOn: $ignoreOtherBots).font(.caption).disabled(busy)
                        VStack(alignment: .leading, spacing: 4) {
                            Text("短应答过滤词").font(.caption).foregroundStyle(Theme.muted)
                            TextField("逗号分隔", text: $stopwordsText, axis: .vertical)
                                .font(.caption).textFieldStyle(.roundedBorder).lineLimit(1...3).disabled(busy)
                        }
                    }
                    .padding(.top, 6)
                }
                .font(.caption.weight(.medium))
                .padding(.vertical, 8)
            }
            Divider().overlay(Theme.border)
            if group.isTopicGroup {
                HStack {
                    Text("回复方式").font(.subheadline.weight(.medium))
                    Spacer()
                    Text("话题内回复").font(.caption).foregroundStyle(Theme.muted)
                }.padding(.vertical, 8)
            } else {
                setting("回复方式", options: FeishuGroup.replyModes, selection: $replyMode)
            }
            Divider().overlay(Theme.border)
            HStack {
                Text("群聊提示词").font(.subheadline.weight(.medium))
                Spacer()
                if !context.isEmpty {
                    Text("\(context.count) / \(FeishuGroup.contextLimit)").font(.caption).foregroundStyle(Theme.muted)
                }
            }.padding(.vertical, 7)
            TextField("可选，例如：回答先给结论", text: $context, axis: .vertical)
                .font(.subheadline).textFieldStyle(.roundedBorder).lineLimit(2...5)
                .onChange(of: context) { _, value in
                    if value.count > FeishuGroup.contextLimit { context = String(value.prefix(FeishuGroup.contextLimit)) }
                }
                .accessibilityLabel("群聊提示词").disabled(busy)
            if let errorText {
                Text(errorText).font(.caption).foregroundStyle(Theme.danger).textSelection(.enabled).padding(.top, 6)
            }
            if !group.claimed {
                Text(!app.ownerBound ? "先绑定应用主人，再向群成员开放。" : !app.enabled ? "启用飞书应用后，可向群成员开放。" : "保存设置后，群成员可按所选规则触发助手。")
                    .font(.caption).foregroundStyle(Theme.muted).padding(.top, 8)
            }
            HStack(spacing: 8) {
                Spacer()
                Button("取消", action: cancel).disabled(busy)
                Button(busy ? "保存中…" : group.claimed ? "保存" : "允许群成员使用") { Task { await save() } }
                    .primaryProminentButton().disabled(busy || !dirty || !canOpen)
            }.padding(.top, 8)
        }
        .padding(10)
        .background(Theme.secondary.opacity(0.5), in: RoundedRectangle(cornerRadius: 10))
    }

    private func setting(_ title: String, options: [(id: String, title: String, hint: String)], selection: Binding<String>) -> some View {
        HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(.subheadline.weight(.medium))
                if let hint = options.first(where: { $0.id == selection.wrappedValue })?.hint {
                    Text(hint).font(Theme.font(12)).foregroundStyle(Theme.muted)
                }
            }
            Spacer(minLength: 4)
            ToneSelectField(
                label: title,
                selection: selection,
                options: options.map { ToneSelectOption(value: $0.id, title: $0.title, detail: $0.hint) },
                showsLabel: false,
                disabled: busy,
                compact: true
            )
            .frame(maxWidth: 156)
        }
        .padding(.vertical, 7)
    }

    private func save() async {
        busy = true; errorText = nil
        defer { busy = false }
        let jevPayload: FeishuJevConfig? = (trigger == "jev" || jevDirty) ? draftJevConfig : nil
        do { saved(try await workspace.saveFeishuGroup(appID: app.id, group: group, trigger: trigger, replyInThread: replyMode == "thread", context: context.trimmingCharacters(in: .whitespacesAndNewlines), jevConfig: jevPayload)) }
        catch { errorText = error.localizedDescription }
    }
}
