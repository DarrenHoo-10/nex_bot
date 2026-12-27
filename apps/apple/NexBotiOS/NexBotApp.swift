import SwiftUI
import NexClientKit

@main
struct NexBotApp: App {
    @UIApplicationDelegateAdaptor(PushAppDelegate.self) private var appDelegate
    @State private var model: AppModel
    @AppStorage(AppAppearance.storageKey) private var appearance = AppAppearance.system.rawValue
    @Environment(\.scenePhase) private var scenePhase

    init() {
        Self.migrateLegacyAppearanceIfNeeded()
        AppFonts.register()
        PlushArtwork.preload(["user-shades", "motion-shades", "blue-eyes", "green-eyes"] + PlushAvatar.allCases.map(\.rawValue), small: true)
        let model = AppModel()
        model.resumesFromSavedLogin = true
        model.opensOnDirectory = UIDevice.current.userInterfaceIdiom == .phone
        _model = State(initialValue: model)
    }

    var body: some Scene {
        WindowGroup {
            RootView(model: model)
                .tint(Theme.brand)
                .preferredColorScheme(AppAppearance(rawValue: appearance)?.colorScheme)
                .task { await model.start() }
                .onOpenURL { AgentNotifier.shared.openActivity($0) }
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
        LaunchSurface(model: model) {
            if case .loggedOut = model.phase {
                LoginView(model: model)
            } else if model.phase == .connected, model.needsNickname {
                NicknameOnboardingView(model: model)
                    .id(model.activeSessionKey)
            } else if model.phase == .connected, model.isResolvingNicknameStatus {
                if let statusError = model.nicknameStatusError {
                    NicknameStatusErrorView(model: model, message: statusError)
                        .id(model.activeSessionKey)
                }
            } else if model.phase == .connected, let workspace = model.workspace {
                ConnectedView(model: model, workspace: workspace)
            }
        }
        .background(Theme.canvas.ignoresSafeArea())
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
