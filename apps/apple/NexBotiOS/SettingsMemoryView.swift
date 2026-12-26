import SwiftUI
import NexClientKit

struct SettingsMemoryView: View {
    let workspace: WorkspaceStore

    var body: some View {
        MemorySettingsSection(workspace: workspace)
    }
}
