import SwiftUI
import NexClientKit

@main
struct NexBotApp: App {
    @UIApplicationDelegateAdaptor(PushAppDelegate.self) private var appDelegate
    @State private var model = AppModel()
    @AppStorage(AppAppearance.storageKey) private var appearance = AppAppearance.system.rawValue
    @Environment(\.scenePhase) private var scenePhase

    init() {
        Self.migrateLegacyAppearanceIfNeeded()
        AppFonts.register()
    }

    var body: some Scene {
        WindowGroup {
            RootView(model: model)
                .tint(Theme.brand)
                .preferredColorScheme(AppAppearance(rawValue: appearance)?.colorScheme)
                .task { await model.start() }
                .onChange(of: scenePhase) { _, phase in
                    // Brief `.inactive` transitions (Control Center, Face ID, system sheets) keep SSE alive.
                    if phase == .active { model.setForeground(true) }
                    else if phase == .background { model.setForeground(false) }
                }
        }
    }

    private static func migrateLegacyAppearanceIfNeeded() {
        let defaults = UserDefaults.standard
        guard defaults.string(forKey: AppAppearance.storageKey) == nil,
              let legacy = defaults.string(forKey: "nexbot.dark"),
              AppAppearance(rawValue: legacy) != nil else { return }
        defaults.set(legacy, forKey: AppAppearance.storageKey)
    }
}

/// Switches between launch, login and the connected app.
struct RootView: View {
    let model: AppModel

    var body: some View {
        ZStack {
            Theme.canvas.ignoresSafeArea()
            content
        }
    }

    @ViewBuilder private var content: some View {
        switch model.phase {
        case .launching:
            ProgressView().controlSize(.large).frame(maxWidth: .infinity, maxHeight: .infinity)
        case .resuming, .loggedOut:
            LoginView(model: model)
        case .connected:
            if let workspace = model.workspace {
                ConnectedView(model: model, workspace: workspace)
            }
        }
    }
}

/// Shows a Core error text as an alert.
extension View {
    func errorAlert(_ message: Binding<String?>) -> some View {
        alert("操作失败", isPresented: Binding(get: { message.wrappedValue != nil }, set: { if !$0 { message.wrappedValue = nil } })) {
            Button("好", role: .cancel) {}
        } message: {
            Text(message.wrappedValue ?? "")
        }
    }
}
