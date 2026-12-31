import SwiftUI
import NexClientKit

private extension Notification.Name {
    static let nexDispatchDefaultsChanged = Notification.Name("nex.dispatchDefaultsChanged")
}

private enum DispatchMode: String, CaseIterable {
    case inherit = "跟随全局"
    case custom = "自定义"
}

private enum DispatchSaveState: Equatable {
    case idle, saving, saved
}

private enum DispatchSheetScope: String, Identifiable {
    case global, bot
    var id: String { rawValue }
}

private func dispatchEngineLabel(_ engine: CliEngine) -> String {
    switch engine {
    case .claude: "Claude"
    case .codex: "Codex"
    case .pi: "Pi"
    case .zcode: "ZCode"
    case .agy: "Antigravity"
    }
}

private func dispatchDeviceLabel(_ deviceID: String?, in devices: [CliDevice]) -> String? {
    guard let deviceID, !deviceID.isEmpty else { return nil }
    return devices.first { $0.id == deviceID }?.name ?? CliDeviceCatalog.unavailableDeviceName
}

private func dispatchTargetSummary(_ target: CliDispatchTarget?, devices: [CliDevice]) -> String {
    guard let target, target.deviceId != nil || target.engine != nil else { return "未设置" }
    var parts: [String] = []
    if let name = dispatchDeviceLabel(target.deviceId, in: devices) { parts.append(name) }
    if let engine = target.engine { parts.append(dispatchEngineLabel(engine)) }
    if !target.model.isEmpty { parts.append(target.model) }
    if !target.effort.isEmpty { parts.append(CliLaunches.effortLabel(target.effort)) }
    return parts.joined(separator: " · ")
}

private func pickCatalogDevice(in devices: [CliDevice], deviceID: String?, engine: CliEngine) -> CliDevice? {
    if let deviceID {
        let exact = devices.first { $0.id == deviceID }
        return (exact?.online == true && (exact?.cliAgents?.engines.contains(engine) ?? false)) ? exact : nil
    }
    return devices.first { $0.online && ($0.cliAgents?.engines.contains(engine) ?? false) && ($0.cliAgents?.features.contains("models") ?? false) }
        ?? devices.first { $0.online && ($0.cliAgents?.engines.contains(engine) ?? false) }
}

private func broadcastDispatchDefaults(_ next: CliDispatchDefaults) {
    NotificationCenter.default.post(name: .nexDispatchDefaultsChanged, object: next)
}

private struct DispatchTargetEditor: View {
    let workspace: WorkspaceStore
    let target: CliDispatchTarget
    let devices: [CliDevice]
    let allowAutoEngine: Bool
    let deviceAutoLabel: String
    let disabled: Bool
    let onChange: (CliDispatchTarget) -> Void

    @State private var catalog: [CliModelOption] = []
    @State private var pickerOpen = false

    private var chosenDevice: CliDevice? {
        guard let id = target.deviceId else { return nil }
        return devices.first { $0.id == id }
    }
    private var catalogDevice: CliDevice? {
        guard let engine = target.engine else { return nil }
        return pickCatalogDevice(in: devices, deviceID: target.deviceId, engine: engine)
    }
    private var modelIDs: [String] { catalog.map(\.id) }
    private var modelNames: [String: String] {
        Dictionary(catalog.map { ($0.id, $0.label.isEmpty ? $0.id : $0.label) }, uniquingKeysWith: { first, _ in first })
    }
    private var efforts: [String] {
        guard let engine = target.engine else { return [] }
        return CliLaunches.efforts(engine: engine, models: catalog, model: target.model)
    }
    private var selectedEffort: String { efforts.contains(target.effort) ? target.effort : "" }
    private var catalogKey: String { "\(target.engine?.rawValue ?? "")|\(catalogDevice?.id ?? "")|\(target.deviceId ?? "")|\(devices.count)" }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            VStack(alignment: .leading, spacing: 6) {
                Text("默认设备").font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.muted)
                let deviceOptions: [ToneSelectOption] = {
                    var list = [ToneSelectOption(value: "", title: deviceAutoLabel)]
                    for device in devices {
                        let engines = device.cliAgents?.engines ?? []
                        let suffix = device.online
                            ? (engines.isEmpty ? "在线" : engines.map(\.rawValue).joined(separator: "/"))
                            : (device.wakeable ? "休眠" : "离线")
                        list.append(ToneSelectOption(value: device.id, title: "\(device.name)（\(suffix)）"))
                    }
                    return list
                }()
                ToneSelectField(
                    label: "默认设备",
                    selection: Binding<String>(
                        get: { target.deviceId ?? "" },
                        set: { onChange(CliDispatchTarget(deviceId: $0.isEmpty ? nil : $0, engine: target.engine, model: target.model, effort: target.effort)) }
                    ),
                    options: deviceOptions,
                    showsLabel: false,
                    placeholder: CliDeviceCatalog.unavailableDeviceName,
                    disabled: disabled,
                    compact: true
                )
            }

            VStack(alignment: .leading, spacing: 6) {
                Text("Harness").font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.muted)
                let engineOptions: [ToneSelectOption] = {
                    var list: [ToneSelectOption] = allowAutoEngine ? [ToneSelectOption(value: "", title: "自动")] : []
                    for engine in CliEngine.allCases {
                        let missing = chosenDevice?.cliAgents.map { !$0.engines.contains(engine) } ?? false
                        list.append(ToneSelectOption(value: engine.rawValue, title: missing ? "\(dispatchEngineLabel(engine))（未装）" : dispatchEngineLabel(engine)))
                    }
                    return list
                }()
                ToneSelectField(
                    label: "Harness",
                    selection: Binding<String>(
                        get: { target.engine?.rawValue ?? "" },
                        set: { raw in
                            let nextEngine = CliEngine(rawValue: raw)
                            if nextEngine != target.engine {
                                onChange(CliDispatchTarget(deviceId: target.deviceId, engine: nextEngine, model: "", effort: ""))
                            }
                        }
                    ),
                    options: engineOptions,
                    showsLabel: false,
                    disabled: disabled,
                    compact: true
                )
            }

            if let engine = target.engine {
                VStack(alignment: .leading, spacing: 6) {
                    Text("模型").font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.muted)
                    HStack(spacing: 6) {
                        ModelPickerField(
                            label: "选择默认模型",
                            value: target.model,
                            emptyLabel: catalogDevice == nil && catalog.isEmpty
                                ? (chosenDevice.flatMap { $0.online ? nil : ($0.wakeable ? "\($0.name) 休眠" : "\($0.name) 离线") } ?? "无在线设备")
                                : "跟随 CLI 默认",
                            models: modelIDs,
                            disabled: disabled,
                            allowCustom: true,
                            names: modelNames,
                            isOpen: $pickerOpen
                        ) { nextModel in
                            let allowed = CliLaunches.efforts(engine: engine, models: catalog, model: nextModel)
                            let nextEffort = allowed.contains(target.effort) ? target.effort : ""
                            onChange(CliDispatchTarget(deviceId: target.deviceId, engine: engine, model: nextModel, effort: nextEffort))
                        }
                        if !target.model.isEmpty {
                            Button {
                                onChange(CliDispatchTarget(deviceId: target.deviceId, engine: engine, model: "", effort: target.effort))
                            } label: {
                                Image(systemName: "xmark")
                                    .font(.system(size: 12, weight: .semibold))
                                    .foregroundStyle(Theme.muted)
                                    .frame(width: 34, height: 34).hitSlop()
                                    .background(Theme.card, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                                    .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.borderStrong, lineWidth: 1))
                            }
                            .buttonStyle(.plain)
                            .disabled(disabled)
                            .accessibilityLabel("清除模型")
                        }
                    }
                }

                VStack(alignment: .leading, spacing: 6) {
                    Text("思考强度").font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.muted)
                    let effortOptions = ToneSelectOption.deduplicated(
                        [ToneSelectOption(value: "", title: "默认")]
                        + efforts.filter { !$0.isEmpty }.map { ToneSelectOption(value: $0, title: CliLaunches.effortLabel($0)) }
                    )
                    ToneSelectField(
                        label: "思考强度",
                        selection: Binding<String>(
                            get: { selectedEffort },
                            set: { onChange(CliDispatchTarget(deviceId: target.deviceId, engine: engine, model: target.model, effort: $0)) }
                        ),
                        options: effortOptions,
                        showsLabel: false,
                        disabled: disabled || efforts.isEmpty,
                        compact: true
                    )
                }
            }
        }
        .task(id: catalogKey) {
            guard let engine = target.engine else { catalog = []; return }
            let fallback = CliLaunches.fallbackModels[engine] ?? []
            if let device = catalogDevice, device.cliAgents?.features.contains("models") ?? false {
                if let fetched = try? await workspace.client.cliModels(deviceId: device.id, engine: engine), !fetched.models.isEmpty {
                    if !Task.isCancelled { catalog = fetched.models }
                    return
                }
            }
            if !Task.isCancelled { catalog = fallback }
        }
    }
}

private struct DispatchDefaultsSheet: View {
    let workspace: WorkspaceStore
    let title: String
    let isGlobal: Bool
    let config: CliDispatchConfig
    let devices: [CliDevice]
    let saveState: DispatchSaveState
    let error: String
    let onSave: (CliDispatchConfig) -> Void
    let onReset: () -> Void
    let onClose: () -> Void

    private var busy: Bool { saveState == .saving }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    sectionCard(title: "首选", subtitle: "仅新开会话生效") {
                        DispatchTargetEditor(
                            workspace: workspace,
                            target: config.primary,
                            devices: devices,
                            allowAutoEngine: isGlobal,
                            deviceAutoLabel: "自动（由助手选择）",
                            disabled: busy
                        ) { primary in
                            onSave(CliDispatchConfig(primary: primary, fallback: config.fallback))
                        }
                    }

                    VStack(alignment: .leading, spacing: 12) {
                        Toggle(isOn: Binding<Bool>(
                            get: { config.fallback != nil },
                            set: { enabled in
                                if enabled {
                                    let alt: CliEngine = config.primary.engine == .codex ? .claude : .codex
                                    onSave(CliDispatchConfig(primary: config.primary, fallback: CliDispatchTarget(engine: alt)))
                                } else {
                                    onSave(CliDispatchConfig(primary: config.primary, fallback: nil))
                                }
                            }
                        )) {
                            VStack(alignment: .leading, spacing: 2) {
                                Text("备选方案").font(.subheadline.weight(.semibold))
                                Text("设备离线、未安装或启动失败时回退").font(Theme.font(12)).foregroundStyle(Theme.muted)
                            }
                        }
                        .disabled(busy)

                        if let fallback = config.fallback {
                            DispatchTargetEditor(
                                workspace: workspace,
                                target: fallback,
                                devices: devices,
                                allowAutoEngine: false,
                                deviceAutoLabel: "跟随首选设备",
                                disabled: busy
                            ) { nextFallback in
                                onSave(CliDispatchConfig(primary: config.primary, fallback: nextFallback))
                            }
                        }
                    }
                    .padding(14)
                    .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 13, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 13, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))

                    if !error.isEmpty {
                        Text(error).font(Theme.font(12)).foregroundStyle(Theme.danger)
                    }
                }
                .padding(18)
            }
            .background(Theme.canvas)
            .navigationTitle(title)
            #if os(iOS)
            .navigationBarTitleDisplayMode(.inline)
            #endif
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(isGlobal ? "重置为空" : "恢复跟随全局", action: onReset)
                        .disabled(busy)
                }
                ToolbarItem(placement: .confirmationAction) {
                    HStack(spacing: 8) {
                        if saveState == .saving {
                            Text("保存中…").font(Theme.font(12)).foregroundStyle(Theme.muted)
                        } else if saveState == .saved {
                            Text("已保存").font(Theme.font(12)).foregroundStyle(Theme.nexAgentAccent)
                        }
                        Button("完成", action: onClose).fontWeight(.semibold)
                    }
                }
            }
        }
        #if os(macOS)
        .frame(minWidth: 460, idealWidth: 500, minHeight: 420, idealHeight: 540)
        #endif
    }

    private func sectionCard<Content: View>(title: String, subtitle: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text(title).font(.subheadline.weight(.semibold))
                Spacer()
                Text(subtitle).font(Theme.font(12)).foregroundStyle(Theme.muted)
            }
            content()
        }
        .padding(14)
        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 13, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 13, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
    }
}

/// Both editors replace the complete target pair. Only expose them after a successful read.
private struct DispatchDefaultsLoader<Content: View>: View {
    let workspace: WorkspaceStore
    @Binding var defaults: CliDispatchDefaults
    @Binding var devices: [CliDevice]
    var active = true
    var editing = false
    var title: String? = nil
    @ViewBuilder let content: () -> Content

    private enum Phase { case loading, failed, ready }
    @State private var phase: Phase = .loading
    @State private var retry = 0
    @State private var cliDevices: [CliDevice] = []
    @State private var managedDevices: [ManagedDevice]?

    private var loadKey: String { "\(active)|\(retry)" }

    private func updateDevices() {
        devices = CliDeviceCatalog.mergeDevices(cli: cliDevices, managed: managedDevices, purpose: .dispatch)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if phase == .ready {
                content()
            } else {
                HStack(spacing: 8) {
                    if let title {
                        Text(title).font(.subheadline.weight(.semibold)).foregroundStyle(Theme.foreground)
                        Spacer(minLength: 4)
                    }
                    if phase == .failed {
                        Text("读取失败").foregroundStyle(Theme.danger)
                        Button { retry += 1 } label: {
                            Text("重试").foregroundStyle(Theme.brand).chatHitTarget()
                        }.buttonStyle(.plain)
                    } else {
                        ProgressView().controlSize(.small)
                        Text("读取中…").foregroundStyle(Theme.muted)
                    }
                }.font(Theme.font(12))
            }
        }
        .onChange(of: workspace.managedDevices, initial: true) { _, next in
            guard next.contains(where: { $0.deviceId?.isEmpty == false }) else { return }
            managedDevices = next
            updateDevices()
        }
        // A slow or failed session snapshot must not delay device selection or reading defaults.
        .task(id: "\(loadKey)|\(editing)") {
            guard active, let clients = try? await workspace.client.clientSessions(),
                  !Task.isCancelled, let rows = clients.devices else { return }
            managedDevices = rows
            updateDevices()
        }
        .task(id: loadKey) {
            guard active, let snapshot = try? await workspace.client.cliSnapshot(), !Task.isCancelled else { return }
            cliDevices = snapshot.devices
            updateDevices()
        }
        .task(id: loadKey) {
            guard active else { return }
            phase = .loading
            updateDevices()
            do {
                let next = try await workspace.client.cliDispatchDefaults()
                guard !Task.isCancelled else { return }
                // A save broadcast during the read already supplied a newer configuration.
                if phase == .loading {
                    defaults = next
                    phase = .ready
                }
            } catch {
                if !Task.isCancelled, phase == .loading { phase = .failed }
            }
        }
        .onReceive(NotificationCenter.default.publisher(for: .nexDispatchDefaultsChanged)) { note in
            if let next = note.object as? CliDispatchDefaults {
                defaults = next
                phase = .ready
            }
        }
    }
}

/// Compact entry row shown in Settings → Model → 常用模型; taps open the detail sheet.
struct GlobalDispatchDefaultsSection: View {
    let workspace: WorkspaceStore
    var active = true

    @State private var defaults: CliDispatchDefaults = .empty
    @State private var devices: [CliDevice] = []
    @State private var showingSheet = false
    @State private var saveState: DispatchSaveState = .idle
    @State private var error = ""
    @State private var clearTask: Task<Void, Never>?

    private var current: CliDispatchConfig { defaults.global }

    var body: some View {
        DispatchDefaultsLoader(workspace: workspace, defaults: $defaults, devices: $devices,
                               active: active, editing: showingSheet, title: "助手派发 NexAgent") { entry }
            .id(workspace.agentWorkspaceScope)
            .onDisappear { clearTask?.cancel() }
    }

    private var entry: some View {
        Button { showingSheet = true } label: {
            HStack(spacing: 12) {
                Image(systemName: "terminal")
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentAccent)
                    .frame(width: 32, height: 32).hitSlop()
                    .background(Theme.nexAgentAccent.opacity(0.12), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                VStack(alignment: .leading, spacing: 2) {
                    Text("助手派发 NexAgent").font(.subheadline.weight(.semibold)).foregroundStyle(Theme.foreground)
                    HStack(spacing: 6) {
                        if let engine = current.primary.engine {
                            AgentEngineIcon(engine: engine, size: 13, showStatusDot: false)
                        }
                        Text(dispatchTargetSummary(current.primary, devices: devices))
                            .font(Theme.font(12)).foregroundStyle(Theme.muted).lineLimit(1)
                        if let fbEngine = current.fallback?.engine {
                            Text("备选 \(dispatchEngineLabel(fbEngine))")
                                .font(Theme.font(12))
                                .foregroundStyle(Theme.foreground.opacity(0.8))
                                .padding(.horizontal, 6).padding(.vertical, 1)
                                .background(Theme.secondary, in: Capsule())
                        }
                    }
                }
                Spacer(minLength: 6)
                HStack(spacing: 3) {
                    Text("配置").font(Theme.font(12, weight: .medium))
                    Image(systemName: "chevron.right").font(.system(size: 12, weight: .semibold))
                }
                .foregroundStyle(Theme.muted)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .sheet(isPresented: $showingSheet) {
            DispatchDefaultsSheet(
                workspace: workspace,
                title: "助手派发 NexAgent · 全局默认",
                isGlobal: true,
                config: current,
                devices: devices,
                saveState: saveState,
                error: error,
                onSave: { next in Task { await commit(next) } },
                onReset: { Task { await commit(.empty) } },
                onClose: { showingSheet = false }
            )
        }
    }

    private func commit(_ next: CliDispatchConfig) async {
        let prev = defaults
        defaults.global = next
        error = ""
        saveState = .saving
        clearTask?.cancel()
        do {
            let saved = try await workspace.client.saveGlobalCliDispatchDefaults(next)
            defaults = saved
            broadcastDispatchDefaults(saved)
            saveState = .saved
            clearTask = Task {
                try? await Task.sleep(for: .seconds(1.6))
                if !Task.isCancelled { saveState = .idle }
            }
        } catch {
            defaults = prev
            self.error = error.localizedDescription
            saveState = .idle
        }
    }
}

/// Compact per-Bot override card shown in Inspector / Agent detail → 设置.
struct BotDispatchDefaultsSection: View {
    let workspace: WorkspaceStore
    let botID: String
    var openGlobalSettings: () -> Void = {}

    @State private var defaults: CliDispatchDefaults = .empty
    @State private var devices: [CliDevice] = []
    @State private var sheetScope: DispatchSheetScope?
    @State private var saveState: DispatchSaveState = .idle
    @State private var error = ""
    @State private var clearTask: Task<Void, Never>?

    private var overrideConfig: CliDispatchConfig? {
        guard let entry = defaults.bots[botID], !entry.isEmpty else { return nil }
        return entry
    }
    private var mode: DispatchMode { overrideConfig == nil ? .inherit : .custom }
    private var displayed: CliDispatchConfig { overrideConfig ?? defaults.global }

    var body: some View {
        DispatchDefaultsLoader(workspace: workspace, defaults: $defaults, devices: $devices,
                               editing: sheetScope != nil) { entry }
            .id(botID)
            .id(workspace.agentWorkspaceScope)
            .onDisappear { clearTask?.cancel() }
    }

    private var entry: some View {
        VStack(alignment: .leading, spacing: 10) {
            Picker("NexAgent 派发方式", selection: Binding<DispatchMode>(
                get: { mode },
                set: { next in
                    if next == .inherit, overrideConfig != nil {
                        Task { await commitBot(nil) }
                    } else if next == .custom, overrideConfig == nil {
                        let seed: CliDispatchConfig = defaults.global.isEmpty
                            ? CliDispatchConfig(primary: CliDispatchTarget(engine: .claude), fallback: nil)
                            : CliDispatchConfig(
                                primary: CliDispatchTarget(
                                    deviceId: defaults.global.primary.deviceId,
                                    engine: defaults.global.primary.engine ?? .claude,
                                    model: defaults.global.primary.model,
                                    effort: defaults.global.primary.effort
                                ),
                                fallback: defaults.global.fallback
                            )
                        Task { await commitBot(seed) }
                        sheetScope = .bot
                    }
                }
            )) {
                ForEach(DispatchMode.allCases, id: \.self) { item in
                    Text(item.rawValue).tag(item)
                }
            }
            .labelsHidden()
            .pickerStyle(.segmented)

            HStack(spacing: 8) {
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        if let engine = displayed.primary.engine {
                            AgentEngineIcon(engine: engine, size: 14, showStatusDot: false)
                        }
                        let sum = dispatchTargetSummary(displayed.primary, devices: devices)
                        Text(sum)
                            .font(Theme.font(12))
                            .foregroundStyle(sum == "未设置" ? Theme.muted : Theme.foreground)
                            .lineLimit(1)
                    }
                    if let fb = displayed.fallback, fb.engine != nil {
                        Text("备选：\(dispatchTargetSummary(fb, devices: devices))")
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.muted)
                            .lineLimit(1)
                    }
                }
                Spacer(minLength: 4)
                Button {
                    sheetScope = mode == .custom ? .bot : .global
                } label: {
                    Text(mode == .custom ? "配置 ▸" : "去全局设置").chatHitTarget()
                }
                .buttonStyle(.plain)
                .font(Theme.font(12, weight: .medium))
                .foregroundStyle(Theme.nexAgentAccent)
            }
        }
        .sheet(item: $sheetScope) { scope in
            switch scope {
            case .global:
                DispatchDefaultsSheet(
                    workspace: workspace,
                    title: "助手派发 NexAgent · 全局默认",
                    isGlobal: true,
                    config: defaults.global,
                    devices: devices,
                    saveState: saveState,
                    error: error,
                    onSave: { next in Task { await commitGlobal(next) } },
                    onReset: { Task { await commitGlobal(.empty) } },
                    onClose: { sheetScope = nil }
                )
            case .bot:
                DispatchDefaultsSheet(
                    workspace: workspace,
                    title: "NexAgent 派发 · 自定义",
                    isGlobal: false,
                    config: overrideConfig ?? CliDispatchConfig(primary: CliDispatchTarget(engine: .claude)),
                    devices: devices,
                    saveState: saveState,
                    error: error,
                    onSave: { next in Task { await commitBot(next) } },
                    onReset: {
                        Task { await commitBot(nil) }
                        sheetScope = nil
                    },
                    onClose: { sheetScope = nil }
                )
            }
        }
    }

    private func commitBot(_ next: CliDispatchConfig?) async {
        let prev = defaults
        if let next, !next.isEmpty { defaults.bots[botID] = next }
        else { defaults.bots.removeValue(forKey: botID) }
        error = ""
        saveState = .saving
        clearTask?.cancel()
        do {
            let saved = try await workspace.client.saveBotCliDispatchDefaults(botID: botID, config: next)
            defaults = saved
            broadcastDispatchDefaults(saved)
            saveState = .saved
            clearTask = Task {
                try? await Task.sleep(for: .seconds(1.6))
                if !Task.isCancelled { saveState = .idle }
            }
        } catch {
            defaults = prev
            self.error = error.localizedDescription
            saveState = .idle
        }
    }

    private func commitGlobal(_ next: CliDispatchConfig) async {
        let prev = defaults
        defaults.global = next
        error = ""
        saveState = .saving
        clearTask?.cancel()
        do {
            let saved = try await workspace.client.saveGlobalCliDispatchDefaults(next)
            defaults = saved
            broadcastDispatchDefaults(saved)
            saveState = .saved
            clearTask = Task {
                try? await Task.sleep(for: .seconds(1.6))
                if !Task.isCancelled { saveState = .idle }
            }
        } catch {
            defaults = prev
            self.error = error.localizedDescription
            saveState = .idle
        }
    }
}

/// Who this Bot puts on work that takes several Agents: one row per role, saved as it changes.
struct BotTeamSection: View {
    let workspace: WorkspaceStore
    let botID: String

    @State private var defaults: CliDispatchDefaults = .empty
    @State private var devices: [CliDevice] = []
    @State private var loaded = false
    @State private var busy = false
    @State private var naming = false
    @State private var newRole = ""
    @State private var error = ""

    private var team: [CliTeamRole] {
        let own = defaults.bots[botID]?.team ?? []
        return own.isEmpty ? defaults.global.team : own
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            if loaded {
                ForEach(team) { member in
                    BotTeamRow(workspace: workspace, member: member, devices: devices,
                               change: { next in save(team.map { $0.role == member.role ? next : $0 }) },
                               remove: { save(team.filter { $0.role != member.role }) })
                }
                if team.isEmpty {
                    Button("设置分工") { save(CliTeamRole.usual) }
                } else if team.count < CliTeamRole.limit {
                    Button("加一个角色") { newRole = ""; naming = true }
                }
                if !error.isEmpty { Text(error).font(Theme.font(12)).foregroundStyle(Theme.danger) }
            }
        }
        .buttonStyle(.plain).font(Theme.font(13, weight: .medium)).foregroundStyle(Theme.nexAgentAccent)
        .frame(maxWidth: .infinity, alignment: .leading)
        .disabled(busy)
        .alert("加一个角色", isPresented: $naming) {
            TextField("如 测试", text: $newRole)
            Button("取消", role: .cancel) {}
            Button("添加", action: add)
        }
        .task(id: botID) {
            async let loadedDefaults = try? workspace.client.cliDispatchDefaults()
            async let loadedSnapshot = try? workspace.client.cliSnapshot()
            let (d, s) = await (loadedDefaults, loadedSnapshot)
            guard !Task.isCancelled else { return }
            if let d { defaults = d; loaded = true }
            if let s { devices = s.devices }
        }
        .onReceive(NotificationCenter.default.publisher(for: .nexDispatchDefaultsChanged)) { note in
            if let next = note.object as? CliDispatchDefaults { defaults = next; loaded = true }
        }
    }

    private func add() {
        let role = newRole.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !role.isEmpty else { return }
        guard role.count <= 12 else { error = "角色名称最多 12 个字"; return }
        guard !team.contains(where: { $0.role == role }) else { error = "已经有「\(role)」了"; return }
        save(team + [CliTeamRole(role: role, engine: CliTeamRole.usual.first { $0.role == role }?.engine ?? .claude)])
    }

    private func save(_ next: [CliTeamRole]) {
        let previous = defaults
        defaults.bots[botID, default: .empty].team = next
        error = ""
        busy = true
        Task {
            defer { busy = false }
            do {
                let saved = try await workspace.client.saveBotTeam(botID: botID, team: next)
                defaults = saved
                broadcastDispatchDefaults(saved)
            } catch {
                defaults = previous
                self.error = CoreError.wrap(error).message
            }
        }
    }
}

private struct BotTeamRow: View {
    let workspace: WorkspaceStore
    let member: CliTeamRole
    let devices: [CliDevice]
    let change: (CliTeamRole) -> Void
    let remove: () -> Void
    @State private var catalog: [CliModelOption] = []

    private var device: CliDevice? { pickCatalogDevice(in: devices, deviceID: nil, engine: member.engine) }
    private var efforts: [String] { CliLaunches.efforts(engine: member.engine, models: catalog, model: member.model).filter { !$0.isEmpty } }
    private func label(_ engine: CliEngine) -> String { engine == .agy ? "AGY" : dispatchEngineLabel(engine) }
    private var detail: String {
        let model = member.model.isEmpty ? "默认模型" : catalog.first { $0.id == member.model }.map { $0.label.isEmpty ? $0.id : $0.label } ?? member.model
        return ([label(member.engine), model] + (member.effort.isEmpty ? [] : [CliLaunches.effortLabel(member.effort)])).joined(separator: " · ")
    }

    var body: some View {
        HStack(spacing: 11) {
            AgentEngineIcon(engine: member.engine, size: 26, showStatusDot: false)
            Menu {
                Picker("Agent", selection: Binding(get: { member.engine }, set: { engine in
                    if engine != member.engine { change(CliTeamRole(role: member.role, engine: engine)) }
                })) {
                    ForEach(CliTeamRole.engines, id: \.self) { Text(label($0)).tag($0) }
                }
                Picker("模型", selection: Binding(get: { member.model }, set: { model in
                    let allowed = CliLaunches.efforts(engine: member.engine, models: catalog, model: model)
                    change(CliTeamRole(role: member.role, engine: member.engine, model: model, effort: allowed.contains(member.effort) ? member.effort : ""))
                })) {
                    Text("默认模型").tag("")
                    ForEach(catalog.filter { !$0.id.isEmpty }, id: \.id) { Text($0.label.isEmpty ? $0.id : $0.label).tag($0.id) }
                    if !member.model.isEmpty, !catalog.contains(where: { $0.id == member.model }) { Text(member.model).tag(member.model) }
                }.pickerStyle(.menu)
                if !efforts.isEmpty {
                    Picker("思考强度", selection: Binding(get: { member.effort }, set: { effort in
                        change(CliTeamRole(role: member.role, engine: member.engine, model: member.model, effort: effort))
                    })) {
                        Text("默认").tag("")
                        ForEach(efforts, id: \.self) { Text(CliLaunches.effortLabel($0)).tag($0) }
                    }.pickerStyle(.menu)
                }
                Divider()
                Button("移除\(member.role)", role: .destructive, action: remove)
            } label: {
                HStack {
                    VStack(alignment: .leading, spacing: 1) {
                        Text(member.role).font(Theme.font(14, weight: .semibold)).foregroundStyle(Theme.foreground)
                        Text(detail).font(Theme.font(12.5)).foregroundStyle(Theme.muted).lineLimit(1)
                    }
                    Spacer(minLength: 6)
                    Image(systemName: "chevron.up.chevron.down").font(.system(size: 12, weight: .semibold)).foregroundStyle(Theme.muted)
                }
                .frame(minHeight: 40).contentShape(Rectangle())
            }
            .menuIndicator(.hidden).buttonStyle(.plain)
            .accessibilityLabel("\(member.role)，\(detail)")
        }
        .task(id: "\(member.engine.rawValue)|\(device?.id ?? "")") {
            catalog = CliLaunches.fallbackModels[member.engine] ?? []
            guard let device, device.cliAgents?.features.contains("models") ?? false,
                  let fetched = try? await workspace.client.cliModels(deviceId: device.id, engine: member.engine), !fetched.models.isEmpty,
                  !Task.isCancelled else { return }
            catalog = fetched.models
        }
    }
}
