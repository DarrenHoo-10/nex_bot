import SwiftUI
import NexClientKit

/// Settings 设备 category: online dev machine load cards, companion clients and unresolved device calls.
struct SettingsDevicesPane: View {
    let workspace: WorkspaceStore
    @Environment(LocalDeviceController.self) private var device

    @State private var reconcileTarget: UnknownCall?
    @State private var localReconcile: UnknownCall?
    @State private var deleteTarget: ManagedDevice?
    @State private var manageTarget: DeviceManageTarget?
    @State private var renameTarget: ManagedDevice?
    @State private var renameDraft = ""
    @State private var displayedDevices: [ManagedDevice] = []
    @State private var busy = false
    @State private var localPending = false
    @State private var computerPending = false
    @State private var pendingDeleteID: String?
    @State private var pendingWakeID: String?
    @State private var nodeError: String?
    @State private var listError = false
    @State private var actionError: String?
    @State private var loaded = false

    private var state: WorkspaceState? { workspace.state }
    private var local: LocalDeviceState { device.state }
    private var devices: [ManagedDevice] { displayedDevices }
    private var onlineCount: Int { devices.filter(\.online).count }
    private var sleepingCount: Int { devices.filter { !$0.online && $0.wakeable }.count }
    private var activeAgentCount: Int {
        devices.filter(\.isComputer).reduce(0) { $0 + $1.activeSessions }
    }
    private var localStatusMessage: String? {
        guard local.available && !local.connected else { return nil }
        let text = local.status.trimmingCharacters(in: .whitespacesAndNewlines)
        return text.isEmpty ? nil : text
    }
    private var localStatusIsTransient: Bool {
        guard let text = localStatusMessage else { return true }
        return text == "正在连接此电脑" || text == "正在重新连接后台服务" || text == "等待系统解锁后连接" || text == "更新交接进行中，暂缓重连"
    }

    var body: some View {
        ZStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    VStack(alignment: .leading, spacing: 8) {
                        paneHeader("设备")
                        if loaded && !listError && !devices.isEmpty {
                            DeviceSummaryBar(
                                onlineCount: onlineCount,
                                sleepingCount: sleepingCount,
                                activeAgentCount: activeAgentCount
                            )
                        }
                    }

                    if needsPermissionAttention {
                        permissionBanner
                    }

                    if device.canManageLaunchAgent {
                        launchAgentRow
                    }

                    if !devices.isEmpty {
                        DevicesUnifiedList(
                            devices: devices,
                            localDeviceID: local.deviceID,
                            hostDeviceID: state?.hostDeviceID,
                            pendingDeleteID: pendingDeleteID,
                            pendingWakeID: pendingWakeID,
                            onDelete: { deleteTarget = $0 },
                            onManageNexBot: { manageTarget = DeviceManageTarget(device: $0, tab: .nexbot) },
                            onManageHarnesses: { manageTarget = DeviceManageTarget(device: $0, tab: .harnesses) },
                            onManageAccounts: { manageTarget = DeviceManageTarget(device: $0, tab: .accounts) },
                            onRename: { target in
                                renameDraft = target.name
                                renameTarget = target
                            },
                            onWake: { performWake($0) },
                            onSleep: { performSleep($0) }
                        )
                    }

                    VStack(alignment: .leading, spacing: 14) {
                        if !loaded { Text("正在加载…").font(Theme.font(12)).foregroundStyle(Theme.muted) }
                        else if !listError && devices.isEmpty { Text("暂无在线设备").font(Theme.font(12)).foregroundStyle(Theme.muted) }
                        if listError { Text("设备列表加载失败").font(Theme.font(12)).foregroundStyle(Theme.danger) }
                        if let localStatusMessage {
                            Text(localStatusMessage)
                                .font(Theme.font(12))
                                .foregroundStyle(localStatusIsTransient ? Theme.muted : Theme.danger)
                                .textSelection(.enabled)
                        }
                        if let actionError { Text(actionError).font(Theme.font(12)).foregroundStyle(Theme.danger).textSelection(.enabled) }
                        ForEach(local.unknownCalls) { localUnknownCard($0) }
                        ForEach(state?.node?.unknownCalls ?? []) { unknownCallCard($0) }
                    }
                }
                .padding(.bottom, 34)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            if let target = deleteTarget { deleteDialog(target) }
            if let call = reconcileTarget { reconcileDialog(call) }
            if let call = localReconcile { localReconcileDialog(call) }
        }
        .onChange(of: workspace.managedDevices, initial: true) { syncDevices() }
        .sheet(item: $manageTarget) { target in
            if let did = target.device.deviceId {
                DeviceManageSheet(
                    client: workspace.client,
                    deviceId: did,
                    deviceName: target.device.name,
                    platform: target.device.platform,
                    osLabel: target.device.osLabel,
                    online: target.device.online,
                    isCurrentDevice: target.device.isCurrent || (!local.deviceID.isEmpty && did == local.deviceID),
                    initialNexBot: target.device.nexbot,
                    initialTab: target.tab
                )
            }
        }
        .alert(
            "重命名设备",
            isPresented: Binding(get: { renameTarget != nil }, set: { if !$0 { renameTarget = nil } }),
            presenting: renameTarget
        ) { target in
            TextField(target.hostname ?? "设备名称", text: $renameDraft)
            Button("保存") {
                let draft = renameDraft
                performRename(target, name: draft)
            }
            Button("取消", role: .cancel) {}
        }
        .task { await poll() }
        #if DEBUG
        .task { MBDebug.start() }
        .onReceive(NotificationCenter.default.publisher(for: .mbDebug)) { handleDebug($0) }
        #endif
    }

    // MARK: macOS TCC Permissions (only shown when missing or restart needed)

    private var needsPermissionAttention: Bool {
        guard local.available && local.authorized && local.computerSupported && local.computer else {
            return false
        }
        return !device.permissions.allGranted || device.permissionsNeedRestart
    }

    private var permissionBanner: some View {
        let perms = device.permissions
        let message: String = if !perms.accessibility && !perms.screenRecording {
            "本机缺少辅助功能与录屏权限"
        } else if !perms.accessibility {
            "本机缺少辅助功能权限"
        } else if !perms.screenRecording {
            "本机缺少录屏权限"
        } else {
            "权限已授予，重启生效"
        }
        return HStack(spacing: 10) {
            Text(message)
                .font(Theme.font(12, weight: .medium))
                .foregroundStyle(Theme.approval)
            Spacer()
            if !perms.allGranted {
                MBButton(title: "开启权限", enabled: !computerPending) { device.requestComputerPermissions() }
                if !perms.accessibility {
                    MBButton(title: "辅助功能设置", enabled: !computerPending) { device.openPrivacySettings("Privacy_Accessibility") }
                }
                if !perms.screenRecording {
                    MBButton(title: "录屏设置", enabled: !computerPending) { device.openPrivacySettings("Privacy_ScreenCapture") }
                }
            } else if device.permissionsNeedRestart {
                MBButton(title: computerPending ? "重启中…" : "重启生效", enabled: !computerPending) { restartForPermissions() }
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 11)
        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    // MARK: macOS Login Autostart (Stage 3 / R12: canonical default profile only, concise copy)

    private var launchAgentRow: some View {
        let status = device.launchAgentStatus
        return HStack(spacing: 10) {
            Text("登录时启动后台")
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(Theme.foreground)
            Text(status.label)
                .font(.system(size: 12))
                .foregroundStyle(status == .requiresApproval ? Theme.approval : Theme.muted)
            Spacer()
            switch status {
            case .enabled:
                MBButton(title: "关闭") {
                    actionError = nil
                    do { try device.disableLaunchAgent() } catch { actionError = mbFallbackMessage(error) }
                }
            case .requiresApproval:
                MBButton(title: "打开登录项设置") { device.openLoginItemsSettings() }
                MBButton(title: "关闭") {
                    actionError = nil
                    do { try device.disableLaunchAgent() } catch { actionError = mbFallbackMessage(error) }
                }
            case .notRegistered:
                MBButton(title: "开启") {
                    actionError = nil
                    do { try device.enableLaunchAgent() } catch { actionError = mbFallbackMessage(error) }
                }
            case .notFound:
                EmptyView()
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    // MARK: Unknown calls

    private func localUnknownCard(_ call: UnknownCall) -> some View {
        HStack {
            Text("需要核实执行结果").font(Theme.font(12, weight: .semibold))
            Spacer()
            MBButton(title: "核实并解除暂停", enabled: !localPending) { localReconcile = call }
        }
        .padding(14).frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }

    private func unknownCallCard(_ call: UnknownCall) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("需要核对设备执行结果").font(Theme.font(12, weight: .semibold))
            Text(call.argumentsText).font(.system(size: 10, design: .monospaced)).textSelection(.enabled)
                .padding(10).frame(maxWidth: .infinity, alignment: .leading)
                .background(Theme.card, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            if let nodeError { Text(nodeError).font(Theme.font(11)).foregroundStyle(Theme.danger).textSelection(.enabled) }
            MBButton(title: "已核实停止") { reconcileTarget = call }
        }
        .padding(14).frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }

    // MARK: Dialogs

    private func deleteDialog(_ target: ManagedDevice) -> some View {
        let prompt = DevicePresentation.deletePrompt(for: target)
        let working = pendingDeleteID == target.id
        return MBModal(title: prompt.title, width: 400, canClose: !working, close: { deleteTarget = nil }) {
            VStack(alignment: .leading, spacing: 16) {
                Text(prompt.detail).font(Theme.font(12)).foregroundStyle(Theme.muted)
                HStack(spacing: 8) {
                    MBButton(title: "确认删除", kind: .danger, busy: working) { performDelete(target) }
                    MBButton(title: "取消", enabled: !working) { deleteTarget = nil }
                }
            }
        }
    }

    private func reconcileDialog(_ call: UnknownCall) -> some View {
        MBModal(title: "确认该调用已停止？", width: 400, canClose: !busy, close: { reconcileTarget = nil }) {
            VStack(alignment: .leading, spacing: 16) {
                Text("请先检查设备实际执行结果。确认后不会重试原操作。").font(Theme.font(12)).foregroundStyle(Theme.muted)
                HStack(spacing: 8) {
                    MBButton(title: "已核实停止", kind: .primary, busy: busy) { reconcile(call) }
                    MBButton(title: "取消", enabled: !busy) { reconcileTarget = nil }
                }
            }
        }
    }

    private func localReconcileDialog(_ call: UnknownCall) -> some View {
        MBModal(title: "核实执行结果", width: 400, canClose: !localPending, close: { localReconcile = nil }) {
            VStack(alignment: .leading, spacing: 16) {
                Text("已确认这项操作停止？").font(Theme.font(13, weight: .medium))
                Text("确认后只清除未决状态，不会重新执行。").font(Theme.font(12)).foregroundStyle(Theme.muted)
                HStack(spacing: 8) {
                    MBButton(title: "已确认停止", kind: .primary, busy: localPending) { reconcileLocal(call) }
                    MBButton(title: "取消", enabled: !localPending) { localReconcile = nil }
                }
            }
        }
    }

    // MARK: Actions

    private func syncDevices() {
        displayedDevices = DevicePresentation.stabilizeOnlineDevices(
            workspace.managedDevices,
            previousIDs: displayedDevices.map(\.id),
            localDeviceID: local.deviceID
        )
    }

    /// Refreshes devices and live load telemetry every 2 s while the pane is on screen (like the web).
    private func poll() async {
        while !Task.isCancelled {
            device.refreshPermissions()
            device.refreshLaunchAgentStatus()
            do { try await workspace.loadSessions(); listError = false; syncDevices() }
            catch { listError = true }
            loaded = true
            try? await Task.sleep(for: .seconds(2))
        }
    }

    private func performDelete(_ target: ManagedDevice) {
        pendingDeleteID = target.id
        actionError = nil
        Task {
            defer { pendingDeleteID = nil; deleteTarget = nil }
            do {
                try await workspace.deleteDevice(target)
                syncDevices()
            } catch {
                actionError = mbFallbackMessage(error)
            }
        }
    }

    private func performRename(_ target: ManagedDevice, name: String) {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        if target.deviceId == nil && trimmed.isEmpty { return }
        actionError = nil
        Task {
            do {
                try await workspace.renameDevice(target, name: trimmed)
                syncDevices()
            } catch {
                actionError = mbFallbackMessage(error)
            }
        }
    }

    private func performWake(_ target: ManagedDevice) {
        pendingWakeID = target.id
        actionError = nil
        Task {
            defer { pendingWakeID = nil }
            do {
                try await workspace.wakeDevice(target)
                syncDevices()
            } catch {
                syncDevices()
                actionError = mbFallbackMessage(error)
            }
        }
    }

    private func performSleep(_ target: ManagedDevice) {
        pendingWakeID = target.id
        actionError = nil
        Task {
            defer { pendingWakeID = nil }
            do {
                try await workspace.sleepDevice(target)
                syncDevices()
            } catch {
                actionError = mbFallbackMessage(error)
            }
        }
    }

    private func restartForPermissions() {
        computerPending = true
        actionError = nil
        Task {
            defer { computerPending = false }
            await device.restartExecutor()
        }
    }

    private func reconcileLocal(_ call: UnknownCall) {
        localPending = true; actionError = nil
        Task {
            defer { localPending = false; localReconcile = nil }
            do { try await device.reconcile(call) } catch { actionError = mbFallbackMessage(error) }
        }
    }

    private func reconcile(_ call: UnknownCall) {
        busy = true
        Task {
            defer { busy = false; reconcileTarget = nil }
            do { try await workspace.reconcileNodeCall(call.callID); nodeError = nil }
            catch { nodeError = mbFallbackMessage(error); await workspace.refresh() }
        }
    }

    #if DEBUG
    private func handleDebug(_ note: Notification) {
        guard let cmd = note.mbCommand, cmd.prefix == "dv" else { return }
        switch cmd.verb {
        case "cancel": reconcileTarget = nil; localReconcile = nil; deleteTarget = nil
        case "reconcile": reconcileTarget = state?.node?.unknownCalls.first
        case "confirmreconcile": if let c = reconcileTarget { reconcile(c) }
        default: break
        }
    }
    #endif
}
