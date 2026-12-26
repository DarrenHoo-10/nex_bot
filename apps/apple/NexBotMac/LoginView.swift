import SwiftUI
import NexClientKit

struct LoginView: View {
    @Environment(AppModel.self) private var model

    private var privacyURL: URL { CoreOrigin.privacyPolicyURL(for: model.origin) }

    var body: some View {
        ZStack {
            WorkspaceSurface(kind: .login)
            ScrollView {
                VStack(spacing: 12) {
                    loginCard
                    Link("隐私政策", destination: privacyURL)
                        .font(Theme.font(12))
                        .foregroundStyle(Theme.muted)
                }
                .frame(maxWidth: .infinity).padding(.vertical, 30)
            }
            .defaultScrollAnchor(.center)
        }
    }

    private var loginCard: some View {
        LoginForm(model: model)
            .padding(34)
            .frame(width: 420)
            .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.xl, style: .continuous))
    }
}

#if DEBUG
@MainActor enum DebugHooks {
    static var autoLoginUsed = false

    static func autoLogin(_ model: AppModel) async -> String? {
        let env = ProcessInfo.processInfo.environment
        guard !autoLoginUsed, let account = env["NEXBOT_FIXTURE_AUTOLOGIN_ACCOUNT"], let secret = env["NEXBOT_FIXTURE_AUTOLOGIN_PASSWORD"] else { return nil }
        autoLoginUsed = true
        while model.phase == .launching || model.phase == .resuming { try? await Task.sleep(for: .milliseconds(100)) }
        guard case .loggedOut = model.phase else { return nil }
        await model.login(account: account, password: secret)
        return account
    }
}
#endif
