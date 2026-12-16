import SwiftUI
import NexClientKit

/// Small brand-tinted capsule placed right after the main Bot's name in contact rows.
struct MainBotBadge: View {
    var body: some View {
        Text("主")
            .font(.system(size: 10.5, weight: .semibold))
            .foregroundStyle(Theme.brandInk)
            .padding(.horizontal, 6)
            .frame(minHeight: 17)
            .background(Theme.brandSoft, in: Capsule())
            .fixedSize()
            .accessibilityLabel("主 Bot")
            #if os(macOS)
            .help("主 Bot")
            #endif
    }
}

/// Shared 工作 tab section showing a Bot's bound project folders (`项目`) and linked CLI Agent sessions (`Agent 会话`).
/// Loads from `GET /api/bots/links?botId=` and hides completely on 403 (non-owner) or 404 (older Core).
struct BotWorkLinksSection: View {
    let workspace: WorkspaceStore
    let botID: String

    @State private var links: BotLinks?
    @State private var loadError: String?
    @State private var hidden = false
    @State private var busy = false
    @State private var projectsError: String?
    @State private var sessionsError: String?

    // Add-project form state
    @State private var addingProject = false
    @State private var draftDeviceId = ""
    @State private var draftCwd = ""
    @State private var draftLabel = ""
    @State private var draftError: String?

    // Candidate picker state
    @State private var pickingCandidate = false
    @State private var confirmingUnlink: BotLinkedSession?

    // Lifecycle & stale-response guards
    @State private var mounted = true
    @State private var requestSerial = 0

    private enum WriteArea { case projects, sessions }

    private var containerRadius: CGFloat {
        #if os(macOS)
        14
        #else
        16
        #endif
    }

    var body: some View {
        Group {
            if !hidden && (links != nil || loadError != nil) {
                VStack(alignment: .leading, spacing: 14) {
                    projectsBlock
                    sessionsBlock
                }
                #if os(macOS)
                .padding(.bottom, 4)
                #endif
            }
        }
        .onAppear { mounted = true }
        .onDisappear { mounted = false }
        .alert(
            "取消关联",
            isPresented: Binding(get: { confirmingUnlink != nil }, set: { if !$0 { confirmingUnlink = nil } }),
            presenting: confirmingUnlink
        ) { session in
            Button("取消", role: .cancel) { confirmingUnlink = nil }
            Button("确认", role: .destructive) {
                confirmingUnlink = nil
                performWrite(area: .sessions) {
                    try await workspace.unlinkBotSession(key: session.key)
                }
            }
        } message: { _ in
            Text("当前派活会被取消，确认取消关联？")
        }
        .task(id: botID) {
            await load()
            while !Task.isCancelled && !hidden {
                do { try await Task.sleep(for: .seconds(10)) } catch { return }
                guard !Task.isCancelled, !hidden else { return }
                await load()
            }
        }
    }

    // MARK: - 项目

    private var projectsBlock: some View {
        let projects = links?.projects ?? []
        let devices = links?.availableDevices ?? []
        return VStack(alignment: .leading, spacing: 6) {
            sectionHeader("项目", trailingTitle: addingProject ? "取消" : "添加", active: addingProject, disabled: links == nil || busy) {
                projectsError = nil
                draftError = nil
                if addingProject {
                    addingProject = false
                } else {
                    draftDeviceId = devices.first?.id ?? ""
                    draftCwd = ""
                    draftLabel = ""
                    addingProject = true
                }
            }

            if addingProject {
                addProjectForm(devices: devices)
            }

            if let links {
                if projects.isEmpty {
                    emptyRow("还没有项目")
                } else {
                    VStack(spacing: 0) {
                        ForEach(Array(projects.enumerated()), id: \.element.id) { index, project in
                            if index > 0 { Divider().overlay(Theme.border).padding(.leading, 14) }
                            projectRow(project, deviceName: links.deviceName(for: project))
                        }
                    }
                    .background(Theme.wash, in: RoundedRectangle(cornerRadius: containerRadius, style: .continuous))
                    .accessibilityLabel("项目列表")
                }
            } else if let loadError {
                errorLine(loadError)
            }

            if let projectsError {
                errorLine(projectsError)
            }
        }
    }

    private func projectRow(_ project: BotProject, deviceName: String) -> some View {
        HStack(spacing: 8) {
            VStack(alignment: .leading, spacing: 3) {
                Text(project.title)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(Theme.foreground)
                    .lineLimit(1)
                Text("\(deviceName) · \(project.cwd)")
                    .font(.caption)
                    .foregroundStyle(Theme.muted)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    #if os(macOS)
                    .help(project.cwd)
                    #endif
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            Button {
                performWrite(area: .projects) {
                    try await workspace.removeBotProject(id: project.id)
                }
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(Theme.muted)
                    .frame(width: 28, height: 28)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(busy)
            .accessibilityLabel("移除项目 \(project.title)")
            #if os(macOS)
            .help("移除")
            #endif
        }
        .padding(.leading, 14)
        .padding(.trailing, 8)
        .padding(.vertical, 10)
        .frame(minHeight: 44)
    }

    private func addProjectForm(devices: [BotLinkDevice]) -> some View {
        let selectedDeviceID = effectiveDeviceID(in: devices)
        let suggestedCwds = links?.suggestedCwds(deviceId: selectedDeviceID) ?? []
        let deviceBinding = Binding<String>(
            get: { selectedDeviceID },
            set: { draftDeviceId = $0 }
        )

        return VStack(alignment: .leading, spacing: 8) {
            // Device picker
            Group {
                if devices.isEmpty {
                    Text("没有设备")
                        .font(.system(size: 12.5))
                        .foregroundStyle(Theme.muted)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 8)
                } else {
                    Picker("设备", selection: deviceBinding) {
                        ForEach(devices) { device in
                            Text(device.online ? device.name : "\(device.name)（离线）")
                                .tag(device.id)
                        }
                    }
                    .labelsHidden()
                    .pickerStyle(.menu)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 4)
                    .disabled(busy)
                    .accessibilityLabel("设备")
                }
            }
            .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))

            // Directory input + existing session folder suggestions
            HStack(spacing: 6) {
                TextField("项目目录的绝对路径", text: $draftCwd)
                    .textFieldStyle(.plain)
                    .font(.system(size: 12.5))
                    .autocorrectionDisabled()
                    #if os(iOS)
                    .textInputAutocapitalization(.never)
                    #endif
                    .disabled(busy)
                    .onChange(of: draftCwd) { _, _ in draftError = nil }
                    .onSubmit { submitProject(devices: devices) }
                    .accessibilityLabel("目录")

                if !suggestedCwds.isEmpty {
                    Menu {
                        ForEach(suggestedCwds, id: \.self) { cwd in
                            Button(cwd) {
                                draftCwd = cwd
                                draftError = nil
                            }
                        }
                    } label: {
                        Image(systemName: "chevron.down")
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(Theme.muted)
                            .frame(width: 24, height: 24)
                            .contentShape(Rectangle())
                    }
                    #if os(macOS)
                    .menuStyle(.borderlessButton)
                    #endif
                    .fixedSize()
                    .disabled(busy)
                    .accessibilityLabel("选择已有目录")
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .strokeBorder(draftError != nil ? Theme.danger : Theme.border, lineWidth: 1)
            )

            // Optional name
            TextField("名称（选填）", text: $draftLabel)
                .textFieldStyle(.plain)
                .font(.system(size: 12.5))
                .disabled(busy)
                .onChange(of: draftLabel) { _, value in
                    if value.count > 80 { draftLabel = String(value.prefix(80)) }
                }
                .onSubmit { submitProject(devices: devices) }
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
                .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
                .accessibilityLabel("名称")

            if let draftError {
                errorLine(draftError)
            }

            HStack(spacing: 8) {
                Spacer(minLength: 0)
                Button("取消") {
                    addingProject = false
                    draftError = nil
                }
                .buttonStyle(.plain)
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(Theme.foreground)
                .padding(.horizontal, 12)
                .frame(height: 30)
                .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .disabled(busy)

                Button {
                    submitProject(devices: devices)
                } label: {
                    HStack(spacing: 5) {
                        if busy { ProgressView().controlSize(.small).scaleEffect(0.75) }
                        Text("添加")
                            .font(.system(size: 12, weight: .semibold))
                    }
                    .foregroundStyle(Theme.primaryForeground)
                    .padding(.horizontal, 14)
                    .frame(height: 30)
                    .background(
                        Theme.primary.opacity(busy || selectedDeviceID.isEmpty ? 0.45 : 1),
                        in: RoundedRectangle(cornerRadius: 8, style: .continuous)
                    )
                }
                .buttonStyle(.plain)
                .disabled(busy || selectedDeviceID.isEmpty)
            }
        }
        .padding(12)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
    }

    // MARK: - Agent 会话

    private var sessionsBlock: some View {
        let sessions = links?.sessions ?? []
        let candidates = links?.candidates ?? []
        return VStack(alignment: .leading, spacing: 6) {
            sectionHeader("Agent 会话")

            if links != nil {
                if sessions.isEmpty {
                    emptyRow("还没有 Agent 会话")
                } else {
                    VStack(spacing: 0) {
                        ForEach(Array(sessions.enumerated()), id: \.element.id) { index, session in
                            if index > 0 { Divider().overlay(Theme.border).padding(.leading, 14) }
                            sessionRow(session)
                        }
                    }
                    .background(Theme.wash, in: RoundedRectangle(cornerRadius: containerRadius, style: .continuous))
                    .accessibilityLabel("Agent 会话列表")
                }

                // Bottom "关联" trigger & candidate picker
                VStack(alignment: .leading, spacing: 6) {
                    Button {
                        sessionsError = nil
                        pickingCandidate.toggle()
                    } label: {
                        HStack(spacing: 5) {
                            Image(systemName: pickingCandidate ? "chevron.up" : "plus")
                                .font(.system(size: 11, weight: .semibold))
                            Text("关联")
                                .font(.system(size: 12, weight: .medium))
                        }
                        .foregroundStyle(pickingCandidate ? Theme.brandInk : Theme.foreground)
                        .padding(.horizontal, 12)
                        .frame(height: 32)
                        .background(pickingCandidate ? Theme.brandSoft : Theme.wash, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                    }
                    .buttonStyle(.plain)
                    .disabled(busy)

                    if pickingCandidate {
                        candidatePicker(candidates: candidates)
                    }
                }
                .padding(.top, 2)
            }

            if let sessionsError {
                errorLine(sessionsError)
            }
        }
    }

    private func sessionRow(_ session: BotLinkedSession) -> some View {
        let badge = session.badge
        let question = session.needsUserQuestion
        let canUnlink = session.origin?.isExplicit == true

        let content = VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 6) {
                Text(session.displayTitle)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(session.gone ? Theme.muted : Theme.foreground)
                    .lineLimit(1)
                Spacer(minLength: 4)
                Text(badge.label)
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(badgeForeground(badge.tone))
                    .padding(.horizontal, 8)
                    .padding(.vertical, 2)
                    .background(badgeBackground(badge.tone), in: Capsule())
                    .fixedSize()
            }

            if !session.gone {
                let subtitle = session.cwd.isEmpty ? session.engineLabel : "\(session.engineLabel) · \(session.cwd)"
                Text(subtitle)
                    .font(.caption)
                    .foregroundStyle(Theme.muted)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    #if os(macOS)
                    .help(session.cwd)
                    #endif
            }

            if let question {
                Text(question)
                    .font(.caption)
                    .foregroundStyle(Theme.muted)
                    .lineLimit(2)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)

        return HStack(spacing: 8) {
            if !session.gone {
                Button {
                    AgentNotifier.shared.onOpenCliSession?(session.key)
                } label: {
                    content.contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("\(session.displayTitle)，\(badge.label)")
                .accessibilityHint("在 Agent 区打开会话")
            } else {
                content
                    .accessibilityElement(children: .combine)
                    .accessibilityLabel("\(session.displayTitle)，\(badge.label)")
            }

            if canUnlink {
                Button {
                    if !session.gone && session.dispatch?.status.isOpen == true {
                        confirmingUnlink = session
                    } else {
                        performWrite(area: .sessions) {
                            try await workspace.unlinkBotSession(key: session.key)
                        }
                    }
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(Theme.muted)
                        .frame(width: 28, height: 28)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .disabled(busy)
                .accessibilityLabel("解除关联 \(session.displayTitle)")
                #if os(macOS)
                .help("解除关联")
                #endif
            }
        }
        .padding(.leading, 14)
        .padding(.trailing, canUnlink ? 8 : 14)
        .padding(.vertical, 10)
        .frame(minHeight: 44)
    }

    @ViewBuilder
    private func candidatePicker(candidates: [BotLinkedSession]) -> some View {
        if candidates.isEmpty {
            Text("没有可关联的会话")
                .font(.caption)
                .foregroundStyle(Theme.muted)
                .padding(.horizontal, 4)
                .padding(.vertical, 2)
        } else {
            VStack(spacing: 0) {
                ForEach(Array(candidates.enumerated()), id: \.element.id) { index, candidate in
                    if index > 0 { Divider().overlay(Theme.border).padding(.leading, 12) }
                    Button {
                        performWrite(area: .sessions, onSuccess: { pickingCandidate = false }) {
                            try await workspace.linkBotSession(botID: botID, key: candidate.key)
                        }
                    } label: {
                        HStack(spacing: 4) {
                            Text(candidate.displayTitle)
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(Theme.foreground)
                                .lineLimit(1)
                            if !candidate.cwd.isEmpty {
                                Text("· \(candidate.cwd)")
                                    .font(.caption)
                                    .foregroundStyle(Theme.muted)
                                    .lineLimit(1)
                                    .truncationMode(.middle)
                            }
                            Spacer(minLength: 0)
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 9)
                        .frame(minHeight: 38, alignment: .leading)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .disabled(busy)
                    .accessibilityLabel("关联会话 \(candidate.displayTitle)")
                    #if os(macOS)
                    .help(candidate.cwd)
                    #endif
                }
            }
            .background(Theme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
            .accessibilityLabel("可关联的会话")
        }
    }

    // MARK: - Helpers

    private func sectionHeader(
        _ title: String,
        trailingTitle: String? = nil,
        active: Bool = false,
        disabled: Bool = false,
        action: (() -> Void)? = nil
    ) -> some View {
        HStack {
            Text(title)
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(Theme.muted)
            Spacer()
            if let trailingTitle, let action {
                Button(action: action) {
                    Text(trailingTitle)
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(active ? Theme.brandInk : Theme.muted)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 3)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .disabled(disabled)
            }
        }
        .padding(.horizontal, 2)
        .padding(.top, 8)
    }

    private func emptyRow(_ text: String) -> some View {
        HStack {
            Text(text)
                .font(.footnote)
                .foregroundStyle(Theme.muted)
            Spacer()
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .background(Theme.wash, in: RoundedRectangle(cornerRadius: containerRadius, style: .continuous))
    }

    private func errorLine(_ text: String) -> some View {
        Text(text)
            .font(.caption)
            .foregroundStyle(Theme.danger)
            .textSelection(.enabled)
            .padding(.horizontal, 2)
    }

    private func badgeForeground(_ tone: BotLinkTone) -> Color {
        switch tone {
        case .running: Theme.brandInk
        case .attention: Theme.approval
        case .muted: Theme.muted
        }
    }

    private func badgeBackground(_ tone: BotLinkTone) -> Color {
        switch tone {
        case .running: Theme.brandSoft
        case .attention: Theme.approvalSoft
        case .muted: Theme.secondary
        }
    }

    private func effectiveDeviceID(in devices: [BotLinkDevice]) -> String {
        if devices.contains(where: { $0.id == draftDeviceId }) { return draftDeviceId }
        return devices.first?.id ?? ""
    }

    private func submitProject(devices: [BotLinkDevice]) {
        guard !busy else { return }
        if let problem = BotProjectFolder.problem(draftCwd) {
            draftError = problem
            return
        }
        let deviceId = effectiveDeviceID(in: devices)
        guard !deviceId.isEmpty else { return }
        draftError = nil
        let cwd = draftCwd
        let label = draftLabel
        performWrite(area: .projects, onSuccess: {
            addingProject = false
            draftCwd = ""
            draftLabel = ""
            draftError = nil
        }) {
            _ = try await workspace.addBotProject(botID: botID, deviceId: deviceId, cwd: cwd, label: label)
        }
    }

    private func performWrite(
        area: WriteArea,
        onSuccess: (@MainActor () -> Void)? = nil,
        _ action: @escaping @MainActor () async throws -> Void
    ) {
        guard !busy else { return }
        busy = true
        switch area {
        case .projects: projectsError = nil
        case .sessions: sessionsError = nil
        }
        Task {
            do {
                try await action()
            } catch {
                guard mounted else { return }
                let failure = CoreError.wrap(error)
                if !failure.isCancellation {
                    switch area {
                    case .projects: projectsError = failure.message
                    case .sessions: sessionsError = failure.message
                    }
                }
                busy = false
                return
            }
            guard mounted else { return }
            await load()
            guard mounted else { return }
            busy = false
            onSuccess?()
        }
    }

    private func load() async {
        requestSerial += 1
        let serial = requestSerial
        do {
            let next = try await workspace.botLinks(botID: botID)
            guard !Task.isCancelled, mounted, serial == requestSerial else { return }
            links = next
            loadError = nil
            hidden = false
        } catch {
            guard !Task.isCancelled, mounted, serial == requestSerial else { return }
            let failure = CoreError.wrap(error)
            if failure.isCancellation { return }
            if failure.status == 403 || (failure.status == 404 && links == nil) {
                links = nil
                loadError = nil
                hidden = true
                return
            }
            loadError = failure.message
        }
    }
}
