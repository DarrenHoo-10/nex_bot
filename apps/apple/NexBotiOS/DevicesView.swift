import SwiftUI
import NexClientKit

/// The 设备 settings category (embedded in SettingsView's scroll view): unified dev machine load cards,
/// companion clients, offline deletion and unresolved execution approvals.
struct DevicesView: View {
    let workspace: WorkspaceStore
    @State private var reconciling: UnknownCall?
    @State private var deleteTarget: ManagedDevice?
    @State private var confirmCleanOffline = false
    @State private var pendingDeleteID: String?
    @State private var cleaning = false
    @State private var reconcileError: String?
    @State private var actionError: String?
    @State private var loaded = false
    @State private var listFailed = false
    @State private var clock = Date()

    private var node: NodeState? { workspace.state?.node }
    private var devices: [ManagedDevice] { workspace.managedDevices }
    private var onlineCount: Int { devices.filter(\.online).count }
    private var activeAgentCount: Int {
        devices.filter { $0.isComputer && $0.online }.reduce(0) { $0 + $1.activeSessions }
    }
    private var removableOfflineCount: Int {
        devices.filter { item in
            let isHost = item.isHost || (workspace.state?.hostDeviceID?.isEmpty == false && item.deviceId == workspace.state?.hostDeviceID)
            return !item.online && !item.isCurrent && !isHost
        }.count
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            if loaded && !listFailed && (!devices.isEmpty || removableOfflineCount > 0) {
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

            if !devices.isEmpty {
                DevicesUnifiedList(
                    devices: devices,
                    localDeviceID: nil,
                    hostDeviceID: workspace.state?.hostDeviceID,
                    localPaused: false,
                    now: clock,
                    pendingDeleteID: pendingDeleteID,
                    cleaning: cleaning,
                    onDelete: { deleteTarget = $0 }
                )
            }

            if !loaded { Text("正在加载…").font(.footnote).foregroundStyle(Theme.muted) }
            else if !listFailed && devices.isEmpty { Text("暂无设备").font(.footnote).foregroundStyle(Theme.muted) }
            if listFailed { Text("设备列表加载失败").font(.footnote).foregroundStyle(Theme.danger) }
            if let actionError { InlineBanner(text: actionError) }
            ForEach(node?.unknownCalls ?? [], id: \.callID) { call in unknownCall(call) }
        }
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
        .confirmationDialog(
            "清理全部离线设备？",
            isPresented: $confirmCleanOffline,
            titleVisibility: .visible
        ) {
            Button("确认清理", role: .destructive) { Task { await performCleanOffline() } }
            Button("取消", role: .cancel) {}
        } message: {
            Text("将移除当前列表中 \(removableOfflineCount) 台离线设备记录，不影响在线设备。")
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

    private func poll() async {
        while !Task.isCancelled {
            do { try await workspace.loadSessions(); listFailed = false } catch { listFailed = true }
            loaded = true; clock = Date()
            try? await Task.sleep(for: .seconds(2))
        }
    }

    private func performDelete(_ target: ManagedDevice) async {
        pendingDeleteID = target.id
        actionError = nil
        defer { pendingDeleteID = nil }
        do {
            try await workspace.deleteDevice(target)
            clock = Date()
        } catch {
            actionError = coreMessage(error)
        }
    }

    private func performCleanOffline() async {
        cleaning = true
        actionError = nil
        defer { cleaning = false }
        do {
            _ = try await workspace.cleanOfflineDevices()
            clock = Date()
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
