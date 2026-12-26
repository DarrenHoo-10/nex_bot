import SwiftUI
import NexClientKit

/// The 设备 settings category (embedded in SettingsView's scroll view): online dev machine load cards,
/// companion clients and unresolved execution approvals.
struct DevicesView: View {
    let workspace: WorkspaceStore
    @State private var reconciling: UnknownCall?
    @State private var deleteTarget: ManagedDevice?
    @State private var manageTarget: DeviceManageTarget?
    @State private var renameTarget: ManagedDevice?
    @State private var renameDraft = ""
    @State private var displayedDevices: [ManagedDevice] = []
    @State private var pendingDeleteID: String?
    @State private var pendingWakeID: String?
    @State private var reconcileError: String?
    @State private var actionError: String?
    @State private var loaded = false
    @State private var listFailed = false

    private var node: NodeState? { workspace.state?.node }
    private var devices: [ManagedDevice] { displayedDevices }
    private var onlineCount: Int { devices.filter(\.online).count }
    private var sleepingCount: Int { devices.filter { !$0.online && $0.wakeable }.count }
    private var activeAgentCount: Int {
        devices.filter(\.isComputer).reduce(0) { $0 + $1.activeSessions }
    }

    var body: some View {
        Group {
            VStack(alignment: .leading, spacing: 14) {
            if loaded && !listFailed && !devices.isEmpty {
                DeviceSummaryBar(
                    onlineCount: onlineCount,
                    sleepingCount: sleepingCount,
                    activeAgentCount: activeAgentCount
                )
            }

            if !devices.isEmpty {
                DevicesUnifiedList(
                    devices: devices,
                    localDeviceID: nil,
                    hostDeviceID: workspace.state?.hostDeviceID,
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
                    onWake: { target in Task { await performWake(target) } },
                    onSleep: { target in Task { await performSleep(target) } }
                )
            }

            if !loaded { Text("正在加载…").font(.footnote).foregroundStyle(Theme.muted) }
            else if !listFailed && devices.isEmpty { Text("暂无在线设备").font(.footnote).foregroundStyle(Theme.muted) }
            if listFailed { Text("设备列表加载失败").font(.footnote).foregroundStyle(Theme.danger) }
            if let actionError { InlineBanner(text: actionError) }
            ForEach(node?.unknownCalls ?? [], id: \.callID) { call in unknownCall(call) }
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
                    isCurrentDevice: target.device.isCurrent,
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
                Task { await performRename(target, name: draft) }
            }
            Button("取消", role: .cancel) {}
        }
        .task { await poll() }
        .iosToneConfirmSheet(
            item: $deleteTarget,
            title: { DevicePresentation.deletePrompt(for: $0).title },
            message: { DevicePresentation.deletePrompt(for: $0).detail },
            confirmTitle: { _ in "确认删除" },
            destructive: true,
            onConfirm: { target in Task { await performDelete(target) } }
        )
        }
        .iosToneConfirmSheet(
            item: $reconciling,
            title: { _ in "确认该调用已停止？" },
            message: { _ in "请先检查设备实际执行结果。确认后不会重试原操作。" },
            confirmTitle: { _ in "已核实停止" },
            destructive: true,
            onConfirm: { call in Task { await reconcile(call) } }
        )
        .onDebugUI { cmd, _ in
            if cmd == "d-reconcile" { reconciling = node?.unknownCalls.first }
        }
    }

    private func unknownCall(_ call: UnknownCall) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("需要核对设备执行结果").font(.subheadline.weight(.semibold))
            Text(call.argumentsText).font(.system(.caption, design: .monospaced)).textSelection(.enabled)
                .padding(8).frame(maxWidth: .infinity, alignment: .leading)
                .background(Theme.inset, in: RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
            if let reconcileError { InlineBanner(text: reconcileError) }
            Button("已核实停止") { reconciling = call }.buttonStyle(PillButtonStyle())
        }
        .padding(12).frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: IOSToneRadius.lg, style: .continuous))
    }

    // MARK: Actions

    private func syncDevices() {
        displayedDevices = DevicePresentation.stabilizeOnlineDevices(
            workspace.managedDevices,
            previousIDs: displayedDevices.map(\.id)
        )
    }

    private func poll() async {
        while !Task.isCancelled {
            do { try await workspace.loadSessions(); listFailed = false; syncDevices() } catch { listFailed = true }
            loaded = true
            try? await Task.sleep(for: .seconds(2))
        }
    }

    private func performDelete(_ target: ManagedDevice) async {
        pendingDeleteID = target.id
        actionError = nil
        defer { pendingDeleteID = nil }
        do {
            try await workspace.deleteDevice(target)
            syncDevices()
        } catch {
            actionError = coreMessage(error)
        }
    }

    private func performRename(_ target: ManagedDevice, name: String) async {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        if target.deviceId == nil && trimmed.isEmpty { return }
        actionError = nil
        do {
            try await workspace.renameDevice(target, name: trimmed)
            syncDevices()
        } catch {
            actionError = coreMessage(error)
        }
    }

    private func performWake(_ target: ManagedDevice) async {
        pendingWakeID = target.id
        actionError = nil
        defer { pendingWakeID = nil }
        do {
            try await workspace.wakeDevice(target)
            syncDevices()
        } catch {
            syncDevices()
            actionError = coreMessage(error)
        }
    }

    private func performSleep(_ target: ManagedDevice) async {
        pendingWakeID = target.id
        actionError = nil
        defer { pendingWakeID = nil }
        do {
            try await workspace.sleepDevice(target)
            syncDevices()
        } catch {
            actionError = coreMessage(error)
        }
    }

    private func reconcile(_ call: UnknownCall) async {
        reconcileError = nil
        do { try await workspace.reconcileNodeCall(call.callID) }
        catch { reconcileError = coreMessage(error); await workspace.refresh() }
    }
}
