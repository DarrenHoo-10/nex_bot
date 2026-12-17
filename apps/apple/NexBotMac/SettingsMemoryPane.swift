import SwiftUI
import NexClientKit

struct SettingsMemoryPane: View {
    let workspace: WorkspaceStore
    var active = true
    @AppStorage(SettingsCategory.storageKey) private var category = SettingsCategory.account

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            paneHeader("长期记忆")
            MBCard {
                MemorySettingsSection(workspace: workspace, active: active, onConfigure: { category = .model })
            }
            MBCard {
                LibraryPreferencesSection(workspace: workspace, active: active)
            }
            if !workspace.bots.isEmpty {
                MBCard { CoreMemorySection(workspace: workspace, active: active) }
            }
        }
    }
}
