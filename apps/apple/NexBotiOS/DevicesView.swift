import SwiftUI
import NexClientKit

/// The 设备 settings category (embedded in SettingsView's scroll view): online dev machine load cards,
/// companion clients and unresolved execution approvals.
struct DevicesView: View {
    let workspace: WorkspaceStore
    @State private var reconciling: UnknownCall?
    @State private var deleteTarget: ManagedDevice?
    @State private var accountsTarget: ManagedDevice?
    @State private var displayedDevices: [ManagedDevice] = []
    @State private var pendingDeleteID: String?
    @State private var reconcileError: String?
    @State private var actionError: String?
    @State private var loaded = false
    @State private var listFailed = false

    private var node: NodeState? { workspace.state?.node }
    private var devices: [ManagedDevice] { displayedDevices }
    private var onlineCount: Int { devices.count }
    private var activeAgentCount: Int {
        devices.filter(\.isComputer).reduce(0) { $0 + $1.activeSessions }
    }

    var body: some View {
        Group {
            VStack(alignment: .leading, spacing: 14) {
            if loaded && !listFailed && !devices.isEmpty {
                DeviceSummaryBar(
                    onlineCount: onlineCount,
                    activeAgentCount: activeAgentCount
                )
            }

            if !devices.isEmpty {
                DevicesUnifiedList(
                    devices: devices,
                    localDeviceID: nil,
                    hostDeviceID: workspace.state?.hostDeviceID,
                    pendingDeleteID: pendingDeleteID,
                    onDelete: { deleteTarget = $0 },
                    onManageAccounts: { accountsTarget = $0 }
                )
            }

            if !loaded { Text("正在加载…").font(.footnote).foregroundStyle(Theme.muted) }
            else if !listFailed && devices.isEmpty { Text("暂无在线设备").font(.footnote).foregroundStyle(Theme.muted) }
            if listFailed { Text("设备列表加载失败").font(.footnote).foregroundStyle(Theme.danger) }
            if let actionError { InlineBanner(text: actionError) }
            ForEach(node?.unknownCalls ?? [], id: \.callID) { call in unknownCall(call) }
        }
        .onChange(of: workspace.managedDevices, initial: true) { syncDevices() }
        .sheet(item: $accountsTarget) { target in
            if let did = target.deviceId {
                CliAccountManagerSheet(
                    client: workspace.client,
                    deviceId: did,
                    deviceName: target.name,
                    isCurrentDevice: target.isCurrent
                )
            }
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

    private func reconcile(_ call: UnknownCall) async {
        reconcileError = nil
        do { try await workspace.reconcileNodeCall(call.callID) }
        catch { reconcileError = coreMessage(error); await workspace.refresh() }
    }
}
