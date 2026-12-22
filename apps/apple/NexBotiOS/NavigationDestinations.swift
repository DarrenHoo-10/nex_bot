import SwiftUI
import NexClientKit

extension Navigation {
    /// The screen for a route. Kept here so the route table has one owner.
    @ViewBuilder
    func destination(for route: Route, model: AppModel, workspace: WorkspaceStore, agents: CliAgentsModel) -> some View {
        switch route {
        case .chat(let id):
            if id == workspace.financeBotID {
                if let topicID = self.openTopics[id] {
                    FinanceTopicsView(
                        workspace: workspace,
                        botID: id,
                        conversationID: topicID,
                        embeddedInChat: true,
                        onOpenDetail: { self.openAgentDetail(id) },
                        onBackToChat: { self.closeTopic(botID: id) },
                        onSelectTopic: { self.openTopic(botID: id, topicID: $0) }
                    )
                    .id("\(id):\(topicID)")
                } else {
                    FinanceTopicsView(workspace: workspace, botID: id, onOpenDetail: { self.openAgentDetail(id) })
                }
            } else {
                ChatView(workspace: workspace, botID: id).id(id)
            }
        case .approvals: ApprovalsView(workspace: workspace)
        case .todos:
            TodosView(workspace: workspace, selected: Bindable(self).selectedTodo) { id in workspace.select(id); self.openChat(id) }
                .navigationTitle("待办")
                .navigationBarTitleDisplayMode(.inline)
                .toolbarRole(.editor)
                .toolbar(.visible, for: .navigationBar)
                .toolbarBackground(Theme.canvas, for: .navigationBar)
        case .library:
            MemoryLibraryView(workspace: workspace, initialItemID: libraryItemID) {
                self.libraryItemID = nil
                if self.path.last == .library { self.path.removeLast() }
            }
            .navigationBarBackButtonHidden()
            .toolbar(.hidden, for: .navigationBar)
        case .agentSessions:
            AgentSessionsView(model: agents, workspace: workspace, directoryCache: agentDirectory, openModelSettings: { self.openSettings(.model) }) { id in workspace.select(id); self.openChat(id) }
                .navigationTitle("NexAgent")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar(.visible, for: .navigationBar)
        case .settings: SettingsView(model: model, workspace: workspace)
        case .settingsCategory(let category): SettingsDetailView(model: model, workspace: workspace, agents: agents, category: category)
        case .agentDetail(let id): AgentDetailView(workspace: workspace, botID: id)
        case .file(let bot, let target): ChatFileReader(workspace: workspace, botID: bot, target: target).navigationTitle("文件预览").navigationBarTitleDisplayMode(.inline)
        }
    }
}
