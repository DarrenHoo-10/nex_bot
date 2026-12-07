import SwiftUI
import NexClientKit

/// The 设备 settings category (embedded in SettingsView's scroll view): online dev machine load cards,
/// companion clients and unresolved execution approvals.
struct DevicesView: View {
    let workspace: WorkspaceStore
    @State private var reconciling: UnknownCall?
    @State private var deleteTarget: ManagedDevice?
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
                    onDelete: { deleteTarget = $0 }
                )
            }

            if !loaded { Text("正在加载…").font(.footnote).foregroundStyle(Theme.muted) }
            else if !listFailed && devices.isEmpty { Text("暂无在线设备").font(.footnote).foregroundStyle(Theme.muted) }
            if listFailed { Text("设备列表加载失败").font(.footnote).foregroundStyle(Theme.danger) }
            if let actionError { InlineBanner(text: actionError) }
            ForEach(node?.unknownCalls ?? [], id: \.callID) { call in unknownCall(call) }
        }
        .onChange(of: workspace.managedDevices, initial: true) { syncDevices() }
        .task { await poll() }
        .confirmationDialog(
            deleteTarget.map { DevicePresentation.deletePrompt(for: $0).title } ?? "删除设备？",
            isPresented: Binding(get: { deleteTarget != nil }, set: { if !$0 { deleteTarget = nil } }),
            titleVisibility: .visible,
            presenting: deleteTarget
        ) { target in
            Button("确认删除", role: .destructive) { Task { await performDelete(target) } }
            Button("取消", role: .cancel) {}
        } message: { target in
            Text(DevicePresentation.deletePrompt(for: target).detail)
        }
        .confirmationDialog("确认该调用已停止？", isPresented: Binding(get: { reconciling != nil }, set: { if !$0 { reconciling = nil } }), titleVisibility: .visible, presenting: reconciling) { call in
            Button("已核实停止", role: .destructive) { Task { await reconcile(call) } }
            Button("取消", role: .cancel) {}
        } message: { _ in Text("请先检查设备实际执行结果。确认后不会重试原操作。") }
        .onDebugUI { cmd, _ in
            if cmd == "d-reconcile" { reconciling = node?.unknownCalls.first }
        }
    }

    private func unknownCall(_ call: UnknownCall) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("需要核对设备执行结果").font(.subheadline.weight(.semibold))
            Text(call.argumentsText).font(.system(.caption, design: .monospaced)).textSelection(.enabled)
                .padding(8).frame(maxWidth: .infinity, alignment: .leading)
                .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            if let reconcileError { InlineBanner(text: reconcileError) }
            Button("已核实停止") { reconciling = call }.buttonStyle(PillButtonStyle())
        }
        .padding(12).frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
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
