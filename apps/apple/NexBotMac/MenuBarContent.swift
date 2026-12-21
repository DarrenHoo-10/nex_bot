import SwiftUI
import AppKit
import NexClientKit

struct MenuBarLabel: View {
    let count: Int

    var body: some View {
        if count > 0 {
            Label("\(count)", systemImage: "bell.badge.fill")
        } else {
            Label("NexBot", systemImage: "bubble.left.and.bubble.right")
        }
    }
}

struct MenuBarContent: View {
    @Environment(AppModel.self) private var model
    @Environment(UIState.self) private var ui
    @Environment(LocalDeviceController.self) private var device
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        if let workspace = model.workspace {
            let approvals = workspace.approvals
            Text(approvals.isEmpty ? "没有待批准的操作" : "待批准 \(approvals.count) 项")
            ForEach(approvals) { approval in
                Button("\(workspace.bot(approval.botID)?.name ?? "Agent") · \(approval.title)") {
                    if approval.isExternalGroup, let rootID = approval.rootConversationID {
                        let targetBotID = approval.rootBotID
                        ui.openTopic(botID: targetBotID, topicID: rootID)
                        workspace.select(targetBotID)
                    } else {
                        ui.closeTopic(botID: approval.botID)
                        ui.page = .conversation
                        workspace.select(approval.botID)
                    }
                    show()
                }
            }
            if device.state.available {
                Divider()
                // Control of this Mac follows the login; there is no pause.
                Text(localControlLabel)
            }
        } else {
            Text("未连接")
        }
        Divider()
        if model.workspace != nil {
            let float = FloatingPanelController.shared
            Button(float.isOpen ? "关闭悬浮窗" : "显示悬浮球") {
                if float.isOpen { float.close() }
                else { float.open(key: nil, hideMain: false) }
            }
        }
        Button("打开 NexBot") { show() }
        Button("退出 NexBot") { TerminationCoordinator.shared.requestQuit(reason: .userInteractive) }.keyboardShortcut("q")
    }

    private var localControlLabel: String {
        if device.state.connected { return "本机控制 · 在线" }
        if device.state.authorized { return "本机控制 · 连接中" }
        let status = device.state.status.trimmingCharacters(in: .whitespacesAndNewlines)
        return status.isEmpty ? "本机控制 · 未连接" : "本机控制 · \(status)"
    }

    private func show() {
        openWindow(id: "main")
        NSApp.activate()
    }
}
