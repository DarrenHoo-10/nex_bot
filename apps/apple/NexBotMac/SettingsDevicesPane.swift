import SwiftUI
import NexClientKit

/// Settings 设备 category: unified dev machine load cards, companion clients, offline deletion and unresolved device calls.
struct SettingsDevicesPane: View {
    let workspace: WorkspaceStore
    @Environment(LocalDeviceController.self) private var device

    @State private var reconcileTarget: UnknownCall?
    @State private var localReconcile: UnknownCall?
    @State private var deleteTarget: ManagedDevice?
    @State private var confirmCleanOffline = false
    @State private var busy = false
    @State private var localPending = false
    @State private var computerPending = false
    @State private var pendingDeleteID: String?
    @State private var cleaning = false
    @State private var nodeError: String?
    @State private var listError = false
    @State private var actionError: String?
    @State private var loaded = false
    @State private var clock = Date()

    private var state: WorkspaceState? { workspace.state }
    private var local: LocalDeviceState { device.state }
    private var devices: [ManagedDevice] { workspace.managedDevices }
    private var onlineCount: Int { devices.filter(\.online).count }
    private var activeAgentCount: Int {
        devices.filter { $0.isComputer && $0.online }.reduce(0) { $0 + $1.activeSessions }
    }
    private var removableOfflineCount: Int {
        devices.filter { item in
            let isCurrent = item.isCurrent || (!local.deviceID.isEmpty && item.deviceId == local.deviceID)
            let isHost = item.isHost || (state?.hostDeviceID?.isEmpty == false && item.deviceId == state?.hostDeviceID)
            return !item.online && !isCurrent && !isHost
        }.count
    }

    var body: some View {
        ZStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    VStack(alignment: .leading, spacing: 8) {
                        paneHeader("设备")
                        if loaded && !listError && (!devices.isEmpty || removableOfflineCount > 0) {
                            DeviceSummaryBar(
                                onlineCount: onlineCount,
                                totalCount: devices.count,
                                activeAgentCount: activeAgentCount,
                                removableOfflineCount: removableOfflineCount,
                                cleaning: cleaning,
                                disabled: pendingDeleteID != nil,
                                onCleanOffline: { confirmCleanOffline = true }
                            )
                        }
                    }

                    if needsPermissionAttention {
                        permissionBanner
                    }

                    if !devices.isEmpty {
                        DevicesUnifiedList(
                            devices: devices,
                            localDeviceID: local.deviceID,
                            hostDeviceID: state?.hostDeviceID,
                            localPaused: local.paused,
                            now: clock,
                            pendingDeleteID: pendingDeleteID,
                            cleaning: cleaning,
                            onDelete: { deleteTarget = $0 },
                            onResumePause: local.available && local.authorized ? { resumeControl() } : nil
                        )
                    }

                    VStack(alignment: .leading, spacing: 14) {
                        if !loaded { Text("正在加载…").font(.system(size: 12)).foregroundStyle(Theme.muted) }
                        else if !listError && devices.isEmpty { Text("暂无设备").font(.system(size: 12)).foregroundStyle(Theme.muted) }
                        if listError { Text("设备列表加载失败").font(.system(size: 12)).foregroundStyle(Theme.danger) }
                        if let actionError { Text(actionError).font(.system(size: 12)).foregroundStyle(Theme.danger).textSelection(.enabled) }
                        ForEach(local.unknownCalls) { localUnknownCard($0) }
                        ForEach(state?.node?.unknownCalls ?? []) { unknownCallCard($0) }
                    }
                }
                .padding(.bottom, 34)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            if let target = deleteTarget { deleteDialog(target) }
            if confirmCleanOffline { cleanOfflineDialog }
            if let call = reconcileTarget { reconcileDialog(call) }
            if let call = localReconcile { localReconcileDialog(call) }
        }
        .task { await poll() }
        #if DEBUG
        .task { MBDebug.start() }
        .onReceive(NotificationCenter.default.publisher(for: .mbDebug)) { handleDebug($0) }
        #endif
    }

    // MARK: macOS TCC Permissions (only shown when missing or restart needed)

    private var needsPermissionAttention: Bool {
        guard local.available && local.authorized && local.computerSupported && local.computer && !local.paused else {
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
                .font(.system(size: 12, weight: .medium))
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

    // MARK: Unknown calls

    private func localUnknownCard(_ call: UnknownCall) -> some View {
        HStack {
            Text("需要核实执行结果").font(.system(size: 12, weight: .bold))
            Spacer()
            MBButton(title: "核实并解除暂停", enabled: !localPending) { localReconcile = call }
        }
        .padding(14).frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }

    private func unknownCallCard(_ call: UnknownCall) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("需要核对设备执行结果").font(.system(size: 12, weight: .bold))
            Text(call.argumentsText).font(.system(size: 10, design: .monospaced)).textSelection(.enabled)
                .padding(10).frame(maxWidth: .infinity, alignment: .leading)
                .background(Theme.card, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            if let nodeError { Text(nodeError).font(.system(size: 11)).foregroundStyle(Theme.danger).textSelection(.enabled) }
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
                Text(prompt.detail).font(.system(size: 12)).foregroundStyle(Theme.muted)
                HStack(spacing: 8) {
                    MBButton(title: "确认删除", kind: .danger, busy: working) { performDelete(target) }
                    MBButton(title: "取消", enabled: !working) { deleteTarget = nil }
                }
            }
        }
    }

    private var cleanOfflineDialog: some View {
        MBModal(title: "清理全部离线设备？", width: 400, canClose: !cleaning, close: { confirmCleanOffline = false }) {
            VStack(alignment: .leading, spacing: 16) {
                Text("将移除当前列表中 \(removableOfflineCount) 台离线设备记录，不影响在线设备。")
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.muted)
                HStack(spacing: 8) {
                    MBButton(title: "确认清理", kind: .danger, busy: cleaning) { performCleanOffline() }
                    MBButton(title: "取消", enabled: !cleaning) { confirmCleanOffline = false }
                }
            }
        }
    }

    private func reconcileDialog(_ call: UnknownCall) -> some View {
        MBModal(title: "确认该调用已停止？", width: 400, canClose: !busy, close: { reconcileTarget = nil }) {
            VStack(alignment: .leading, spacing: 16) {
                Text("请先检查设备实际执行结果。确认后不会重试原操作。").font(.system(size: 12)).foregroundStyle(Theme.muted)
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
                Text("已确认这项操作停止？").font(.system(size: 13, weight: .medium))
                Text("确认后只清除未决状态，不会重新执行。").font(.system(size: 12)).foregroundStyle(Theme.muted)
                HStack(spacing: 8) {
                    MBButton(title: "已确认停止", kind: .primary, busy: localPending) { reconcileLocal(call) }
                    MBButton(title: "取消", enabled: !localPending) { localReconcile = nil }
                }
            }
        }
    }

    // MARK: Actions

    /// Refreshes devices and live load telemetry every 2 s while the pane is on screen (like the web).
    private func poll() async {
        while !Task.isCancelled {
            device.refreshPermissions()
            do { try await workspace.loadSessions(); listError = false }
            catch { listError = true }
            loaded = true; clock = Date()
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
                clock = Date()
            } catch {
                actionError = mbFallbackMessage(error)
            }
        }
    }

    private func performCleanOffline() {
        cleaning = true
        actionError = nil
        Task {
            defer { cleaning = false; confirmCleanOffline = false }
            do {
                _ = try await workspace.cleanOfflineDevices()
                clock = Date()
            } catch {
                actionError = mbFallbackMessage(error)
            }
        }
    }

    private func resumeControl() {
        localPending = true
        actionError = nil
        Task {
            defer { localPending = false }
            do { try await device.setPaused(false) } catch { actionError = mbFallbackMessage(error) }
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
        case "cancel": reconcileTarget = nil; localReconcile = nil; deleteTarget = nil; confirmCleanOffline = false
        case "reconcile": reconcileTarget = state?.node?.unknownCalls.first
        case "confirmreconcile": if let c = reconcileTarget { reconcile(c) }
        default: break
        }
    }
    #endif
}
