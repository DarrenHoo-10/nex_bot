import SwiftUI
import UniformTypeIdentifiers
import NexClientKit
#if os(iOS)
import PhotosUI
#endif

enum CreateHubMode: Hashable {
    case menu
    case bot
    case group
}

/// Unified Liquid Glass modal for creating an assistant or a group in place.
struct CreateHubSheet: View {
    let workspace: WorkspaceStore
    var initialMode: CreateHubMode = .menu
    var onBotCreated: (String) -> Void
    var onGroupCreated: (String) -> Void

    @Environment(\.dismiss) private var dismiss
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    @State private var mode: CreateHubMode
    @State private var externalLaunch: ExternalBotLaunchTarget?
    @State private var connectedBotID: String?
    // Bot draft
    @State private var appearance: AgentAppearance = .plush(.blue)
    @State private var uploadedCustomID: String?
    @State private var jumping = false
    @State private var jumpTick = 0
    @State private var botName = ""
    @State private var botInstructions = ""
    @State private var uploading = false
    @State private var pickingFile = false
    #if os(iOS)
    @State private var pickingPhotos = false
    @State private var photoItem: PhotosPickerItem?
    @State private var detent: PresentationDetent = .medium
    #endif
    // Group draft
    @State private var groupName = ""
    @State private var members: [String] = []
    @State private var managers: [String] = []
    @State private var angles: [String: String] = [:]
    @State private var groupMutation = NativeGroupMutation()
    // Shared status
    @State private var saving = false
    @State private var errorText: String?

    init(
        workspace: WorkspaceStore,
        initialMode: CreateHubMode = .menu,
        onBotCreated: @escaping (String) -> Void,
        onGroupCreated: @escaping (String) -> Void
    ) {
        self.workspace = workspace
        self.initialMode = initialMode
        self.onBotCreated = onBotCreated
        self.onGroupCreated = onGroupCreated
        _mode = State(initialValue: initialMode)
        #if os(iOS)
        _detent = State(initialValue: initialMode == .menu ? .medium : .large)
        #endif
    }

    private var busy: Bool { saving || uploading }
    private var canGoBack: Bool { initialMode == .menu && mode != .menu }

    private var shownCustomID: String? {
        if case .custom(let id) = appearance { return id }
        return uploadedCustomID
    }

    private var stageLabel: String {
        if uploading { return "上传中…" }
        switch appearance {
        case .plush(let avatar): return avatar.name
        case .custom: return "自定义头像"
        case .external: return "官方头像"
        }
    }

    private var auraColor: Color {
        switch mode {
        case .menu: return Theme.brand
        case .bot: return appearance.accent
        case .group: return Color(hex: 0x23C590)
        }
    }

    private var pickedBots: [Bot] {
        workspace.bots.filter { members.contains($0.id) }
    }

    var body: some View {
        ZStack(alignment: .top) {
            Theme.card.ignoresSafeArea()
            RadialGradient(
                colors: [auraColor.opacity(0.20), .clear],
                center: .top,
                startRadius: 8,
                endRadius: 210
            )
            .frame(height: 210)
            .allowsHitTesting(false)
            .animation(.easeInOut(duration: 0.28), value: mode)
            .animation(.easeInOut(duration: 0.28), value: appearance)

            VStack(spacing: 0) {
                header
                switch mode {
                case .menu:
                    entryBody
                    HStack(spacing: 16) {
                        Button {
                            externalLaunch = ExternalBotLaunchTarget(platform: "grok")
                        } label: {
                            AgentAvatar(appearance: .external("grok"), size: 36)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("接入 Grok Bot")

                        Button {
                            externalLaunch = ExternalBotLaunchTarget(platform: "muse")
                        } label: {
                            AgentAvatar(appearance: .external("muse"), size: 36)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("接入 Muse")

                        Button {
                            externalLaunch = ExternalBotLaunchTarget(platform: "dot")
                        } label: {
                            AgentAvatar(appearance: .external("dot"), size: 36)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("接入 Dot")
                    }
                    .frame(maxWidth: .infinity, alignment: .center)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 10)
                    .background(Theme.wash, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
                    .padding(.horizontal, 18)
                    .padding(.bottom, 16)
                case .bot:
                    botBody
                    footer(submitTitle: saving ? "创建中…" : "创建助手", disabled: busy || botName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty) {
                        Task { await createBot() }
                    }
                case .group:
                    groupBody
                    footer(submitTitle: saving ? "创建中…" : "创建群组", disabled: busy || groupName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty) {
                        Task { await createGroup() }
                    }
                }
            }
        }
        .sheet(item: $externalLaunch, onDismiss: {
            guard let id = connectedBotID else { return }
            onBotCreated(id)
            dismiss()
        }) { target in
            ExternalBotSheet(workspace: workspace, initialPlatform: target.platform) { connectedBotID = $0 }
        }
        .environment(workspace)
        .interactiveDismissDisabled(busy)
        #if os(macOS)
        .frame(width: mode == .menu ? 424 : 444)
        .frame(minHeight: mode == .menu ? 318 : 480, maxHeight: 640)
        #else
        .presentationDetents(initialMode == .menu ? [.medium, .large] : [.large], selection: $detent)
        .presentationDragIndicator(.hidden)
        .presentationCornerRadius(26)
        .photosPicker(isPresented: $pickingPhotos, selection: $photoItem, matching: .images)
        .onChange(of: photoItem) { _, picked in
            guard let picked else { return }
            photoItem = nil
            Task {
                guard let data = try? await picked.loadTransferable(type: Data.self) else {
                    errorText = "无法读取所选图片"
                    return
                }
                await uploadRawImage(data)
            }
        }
        #endif
        .fileImporter(isPresented: $pickingFile, allowedContentTypes: [.image], allowsMultipleSelection: false) { result in
            switch result {
            case .failure(let cause):
                errorText = cause.localizedDescription
            case .success(let urls):
                guard let url = urls.first else { return }
                let permitted = url.startAccessingSecurityScopedResource()
                defer { if permitted { url.stopAccessingSecurityScopedResource() } }
                if let size = try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize, size > 32 * 1024 * 1024 {
                    errorText = "图片不能超过 10 MB"
                    return
                }
                guard let data = try? Data(contentsOf: url, options: .mappedIfSafe) else {
                    errorText = "无法读取所选图片"
                    return
                }
                Task { await uploadRawImage(data) }
            }
        }
    }

    // MARK: - Header

    private var header: some View {
        HStack {
            if canGoBack {
                Button {
                    switchMode(.menu)
                } label: {
                    Image(systemName: "chevron.left")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(Theme.muted)
                        .frame(width: 32, height: 32)
                        .contentShape(Circle()).hitSlop()
                }
                .buttonStyle(.plain)
                .disabled(busy)
                .accessibilityLabel("返回")
            } else {
                Color.clear.frame(width: 32, height: 32)
            }

            Spacer()

            if mode != .menu {
                Text(mode == .bot ? "创建助手" : "新建群组")
                    .font(Theme.font(15, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
            }

            Spacer()

            Button {
                dismiss()
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(Theme.muted)
                    .frame(width: 32, height: 32)
                    .contentShape(Circle()).hitSlop()
            }
            .buttonStyle(.plain)
            .disabled(busy)
            .keyboardShortcut(.cancelAction)
            .accessibilityLabel("关闭")
        }
        .padding(.horizontal, 14)
        .padding(.top, 12)
        .padding(.bottom, mode == .menu ? 4 : 6)
    }

    // MARK: - 1. Entry Bento Showcase

    private var entryBody: some View {
        HStack(spacing: 12) {
            entryTile(
                title: "创建助手",
                subtitle: "独立对话与记忆",
                tint: Theme.brand
            ) {
                PlushAvatarBody(avatar: .blue, state: .idle, size: 80, animated: !reduceMotion, onKey: true)
                    .shadow(color: Theme.brand.opacity(0.22), radius: 10, y: 6)
            } action: {
                switchMode(.bot)
            }

            entryTile(
                title: "新建群组",
                subtitle: "多助手协作",
                tint: Color(hex: 0x23C590)
            ) {
                ZStack {
                    AgentAvatar(appearance: .plush(.apricot), size: 52)
                        .offset(x: -26, y: 4)
                    AgentAvatar(appearance: .plush(.iris), size: 52)
                        .offset(x: 26, y: 4)
                    AgentAvatar(appearance: .plush(.green), size: 62, animated: !reduceMotion)
                        .offset(y: -4)
                }
                .frame(width: 112, height: 80)
            } action: {
                switchMode(.group)
            }
        }
        .padding(.horizontal, 18)
        .padding(.top, 6)
        .padding(.bottom, 22)
    }

    private func entryTile<Art: View>(
        title: String,
        subtitle: String,
        tint: Color,
        @ViewBuilder art: () -> Art,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            VStack(spacing: 0) {
                art()
                    .frame(height: 86)
                    .padding(.bottom, 10)
                Text(title)
                    .font(Theme.font(15, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
                    .padding(.bottom, 4)
                Text(subtitle)
                    .font(Theme.font(12))
                    .foregroundStyle(Theme.muted)
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 20)
            .padding(.horizontal, 12)
            .background {
                RoundedRectangle(cornerRadius: 20, style: .continuous)
                    .fill(Theme.secondary.opacity(0.65))
                    .overlay {
                        RadialGradient(
                            colors: [tint.opacity(0.14), .clear],
                            center: .top,
                            startRadius: 4,
                            endRadius: 110
                        )
                        .clipShape(RoundedRectangle(cornerRadius: 20, style: .continuous))
                    }
            }
            .overlay(
                RoundedRectangle(cornerRadius: 20, style: .continuous)
                    .strokeBorder(Theme.borderStrong, lineWidth: 1)
            )
            .contentShape(RoundedRectangle(cornerRadius: 20, style: .continuous))
        }
        .buttonStyle(.plain)
    }

    // MARK: - 2A. Create Bot

    private var botBody: some View {
        ScrollView {
            VStack(spacing: 16) {
                VStack(spacing: 8) {
                    Button {
                        if case .custom = appearance {
                            #if os(macOS)
                            pickingFile = true
                            #else
                            pickingPhotos = true
                            #endif
                        } else {
                            jumping = true
                            jumpTick += 1
                        }
                    } label: {
                        ZStack {
                            Circle()
                                .fill(appearance.accent.opacity(0.22))
                                .frame(width: 88, height: 88)
                                .blur(radius: 16)
                            switch appearance {
                            case .plush(let avatar):
                                PlushAvatarBody(
                                    avatar: avatar,
                                    state: jumping ? .done : .idle,
                                    size: 118,
                                    animated: !reduceMotion,
                                    onKey: true
                                )
                                .id(jumpTick)
                            case .external, .custom:
                                AgentAvatar(appearance: appearance, size: 88)
                            }
                        }
                        .frame(width: 122, height: 118)
                        .contentShape(Circle())
                    }
                    .buttonStyle(.plain)
                    .disabled(busy)
                    .task(id: jumpTick) {
                        guard jumping else { return }
                        try? await Task.sleep(for: .milliseconds(920))
                        jumping = false
                    }

                    Text(stageLabel)
                        .font(Theme.font(12, weight: .semibold))
                        .foregroundStyle(Theme.muted)

                    avatarDock
                }

                VStack(alignment: .leading, spacing: 12) {
                    VStack(alignment: .leading, spacing: 6) {
                        HStack {
                            Text("名字").font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.muted)
                            Spacer()
                            if !botName.isEmpty {
                                Text("\(botName.count)/80")
                                    .font(Theme.font(11).monospacedDigit())
                                    .foregroundStyle(Theme.muted.opacity(0.75))
                            }
                        }
                        TextField("给新助手起个名字", text: $botName)
                            .textFieldStyle(.plain)
                            .font(Theme.font(15, weight: .medium))
                            .padding(.horizontal, 14)
                            .padding(.vertical, 11)
                            .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
                            .onChange(of: botName) { _, value in
                                if value.count > 80 { botName = String(value.prefix(80)) }
                            }
                            .accessibilityLabel("名字")
                    }

                    VStack(alignment: .leading, spacing: 6) {
                        HStack {
                            Text("身份与职责").font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.muted)
                            Spacer()
                            Text("选填").font(Theme.font(11)).foregroundStyle(Theme.muted.opacity(0.75))
                        }
                        MultilinePlaceholderEditor(
                            placeholder: "角色、职责或偏好的沟通方式",
                            text: $botInstructions,
                            fontSize: 13.5,
                            placeholderColor: Theme.muted.opacity(0.65),
                            horizontalInset: 14,
                            verticalInset: 11,
                            accessibilityLabelText: "身份与职责"
                        )
                        .frame(minHeight: 88, maxHeight: 130)
                        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
                    }
                }

                if let errorText {
                    Text(errorText)
                        .font(Theme.font(12.5))
                        .foregroundStyle(Theme.danger)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            .padding(.horizontal, 18)
            .padding(.top, 4)
            .padding(.bottom, 18)
        }
    }

    /// Single-row 7-column dock (6 official plush + 1 custom upload slot), no horizontal scroll.
    private var avatarDock: some View {
        LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 4), count: 7), spacing: 4) {
            ForEach(PlushAvatar.allCases, id: \.self) { avatar in
                let active = appearance == .plush(avatar)
                Button {
                    jumping = false
                    appearance = .plush(avatar)
                } label: {
                    AgentAvatar(appearance: .plush(avatar), size: 32)
                        .frame(maxWidth: .infinity)
                        .aspectRatio(1, contentMode: .fit)
                        .background(active ? Theme.card : .clear, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 11, style: .continuous)
                                .strokeBorder(active ? AppearanceChoice.plush(avatar).accent : .clear, lineWidth: 1.5)
                        )
                        .contentShape(RoundedRectangle(cornerRadius: 11, style: .continuous))
                }
                .buttonStyle(.plain)
                .disabled(busy)
                .accessibilityLabel(avatar.name)
                .accessibilityAddTraits(active ? .isSelected : [])
            }

            customAvatarSlot
        }
        .padding(5)
        .background(Theme.wash, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
        .frame(maxWidth: 356)
    }

    @ViewBuilder
    private var customAvatarSlot: some View {
        if let customID = shownCustomID {
            let active = appearance == .custom(customID)
            #if os(iOS)
            if active {
                Menu {
                    Button("相册选择", systemImage: "photo.on.rectangle.angled") { pickingPhotos = true }
                    Button("选择文件", systemImage: "folder") { pickingFile = true }
                } label: {
                    customAvatarChipLabel(id: customID, active: true)
                }
                .disabled(busy)
            } else {
                Button {
                    jumping = false
                    appearance = .custom(customID)
                } label: {
                    customAvatarChipLabel(id: customID, active: false)
                }
                .buttonStyle(.plain)
                .disabled(busy)
            }
            #else
            Button {
                if active {
                    pickingFile = true
                } else {
                    jumping = false
                    appearance = .custom(customID)
                }
            } label: {
                customAvatarChipLabel(id: customID, active: active)
            }
            .buttonStyle(.plain)
            .disabled(busy)
            #endif
        } else {
            #if os(iOS)
            Menu {
                Button("相册选择", systemImage: "photo.on.rectangle.angled") { pickingPhotos = true }
                Button("选择文件", systemImage: "folder") { pickingFile = true }
            } label: {
                uploadChipLabel
            }
            .disabled(busy)
            .accessibilityLabel("上传自定义头像")
            #else
            Button { pickingFile = true } label: { uploadChipLabel }
                .buttonStyle(.plain)
                .disabled(busy)
                .accessibilityLabel("上传自定义头像")
            #endif
        }
    }

    private func customAvatarChipLabel(id: String, active: Bool) -> some View {
        ZStack(alignment: .bottomTrailing) {
            AgentAvatar(appearance: .custom(id), size: 30)
                .frame(maxWidth: .infinity)
                .aspectRatio(1, contentMode: .fit)
                .background(active ? Theme.card : .clear, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 11, style: .continuous)
                        .strokeBorder(active ? Theme.brand : .clear, lineWidth: 1.5)
                )
            Image(systemName: "plus")
                .font(.system(size: 7, weight: .bold))
                .foregroundStyle(Theme.card)
                .frame(width: 14, height: 14)
                .background(Theme.foreground, in: Circle())
                .offset(x: 2, y: 2)
        }
    }

    private var uploadChipLabel: some View {
        Group {
            if uploading {
                ProgressView().controlSize(.small)
            } else {
                Image(systemName: "arrow.up.circle")
                    .font(.system(size: 15, weight: .medium))
                    .foregroundStyle(Theme.muted)
            }
        }
        .frame(maxWidth: .infinity)
        .aspectRatio(1, contentMode: .fit)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 11, style: .continuous)
                .strokeBorder(Theme.borderStrong, style: StrokeStyle(lineWidth: 1.2, dash: [3, 3]))
        )
    }

    // MARK: - 2B. Create Group

    private var groupBody: some View {
        ScrollView {
            VStack(spacing: 16) {
                VStack(spacing: 12) {
                    if pickedBots.isEmpty {
                        Circle()
                            .strokeBorder(Theme.borderStrong, style: StrokeStyle(lineWidth: 1.5, dash: [4, 4]))
                            .frame(width: 54, height: 54)
                            .overlay {
                                Image(systemName: "person.2")
                                    .font(.system(size: 18))
                                    .foregroundStyle(Theme.muted)
                            }
                    } else {
                        HStack(spacing: -12) {
                            ForEach(pickedBots.prefix(5)) { bot in
                                AgentAvatar(appearance: .of(bot, firstID: workspace.firstCreatedBotID), size: 42)
                                    .padding(4)
                                    .background(Theme.card, in: Circle())
                                    .overlay(Circle().strokeBorder(Theme.border, lineWidth: 1))
                                    .shadow(color: Theme.shadowInk.opacity(0.14), radius: 6, y: 3)
                            }
                        }
                        .frame(minHeight: 54)
                    }

                    TextField("输入群组名称", text: $groupName)
                        .textFieldStyle(.plain)
                        .multilineTextAlignment(.center)
                        .font(Theme.font(15.5, weight: .medium))
                        .padding(.horizontal, 14)
                        .padding(.vertical, 11)
                        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
                        .onChange(of: groupName) { _, value in
                            if value.count > 100 { groupName = String(value.prefix(100)) }
                        }
                        .accessibilityLabel("群组名称")
                }

                VStack(alignment: .leading, spacing: 8) {
                    HStack {
                        Text("群成员").font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.muted)
                        Spacer()
                        Text("已选 \(members.count)").font(Theme.font(11.5)).foregroundStyle(Theme.muted.opacity(0.8))
                    }

                    VStack(spacing: 7) {
                        ForEach(workspace.bots) { bot in
                            GroupMemberRosterRow(
                                bot: bot,
                                angles: $angles,
                                appearance: .of(bot, firstID: workspace.firstCreatedBotID),
                                selected: members.contains(bot.id),
                                isManager: members.contains(bot.id) && managers.contains(bot.id),
                                disabled: busy,
                                onToggleMember: { toggleMember(bot.id) },
                                onToggleManager: { toggleManager(bot.id) }
                            )
                        }
                        if workspace.bots.isEmpty {
                            Text("暂无可用助手")
                                .font(Theme.font(13))
                                .foregroundStyle(Theme.muted)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 16)
                        }
                    }
                }

                if let errorText {
                    Text(errorText)
                        .font(Theme.font(12.5))
                        .foregroundStyle(Theme.danger)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            .padding(.horizontal, 18)
            .padding(.top, 4)
            .padding(.bottom, 18)
        }
    }

    // MARK: - Footer

    private func footer(submitTitle: String, disabled: Bool, submit: @escaping () -> Void) -> some View {
        VStack(spacing: 0) {
            Divider().overlay(Theme.border)
            HStack(spacing: 8) {
                Spacer()
                Button("取消") { dismiss() }
                    .buttonStyle(.plain)
                    .font(Theme.font(13.5, weight: .medium))
                    .foregroundStyle(Theme.foreground)
                    .padding(.horizontal, 16)
                    .frame(height: 38)
                    .background(Theme.wash, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .disabled(busy)

                Button(submitTitle, action: submit)
                    .buttonStyle(.plain)
                    .font(Theme.font(13.5, weight: .semibold))
                    .foregroundStyle(Theme.primaryForeground)
                    .padding(.horizontal, 20)
                    .frame(height: 38)
                    .background(Theme.primary.opacity(disabled ? 0.4 : 1), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .disabled(disabled)
                    .keyboardShortcut(.defaultAction)
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 12)
        }
    }

    // MARK: - Actions

    private func switchMode(_ next: CreateHubMode) {
        guard !busy else { return }
        errorText = nil
        withAnimation(.easeInOut(duration: 0.2)) {
            mode = next
            #if os(iOS)
            detent = next == .menu ? .medium : .large
            #endif
        }
    }

    private func toggleMember(_ id: String) {
        if let idx = members.firstIndex(of: id) {
            members.remove(at: idx)
            managers.removeAll { $0 == id }
        } else {
            members.append(id)
        }
    }

    private func toggleManager(_ id: String) {
        if let idx = managers.firstIndex(of: id) {
            managers.remove(at: idx)
        } else {
            managers.append(id)
        }
    }

    private func uploadRawImage(_ raw: Data) async {
        guard !busy else { return }
        uploading = true
        errorText = nil
        defer { uploading = false }
        do {
            let payload = try AvatarUpload.prepareUploadData(raw)
            let id = try await workspace.uploadBotAvatar(data: payload)
            uploadedCustomID = id
            appearance = .custom(id)
            jumping = false
        } catch {
            errorText = CoreError.wrap(error).message
        }
    }

    private func createBot() async {
        let trimmed = botName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !busy, !trimmed.isEmpty else { return }
        saving = true
        errorText = nil
        defer { saving = false }
        do {
            let id = try await workspace.createAgent(
                name: String(trimmed.prefix(80)),
                instructions: botInstructions,
                appearance: appearance
            )
            dismiss()
            onBotCreated(id)
        } catch {
            errorText = CoreError.wrap(error).message
        }
    }

    private func createGroup() async {
        let trimmed = groupName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !busy, !trimmed.isEmpty else { return }
        saving = true
        errorText = nil
        defer { saving = false }
        let fields: GroupFields = [
            "name": .string(String(trimmed.prefix(100))),
            "memberIds": .array(members.map(JSONValue.string)),
            "managerIds": .array(managers.filter(members.contains).map(JSONValue.string)),
            "rules": NativeGroupRules.changes(members: members, angles: angles) ?? .null,
        ]
        let request = groupMutation.body("create", fields)
        do {
            let ack = try await groupRequest(workspace, "create", request, as: NativeGroupAck.self)
            dismiss()
            onGroupCreated(ack.id)
        } catch {
            errorText = CoreError.wrap(error).message
        }
    }
}

/// Shared unified member + inline admin shield row used by CreateHubSheet and NativeGroupEditor.
struct GroupMemberRosterRow: View {
    let bot: Bot
    @Binding var angles: [String: String]
    var canEditAngle = true
    @FocusState private var editingAngle: Bool
    let appearance: AgentAppearance
    let selected: Bool
    var isLead = false
    let isManager: Bool
    var disabled = false
    var onLead: (() -> Void)?
    let onToggleMember: () -> Void
    let onToggleManager: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            member
            if selected && canEditAngle { angleField.padding(.leading, 30) }
        }
        .padding(.vertical, 4)
    }

    private var angleField: some View {
        let example = bot.groupAngle
        let angle = Binding(get: { angles[bot.id] ?? "" }, set: { angles[bot.id] = NativeGroupRules.limitAngle($0) })
        return VStack(alignment: .leading, spacing: 4) {
            TextField(example.isEmpty ? "从哪个角度看" : example, text: angle)
                .focused($editingAngle)
                .textFieldStyle(.plain)
                .font(Theme.font(14)).lineLimit(1)
                .padding(.horizontal, 10).frame(minHeight: 36)
                .background(Theme.inset, in: RoundedRectangle(cornerRadius: 10))
                .chatHitTarget()
                .accessibilityLabel("\(bot.name) 从哪个角度看")
            if editingAngle && angle.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                CollaborationFlow {
                    ForEach(NativeGroupRules.angleIdeas, id: \.self) { idea in
                        Button { angle.wrappedValue = idea } label: {
                            Text(idea).font(Theme.font(13)).foregroundStyle(Theme.foreground)
                                .padding(.horizontal, 10).padding(.vertical, 7)
                                .background(Theme.brandSoft, in: Capsule()).chatHitTarget()
                        }.buttonStyle(TonePressStyle(.button))
                    }
                }
            }
        }
        .disabled(disabled)
    }

    private var member: some View {
        HStack(spacing: 8) {
            Button(action: onToggleMember) {
                HStack(spacing: 10) {
                    ZStack {
                        Circle()
                            .strokeBorder(selected ? Theme.primary : Theme.borderStrong, lineWidth: 1.5)
                            .background(Circle().fill(selected ? Theme.primary : .clear))
                            .frame(width: 20, height: 20)
                        if selected {
                            Image(systemName: "checkmark")
                                .font(.system(size: 10, weight: .bold))
                                .foregroundStyle(Theme.primaryForeground)
                        }
                    }
                    AgentAvatar(appearance: appearance, size: 32)
                    Text(bot.name)
                        .font(Theme.font(13.5, weight: .medium))
                        .foregroundStyle(Theme.foreground)
                        .lineLimit(1)
                    Spacer(minLength: 4)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(disabled)

            if selected {
                if let onLead {
                    chip("负责", on: isLead, action: onLead)
                        .accessibilityLabel(isLead ? "\(bot.name)，负责" : "由\(bot.name)负责")
                }
                chip(isManager ? "管理员" : "管理", symbol: "shield", on: isManager, action: onToggleManager)
                    .accessibilityLabel(isManager ? "取消\(bot.name)管理员权限" : "设为管理员")
            }
        }
        .frame(minHeight: 44)
    }

    private func chip(_ title: String, symbol: String? = nil, on: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 4) {
                if let symbol { Image(systemName: symbol).font(.system(size: 10, weight: .semibold)) }
                Text(title).font(Theme.font(11, weight: .semibold))
            }
            .foregroundStyle(on ? Theme.primaryForeground : Theme.muted)
            .padding(.horizontal, 9)
            .padding(.vertical, 5)
            .background(on ? Theme.primary : Theme.wash, in: Capsule())
            .chatHitTarget()
        }
        .buttonStyle(.plain)
        .disabled(disabled)
    }
}

private struct ExternalBotLaunchTarget: Identifiable {
    let id = UUID()
    let platform: String?
}
