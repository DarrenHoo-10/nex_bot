import SwiftUI
import NexClientKit

struct SettingsMemoryPane: View {
    let workspace: WorkspaceStore
    let active: Bool
    @Environment(UIState.self) private var ui
    @Environment(\.dismissWindow) private var dismissWindow

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            paneHeader("知识库") {
                if ui.page == .library {
                    Button("返回知识库") { dismissWindow(id: "settings") }
                }
            }
            MemorySettingsSection(workspace: workspace, active: active)
        }
    }
}
