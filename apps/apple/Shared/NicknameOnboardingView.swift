import SwiftUI
import NexClientKit

/// Step 4 onboarding screen shared by macOS and iOS (`怎么称呼你`).
/// Shown when `model.phase == .connected && model.needsNickname` before entering the main workspace.
struct NicknameOnboardingView: View {
    let model: AppModel
    var onLogout: (@MainActor () async -> String?)? = nil

    #if os(iOS)
    var onSubmittingSession: ((String?) -> Void)?
    #endif
    @State private var nickname = ""
    @State private var hasEdited = false
    @State private var isSubmitting = false
    @State private var isLoggingOut = false
    @State private var error: String?
    /// Only tracks discardable nickname submission; logout runs in an uncancellable task owned by `AppModel`.
    @State private var submitTask: Task<Void, Never>?
    #if os(iOS)
    @State private var focused = false
    #else
    @FocusState private var focused: Bool
    #endif

    private var busy: Bool { isSubmitting || isLoggingOut || model.isLoggingOut }

    var body: some View {
        Group {
            #if os(iOS)
            AuthSheet { card }
                .preference(key: AuthPresentationKey.self, value: AuthPresentation(step: .nickname, busy: busy, error: error))
            #else
            OnboardingCardBackdrop { card }
            #endif
        }
        .onAppear {
            resetForCurrentSession()
        }
        .onChange(of: model.activeSessionKey) {
            resetForCurrentSession()
        }
        .onChange(of: model.suggestedNickname) { _, suggested in
            if !hasEdited, nickname.isEmpty, let suggested {
                nickname = Self.clamped(suggested)
            }
        }
        .onDisappear {
            submitTask?.cancel()
            submitTask = nil
        }
    }

    private var card: some View {
        VStack(alignment: .leading, spacing: 18) {
            HStack(spacing: 11) {
                #if os(macOS)
                BrandMark(size: 38)
                Text("怎么称呼你").font(Theme.font(21, weight: .semibold))
                #else
                Text("怎么称呼你").font(.title2.weight(.semibold)).accessibilityAddTraits(.isHeader)
                #endif
            }

            VStack(alignment: .leading, spacing: 14) {
                AuthFieldContainer(label: "昵称", active: focused, isError: error != nil) {
                    let input = Binding(
                        get: { nickname },
                        set: { next in
                            let clamped = Self.clamped(next)
                            if clamped != nickname {
                                hasEdited = true
                                nickname = clamped
                                error = nil
                            }
                        }
                    )
                    #if os(iOS)
                    AuthInput(prompt: "输入你的昵称", label: "昵称", text: input, focused: $focused,
                              frozen: busy, type: .nickname, returnKey: .done, submit: submit)
                    #else
                    TextField("输入你的昵称", text: input)
                        .focused($focused)
                        .submitLabel(.done)
                        .onSubmit(submit)
                        .accessibilityLabel("昵称")
                    #endif
                }
                #if os(macOS)
                .disabled(busy)
                #endif

                if let error {
                    AuthErrorBanner(text: error)
                }

                AuthPrimaryButton(
                    title: isSubmitting ? "正在保存…" : "进入 NexBot",
                    loading: isSubmitting,
                    enabled: !busy,
                    isDefaultAction: true,
                    action: submit
                )
            }

            Group {
                #if os(iOS)
                Button(action: logout) {
                    Text((isLoggingOut || model.isLoggingOut) ? "正在退出…" : "退出登录")
                        .frame(maxWidth: .infinity, minHeight: 44).contentShape(Rectangle())
                }
                #else
                Button((isLoggingOut || model.isLoggingOut) ? "正在退出…" : "退出登录") {
                    logout()
                }
                #endif
            }
            .buttonStyle(.plain)
            .font(Self.footerFont)
            .foregroundStyle(Theme.muted)
            .underline()
            .disabled(busy)
            .opacity(busy ? 0.5 : 1)
            .frame(maxWidth: .infinity)
            .padding(.top, 2)
        }
    }

    private func resetForCurrentSession() {
        submitTask?.cancel()
        submitTask = nil
        isSubmitting = false
        isLoggingOut = false
        hasEdited = false
        error = nil
        nickname = model.suggestedNickname.map(Self.clamped) ?? ""
        focused = true
    }

    private func submit() {
        guard !busy else { return }
        let trimmed = nickname.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            error = "请输入昵称"
            focused = true
            return
        }
        guard AppModel.nicknameScalarCount(trimmed) <= AppModel.nicknameMaxLength else {
            error = "昵称不能超过 \(AppModel.nicknameMaxLength) 个字符"
            focused = true
            return
        }
        let sessionKey = model.activeSessionKey
        isSubmitting = true
        #if os(iOS)
        onSubmittingSession?(sessionKey)
        #endif
        error = nil
        #if os(macOS)
        focused = false
        #endif
        submitTask?.cancel()
        submitTask = Task {
            defer {
                if model.activeSessionKey == sessionKey {
                    isSubmitting = false
                    submitTask = nil
                }
            }
            do {
                _ = try await model.completeOnboardingNickname(trimmed)
                #if os(iOS)
                if model.activeSessionKey == sessionKey && model.needsNickname { onSubmittingSession?(nil) }
                #endif
            } catch {
                guard !Task.isCancelled, model.activeSessionKey == sessionKey else { return }
                #if os(iOS)
                onSubmittingSession?(nil)
                #endif
                self.error = CoreError.wrap(error).message
                focused = true
            }
        }
    }

    private func logout() {
        guard !busy else { return }
        let sessionKey = model.activeSessionKey
        submitTask?.cancel()
        submitTask = nil
        isSubmitting = false
        isLoggingOut = true
        error = nil
        focused = false
        // Logout teardown must not be cancelled when SwiftUI tears down or replaces this view.
        Task {
            defer {
                if model.activeSessionKey == sessionKey {
                    isLoggingOut = false
                }
            }
            if let onLogout {
                if let failure = await onLogout(), model.activeSessionKey == sessionKey {
                    self.error = failure
                }
            } else {
                await model.logout()
                if model.activeSessionKey == sessionKey, model.phase == .connected {
                    self.error = "退出未完成，请重试"
                }
            }
        }
    }

    private static func clamped(_ value: String) -> String {
        AppModel.clampNickname(value)
    }

    #if os(macOS)
    private static let footerFont = Theme.font(12)
    #else
    private static let footerFont = Font.caption
    #endif
}

/// Recoverable gate shown when `/api/auth/status` fails while the current session's onboarding requirement is unknown.
/// Keeps the main workspace gated while offering direct retry and verified logout.
struct NicknameStatusErrorView: View {
    let model: AppModel
    let message: String
    var onLogout: (@MainActor () async -> String?)? = nil

    @State private var isLoggingOut = false
    @State private var logoutError: String?
    /// Only tracks discardable status retry; logout runs in an uncancellable task owned by `AppModel`.
    @State private var retryTask: Task<Void, Never>?

    private var busy: Bool { model.isRetryingNicknameStatus || isLoggingOut || model.isLoggingOut }

    var body: some View {
        OnboardingCardBackdrop {
            VStack(alignment: .leading, spacing: 18) {
                HStack(spacing: 11) {
                    #if os(macOS)
                    BrandMark(size: 38)
                    Text("无法确认账号状态").font(Theme.font(21, weight: .semibold))
                    #else
                    BrandMark(size: 40)
                    Text("无法确认账号状态").font(.title2.weight(.semibold))
                    #endif
                }

                VStack(alignment: .leading, spacing: 14) {
                    AuthErrorBanner(text: logoutError ?? message)

                    AuthPrimaryButton(
                        title: model.isRetryingNicknameStatus ? "正在重试…" : "重试",
                        loading: model.isRetryingNicknameStatus,
                        enabled: !busy,
                        isDefaultAction: true,
                        action: retry
                    )
                }

                Button((isLoggingOut || model.isLoggingOut) ? "正在退出…" : "退出登录") {
                    logout()
                }
                .buttonStyle(.plain)
                .font(Self.footerFont)
                .foregroundStyle(Theme.muted)
                .underline()
                .disabled(busy)
                .opacity(busy ? 0.5 : 1)
                .frame(maxWidth: .infinity)
                .padding(.top, 2)
            }
        }
        .onChange(of: model.activeSessionKey) {
            retryTask?.cancel()
            retryTask = nil
            isLoggingOut = false
            logoutError = nil
        }
        .onDisappear {
            retryTask?.cancel()
            retryTask = nil
        }
    }

    private func retry() {
        guard !busy else { return }
        let sessionKey = model.activeSessionKey
        logoutError = nil
        retryTask?.cancel()
        retryTask = Task {
            defer {
                if model.activeSessionKey == sessionKey { retryTask = nil }
            }
            await model.retryNicknameStatus()
        }
    }

    private func logout() {
        guard !busy else { return }
        let sessionKey = model.activeSessionKey
        retryTask?.cancel()
        retryTask = nil
        isLoggingOut = true
        logoutError = nil
        // Logout teardown must not be cancelled when SwiftUI tears down or replaces this view.
        Task {
            defer {
                if model.activeSessionKey == sessionKey {
                    isLoggingOut = false
                }
            }
            if let onLogout {
                if let failure = await onLogout(), model.activeSessionKey == sessionKey {
                    logoutError = failure
                }
            } else {
                await model.logout()
                if model.activeSessionKey == sessionKey, model.phase == .connected {
                    logoutError = "退出未完成，请重试"
                }
            }
        }
    }

    #if os(macOS)
    private static let footerFont = Theme.font(12)
    #else
    private static let footerFont = Font.caption
    #endif
}

private struct OnboardingCardBackdrop<Content: View>: View {
    private let content: Content

    init(@ViewBuilder content: () -> Content) {
        self.content = content()
    }

    var body: some View {
        ZStack {
            #if os(macOS)
            WorkspaceSurface(kind: .login)
            ScrollView {
                content
                    .padding(34)
                    .frame(width: 420)
                    .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.xl, style: .continuous))
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 30)
            }
            .defaultScrollAnchor(.center)
            #else
            Theme.canvas.ignoresSafeArea()
            ScrollView {
                content
                    .padding(24)
                    .cardStyle(radius: IOSToneRadius.xl)
                    .frame(maxWidth: 420)
                    .frame(maxWidth: .infinity)
                    .padding(.horizontal, 20)
                    .padding(.vertical, 40)
            }
            .scrollDismissesKeyboard(.interactively)
            .defaultScrollAnchor(.center)
            .foregroundStyle(Theme.foreground)
            #endif
        }
    }
}
