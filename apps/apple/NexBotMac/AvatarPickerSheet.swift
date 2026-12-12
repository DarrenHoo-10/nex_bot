import SwiftUI
import NexClientKit

struct AvatarPickerSheet: View {
    let workspace: WorkspaceStore
    let botID: String
    @Environment(\.dismiss) private var dismiss
    @Environment(ContactPreferences.self) private var preferences
    @State private var choice = AgentAppearance.plush(.blue)
    @State private var previewState = CompanionState.idle
    @State private var error: String?
    @State private var saving = false
    @State private var uploading = false
    @State private var loaded = false
    private var busy: Bool { saving || uploading }
    private var bot: Bot? { workspace.bot(botID) }

    var body: some View {
        VStack(alignment: .leading, spacing: 20) {
            DialogHeader(title: "属于 \(bot?.name ?? "Agent") 的形象", eyebrow: "NEXBOT COMPANIONS") { if !busy { dismiss() } }
            HStack(alignment: .top, spacing: 24) {
                previewPanel.frame(width: 252)
                ScrollView {
                    RoleAvatarOptions(choice: $choice, onUploadingChange: { uploading = $0 }).padding(2)
                }
                .frame(maxWidth: .infinity)
            }
            .frame(height: 382).disabled(saving)
            Hairline()
            HStack {
                Text("应用后同步到此账号的其他设备").font(.system(size: 11)).foregroundStyle(Theme.muted)
                Spacer()
                if let error { Text(error).font(.system(size: 11)).foregroundStyle(Theme.danger).textSelection(.enabled).lineLimit(2) }
                DialogButton(title: "取消") { dismiss() }.keyboardShortcut(.cancelAction).disabled(busy)
                DialogButton(title: saving ? "保存中…" : "应用形象", kind: .primary, disabled: busy, action: save).keyboardShortcut(.defaultAction)
            }
        }
        .padding(26).frame(width: 820)
        .background(Theme.card)
        .environment(workspace)
        .onAppear {
            guard !loaded, let bot else { return }
            loaded = true; choice = workspace.appearance(bot)
        }
        #if DEBUG
        .onReceive(NotificationCenter.default.publisher(for: .mbDebug)) { note in
            guard !saving, let line = note.userInfo?["line"] as? String, line.hasPrefix("av ") else { return }
            let argument = String(line.dropFirst(3))
            if argument.hasPrefix("plush:"), let avatar = PlushAvatar(rawValue: String(argument.dropFirst(6))) { choice = .plush(avatar) }
            else if argument.hasPrefix("state:"), let state = CompanionState(rawValue: String(argument.dropFirst(6))) { previewState = state }
            else if argument == "apply" { save() }
            else if argument == "cancel" { dismiss() }
        }
        #endif
    }

    private var previewPanel: some View {
        RoleAvatarPreview(choice: choice, name: bot?.name ?? "", state: $previewState, animated: preferences.motionEnabled)
    }

    private func save() {
        guard !busy else { return }
        saving = true; error = nil
        let value = choice
        Task {
            do { try await workspace.updateAppearance(botID: botID, value); dismiss() }
            catch { self.error = message(of: error) }
            saving = false
        }
    }
}
