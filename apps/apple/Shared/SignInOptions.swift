import SwiftUI
import AuthenticationServices
import NexClientKit
#if os(macOS)
import AppKit
#else
import UIKit
#endif

/// The clock is tied to the destination's deadline, independent of the visible method.
struct VerificationCodeButton: View {
    let resendAt: Date?
    let sending: Bool
    let canSend: Bool
    let action: () -> Void

    var body: some View {
        TimelineView(.periodic(from: .now, by: 1)) { context in
            let wait = max(0, Int((resendAt?.timeIntervalSince(context.date) ?? 0).rounded(.up)))
            let enabled = canSend && wait == 0 && !sending
            Button(action: action) {
                Text(title(sent: resendAt != nil, wait: wait))
                    .font(Self.codeFont).monospacedDigit()
                    .foregroundStyle(enabled ? Theme.brandInk : Theme.muted)
                    .fixedSize()
                    .chatHitTarget()
            }
            .buttonStyle(.plain)
            .disabled(!enabled)
        }
    }

    private func title(sent: Bool, wait: Int) -> String {
        if sending { return "发送中…" }
        if wait > 0 { return "\(wait) 秒后重发" }
        return sent ? "重新获取" : "获取验证码"
    }

    #if os(macOS)
    private static let codeFont = Theme.font(13, weight: .medium)
    #else
    private static let codeFont = Font.footnote.weight(.semibold)
    #endif
}

// MARK: - Shared auth UI controls

extension LoginMode {
    var title: String {
        switch self {
        case .email: "邮箱"
        case .phone: "手机号"
        case .google: "Google"
        case .apple: "Apple"
        }
    }
}

extension AccountProvider {
    var title: String {
        switch self {
        case .phone: "手机号"
        case .google: "Google"
        case .apple: "Apple"
        }
    }

    var loginMode: LoginMode {
        switch self {
        case .phone: .phone
        case .google: .google
        case .apple: .apple
        }
    }
}

/// Multicolor Google "G" mark drawn with exact circular arcs and clipped crossbar.
struct GoogleLogoIcon: View {
    var size: CGFloat = 17

    var body: some View {
        let outerRadius = size * (20.0 / 48.0)
        let midRadius = size * (16.0 / 48.0)
        let strokeWidth = size * (8.0 / 48.0)
        let center = CGPoint(x: size / 2, y: size / 2)
        ZStack {
            // Top arc — Red (#EA4335)
            Path { path in
                path.addArc(center: center, radius: midRadius, startAngle: .degrees(214), endAngle: .degrees(316), clockwise: false)
            }
            .stroke(Color(hex: 0xEA4335), style: StrokeStyle(lineWidth: strokeWidth, lineCap: .butt))

            // Left arc — Yellow (#FBBC05)
            Path { path in
                path.addArc(center: center, radius: midRadius, startAngle: .degrees(144), endAngle: .degrees(216), clockwise: false)
            }
            .stroke(Color(hex: 0xFBBC05), style: StrokeStyle(lineWidth: strokeWidth, lineCap: .butt))

            // Bottom arc — Green (#34A853)
            Path { path in
                path.addArc(center: center, radius: midRadius, startAngle: .degrees(42), endAngle: .degrees(146), clockwise: false)
            }
            .stroke(Color(hex: 0x34A853), style: StrokeStyle(lineWidth: strokeWidth, lineCap: .butt))

            // Lower-right arc + horizontal bar — Blue (#4285F4)
            Path { path in
                path.addArc(center: center, radius: midRadius, startAngle: .degrees(-12), endAngle: .degrees(44), clockwise: false)
            }
            .stroke(Color(hex: 0x4285F4), style: StrokeStyle(lineWidth: strokeWidth, lineCap: .butt))

            Path { path in
                path.addRect(CGRect(
                    x: center.x,
                    y: center.y - strokeWidth / 2,
                    width: outerRadius,
                    height: strokeWidth
                ))
            }
            .fill(Color(hex: 0x4285F4))
        }
        .frame(width: size, height: size)
        .clipShape(Circle())
        .accessibilityHidden(true)
    }
}

struct LoginMethodIcon: View {
    let mode: LoginMode
    var size: CGFloat = 17
    var tint: Color = Theme.foreground

    var body: some View {
        Group {
            switch mode {
            case .email:
                Image(systemName: "envelope")
                    .font(.system(size: size * 0.88, weight: .regular))
                    .foregroundStyle(tint)
            case .phone:
                Image(systemName: "iphone")
                    .font(.system(size: size * 0.94, weight: .regular))
                    .foregroundStyle(tint)
            case .google:
                GoogleLogoIcon(size: size)
            case .apple:
                Image(systemName: "applelogo")
                    .font(.system(size: size * 0.94, weight: .regular))
                    .foregroundStyle(tint)
            }
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}

private struct AuthMethodTriggerWidthKey: PreferenceKey {
    static let defaultValue: CGFloat = 0
    static func reduce(value: inout CGFloat, nextValue: () -> CGFloat) {
        let next = nextValue()
        if next > 0 { value = next }
    }
}

/// Unified in-app dropdown for selecting the sign-in method on Step 1.
/// Selecting an option switches only the controls below (never auto-submits or opens a browser).
struct LoginMethodSelector: View {
    let options: [LoginMode]
    @Binding var selection: LoginMode
    var disabled: Bool = false

    @State private var isOpen = false
    @State private var triggerWidth: CGFloat = 280
    @State private var hoveringTrigger = false
    @State private var hoveredOption: LoginMode?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        VStack(alignment: .leading, spacing: 6) {
            Text("登录方式")
                .font(Self.labelFont)
                .foregroundStyle(Theme.foreground)

            Button {
                guard !disabled else { return }
                isOpen.toggle()
            } label: {
                HStack(spacing: 10) {
                    LoginMethodIcon(mode: selection, size: 17, tint: Theme.foreground)
                    Text(selection.title)
                        .font(Self.valueFont)
                        .foregroundStyle(Theme.foreground)
                        .lineLimit(1)
                    Spacer(minLength: 8)
                    Image(systemName: "chevron.down")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(Theme.muted)
                        .rotationEffect(.degrees(isOpen ? 180 : 0))
                        .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: isOpen)
                }
                .padding(.horizontal, 13)
                .frame(height: 44)
                .frame(maxWidth: .infinity, alignment: .leading)
                #if os(macOS)
                .background(Theme.card, in: shape)
                .overlay(
                    shape.stroke(isOpen ? Theme.brandRing.opacity(0.55) : .clear, lineWidth: 3)
                        .allowsHitTesting(false)
                )
                #else
                .background(isOpen ? Theme.card : Theme.inset, in: shape)
                #endif
                .overlay(
                    shape.strokeBorder(
                        isOpen ? Theme.brand : (hoveringTrigger ? Theme.foreground.opacity(0.24) : Theme.borderStrong),
                        lineWidth: isOpen ? 1 : 0.75
                    )
                    .allowsHitTesting(false)
                )
                .contentShape(shape)
            }
            .buttonStyle(.plain)
            .disabled(disabled)
            .opacity(disabled ? 0.5 : 1)
            .onHover { hoveringTrigger = $0 }
            .background(
                GeometryReader { proxy in
                    Color.clear.preference(key: AuthMethodTriggerWidthKey.self, value: proxy.size.width)
                }
            )
            .onPreferenceChange(AuthMethodTriggerWidthKey.self) { width in
                if width > 0 { triggerWidth = width }
            }
            .accessibilityLabel("登录方式")
            .accessibilityValue(selection.title)
            .accessibilityIdentifier("login-method-selector")
            .popover(isPresented: $isOpen, arrowEdge: .bottom) {
                popoverMenu
                    #if os(iOS)
                    .presentationCompactAdaptation(.popover)
                    #endif
            }
        }
    }

    private var popoverMenu: some View {
        VStack(spacing: 2) {
            ForEach(options, id: \.self) { option in
                let selected = option == selection
                let hovered = hoveredOption == option
                Button {
                    selection = option
                    isOpen = false
                } label: {
                    HStack(spacing: 10) {
                        LoginMethodIcon(mode: option, size: 17, tint: selected ? Theme.brandInk : Theme.foreground)
                        Text(option.title)
                            .font(Self.optionFont(selected: selected))
                            .foregroundStyle(selected ? Theme.brandInk : Theme.foreground)
                            .lineLimit(1)
                        Spacer(minLength: 8)
                        if selected {
                            Image(systemName: "checkmark")
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(Theme.brandInk)
                        }
                    }
                    .padding(.horizontal, 10)
                    .frame(minHeight: 40)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(
                        selected ? Theme.brandSoft : (hovered ? Theme.secondary : Color.clear),
                        in: RoundedRectangle(cornerRadius: 8, style: .continuous)
                    )
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .onHover { isOver in
                    hoveredOption = isOver ? option : (hoveredOption == option ? nil : hoveredOption)
                }
                .accessibilityAddTraits(selected ? .isSelected : [])
            }
        }
        .padding(6)
        .frame(width: max(240, triggerWidth))
        .background(Theme.popover)
    }

    #if os(macOS)
    private static let labelFont = Theme.font(12, weight: .medium)
    private static let valueFont = Theme.font(14, weight: .medium)
    private static func optionFont(selected: Bool) -> Font { Theme.font(14, weight: selected ? .medium : .regular) }
    #else
    private static let labelFont = Font.footnote.weight(.semibold)
    private static let valueFont = Font.body.weight(.medium)
    private static func optionFont(selected: Bool) -> Font { Font.body.weight(selected ? .medium : .regular) }
    #endif
}

struct AuthBackButton: View {
    let disabled: Bool
    let action: () -> Void

    init(disabled: Bool = false, action: @escaping () -> Void) {
        self.disabled = disabled
        self.action = action
    }

    var body: some View {
        Button(action: action) {
            HStack(spacing: 4) {
                Image(systemName: "chevron.left")
                    .font(.system(size: 12, weight: .semibold))
                Text("返回")
                    .font(Self.font)
            }
            .foregroundStyle(Theme.muted)
            .padding(.horizontal, 6)
            .padding(.vertical, 5)
            #if os(iOS)
            .frame(minWidth: 44, minHeight: 44)
            #endif
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(disabled)
        .opacity(disabled ? 0.45 : 1)
        .padding(.leading, -6)
        .padding(.top, -4)
        .accessibilityLabel("返回")
    }

    #if os(macOS)
    private static let font = Theme.font(13, weight: .medium)
    #else
    private static let font = Font.subheadline.weight(.medium)
    #endif
}

struct AuthIdentityPill: View {
    let mode: LoginMode
    let text: String

    var body: some View {
        HStack(spacing: 8) {
            LoginMethodIcon(mode: mode, size: 16, tint: Theme.muted)
            Text(verbatim: text)
                .font(Self.font)
                .foregroundStyle(Theme.foreground)
                .lineLimit(2)
                .truncationMode(.middle)
        }
        .padding(.horizontal, 12)
        #if os(iOS)
        .padding(.vertical, 6)
        .background(Theme.secondary, in: Capsule())
        #else
        .padding(.vertical, 9)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
        #endif
    }

    #if os(macOS)
    private static let font = Theme.font(13.5, weight: .medium)
    #else
    private static let font = Font.subheadline.weight(.medium)
    #endif
}

struct AuthErrorBanner: View {
    let text: String

    var body: some View {
        Text(text)
            .font(Self.font)
            .foregroundStyle(Theme.danger)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 12)
            .padding(.vertical, 9)
            .background(Theme.danger.opacity(0.09), in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
            .fixedSize(horizontal: false, vertical: true)
            .accessibilityIdentifier("login-error")
            #if os(iOS)
            .onChange(of: text, initial: true) { AccessibilityNotification.Announcement(text).post() }
            #endif
    }

    #if os(macOS)
    private static let font = Theme.font(13)
    #else
    private static let font = Font.callout
    #endif
}

struct AuthPrimaryButton: View {
    let title: String
    var loading: Bool = false
    var enabled: Bool = true
    var isDefaultAction: Bool = false
    let action: () -> Void

    var body: some View {
        let base = Button(action: {
            #if os(iOS)
            AuthInput.commitFirstResponder()
            #endif
            action()
        }) {
            HStack(spacing: 8) {
                if loading {
                    ProgressView()
                        .controlSize(.small)
                        #if os(iOS)
                        .tint(Theme.primaryForeground)
                        #endif
                }
                Text(title)
                    .font(Self.font)
            }
            .foregroundStyle(Theme.primaryForeground)
            .frame(maxWidth: .infinity)
            #if os(iOS)
            .frame(minHeight: 48)
            #else
            .frame(height: 44)
            #endif
            .background(Theme.primary, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
            .contentShape(Rectangle())
        }
        #if os(macOS)
        Group {
            if isDefaultAction {
                base.plainActionFeedback().keyboardShortcut(.defaultAction)
            } else {
                base.plainActionFeedback()
            }
        }
        .disabled(!enabled)
        .opacity(enabled ? 1 : 0.45)
        #else
        base
            .iosTonePress(.button)
            .disabled(!enabled)
            .opacity(loading ? 0.78 : 1)
        #endif
    }

    #if os(macOS)
    private static let font = Theme.font(14, weight: .semibold)
    #else
    private static let font = Font.body.weight(.semibold)
    #endif
}

struct AuthSecondaryButton: View {
    let title: String
    var enabled: Bool = true
    let action: () -> Void

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        let base = Button(action: action) {
            Text(title)
                .font(Self.font)
                .foregroundStyle(Theme.foreground)
                .frame(maxWidth: .infinity)
                #if os(iOS)
                .frame(minHeight: 46)
                .background(Theme.secondary, in: shape)
                #else
                .frame(height: 44)
                .background(Theme.card, in: shape)
                .overlay(shape.strokeBorder(Theme.borderStrong, lineWidth: 0.75))
                #endif
                .contentShape(shape)
        }
        #if os(macOS)
        base.plainActionFeedback().disabled(!enabled).opacity(enabled ? 1 : 0.45)
        #else
        base.iosTonePress(.button).disabled(!enabled).opacity(enabled ? 1 : 0.45)
        #endif
    }

    #if os(macOS)
    private static let font = Theme.font(14, weight: .medium)
    #else
    private static let font = Font.body.weight(.medium)
    #endif
}

struct AuthFieldContainer<Content: View>: View {
    #if os(iOS)
    @Environment(\.denseAuth) private var dense
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    #endif
    let label: String
    let active: Bool
    var isError: Bool = false
    var shake: Bool = false
    var trailingPadding: CGFloat = 12
    private let content: Content

    init(
        label: String,
        active: Bool,
        isError: Bool = false,
        shake: Bool = false,
        trailingPadding: CGFloat = 12,
        @ViewBuilder content: () -> Content
    ) {
        self.label = label
        self.active = active
        self.isError = isError
        self.shake = shake
        self.trailingPadding = trailingPadding
        self.content = content()
    }

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        #if os(iOS)
        let errorShake = isError && !reduceMotion
        #endif
        VStack(alignment: .leading, spacing: 6) {
            #if os(iOS)
            if !dense {
                Text(label).font(Self.labelFont).foregroundStyle(Theme.foreground).accessibilityHidden(true)
            }
            #else
            Text(label)
                .font(Self.labelFont)
                .foregroundStyle(Theme.foreground)
            #endif
            content
                .autocorrectionDisabled()
                #if os(macOS)
                .textFieldStyle(.plain)
                .font(Theme.font(14))
                .padding(.leading, 13)
                .padding(.trailing, trailingPadding)
                .frame(height: 44)
                .background(Theme.card, in: shape)
                .overlay(
                    shape.stroke(active ? Theme.brandRing.opacity(0.55) : .clear, lineWidth: 3)
                        .allowsHitTesting(false)
                )
                .overlay(
                    shape.strokeBorder(
                        isError ? Theme.danger : (active ? Theme.brand : Theme.borderStrong),
                        lineWidth: (active || isError) ? 1 : 0.75
                    )
                    .allowsHitTesting(false)
                )
                #else
                .font(.body)
                .padding(.leading, 12)
                .padding(.trailing, trailingPadding)
                .frame(minHeight: 46)
                .background(active || isError ? Theme.canvas : Theme.inset, in: shape)
                .overlay {
                    shape.stroke(active && !isError ? Theme.brandRing : .clear, lineWidth: 4).allowsHitTesting(false)
                    shape.strokeBorder(isError ? Theme.danger : active ? Theme.brand : .clear, lineWidth: 1.25)
                        .allowsHitTesting(false)
                }
                .authShake(errorShake || (shake && !reduceMotion))
                #endif
        }
    }

    #if os(macOS)
    private static var labelFont: Font { Theme.font(12, weight: .medium) }
    #else
    private static var labelFont: Font { Font.footnote.weight(.semibold) }
    #endif
}

/// Full-width Google sign-in button rendered when Step 1 dropdown selects `Google`.
struct GoogleSignInButton: View {
    let disabled: Bool
    let action: () -> Void

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 12, style: .continuous)
        let base = Button(action: {
            #if os(iOS)
            AuthInput.commitFirstResponder()
            #endif
            action()
        }) {
            HStack(spacing: 9) {
                GoogleLogoIcon(size: 17)
                Text("使用 Google 继续")
                    .font(Self.labelFont)
                    .foregroundStyle(Theme.foreground)
            }
            .frame(maxWidth: .infinity)
            .frame(height: 44)
            .background(Theme.card, in: shape)
            .overlay(shape.strokeBorder(Theme.borderStrong, lineWidth: 0.75))
            .contentShape(shape)
        }
        #if os(macOS)
        base.plainActionFeedback().disabled(disabled).opacity(disabled ? 0.5 : 1)
        #else
        base.iosTonePress(.button).disabled(disabled).opacity(disabled ? 0.5 : 1)
        #endif
    }

    #if os(macOS)
    private static let labelFont = Theme.font(14, weight: .medium)
    #else
    private static let labelFont = Font.body.weight(.medium)
    #endif
}

/// Full-width Apple sign-in button rendered when Step 1 dropdown selects `Apple`.
/// iOS uses native `ASAuthorizationAppleIDButton`; macOS renders the browser-flow Apple button (black on light, white on dark).
struct AppleSignInButtonView: View {
    let disabled: Bool
    let action: () -> Void
    #if os(macOS)
    @Environment(\.colorScheme) private var scheme
    #endif

    var body: some View {
        #if os(iOS)
        AppleIDButton(action: action)
            .frame(minWidth: 140, maxWidth: .infinity)
            .frame(height: 48)
            .disabled(disabled)
            .opacity(disabled ? 0.5 : 1)
            .allowsHitTesting(!disabled)
        #else
        let dark = scheme == .dark
        Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: "applelogo")
                    .font(Theme.font(14, weight: .semibold))
                    .accessibilityHidden(true)
                Text("使用 Apple 继续")
                    .font(Theme.font(14, weight: .medium))
            }
            .foregroundStyle(dark ? Color(hex: 0x131417) : Color.white)
            .frame(maxWidth: .infinity)
            .frame(height: 44)
            .background(dark ? Color.white : Color(hex: 0x131417), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .contentShape(Rectangle())
            .accessibilityElement(children: .combine)
        }
        .plainActionFeedback()
        .disabled(disabled)
        .opacity(disabled ? 0.5 : 1)
        #endif
    }
}

/// Replaces the entire auth card body while waiting for browser OAuth completion (Google, or Apple on macOS).
struct BrowserAuthWaitingView: View {
    let provider: String
    let onCancel: () -> Void

    private var providerTitle: String {
        switch provider.lowercased() {
        case "google": "Google"
        case "apple": "Apple"
        default: provider
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            HStack(spacing: 11) {
                #if os(macOS)
                BrandMark(size: 36)
                Text("\(providerTitle) 授权").font(Theme.font(21, weight: .semibold))
                #else
                GoogleLogoIcon(size: 22)
                Text("\(providerTitle) 授权").font(.title2.weight(.semibold)).accessibilityAddTraits(.isHeader)
                #endif
            }

            VStack(spacing: 14) {
                #if os(iOS)
                HStack(spacing: 10) {
                    ProgressView().tint(Theme.brand)
                    Text("请在浏览器中完成 \(providerTitle) 授权").font(Self.copyFont)
                }
                .frame(maxWidth: .infinity, minHeight: 48, alignment: .leading)
                .padding(.horizontal, 14)
                .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 12))
                #else
                ProgressView()
                    .controlSize(.regular)
                    .padding(.top, 8)
                Text("请在浏览器中完成 \(providerTitle) 授权")
                    .font(Self.copyFont)
                    .foregroundStyle(Theme.muted)
                    .multilineTextAlignment(.center)
                #endif
                AuthSecondaryButton(title: "取消", action: onCancel)
                    .padding(.top, 4)
            }
            .frame(maxWidth: .infinity)
        }
    }

    #if os(macOS)
    private static let copyFont = Theme.font(13.5)
    #else
    private static let copyFont = Font.callout
    #endif
}

// MARK: - Step 2c (new identity) & Step 3 (bind existing email account)

struct AccountChoiceView: View {
    let model: AppModel
    let choice: AccountChoice
    private enum Step { case choose, link }
    private enum Field { case email, password }

    @State private var step = Step.choose
    @State private var email = ""
    @State private var password = ""
    @State private var showPassword = false
    @State private var error: String?
    @State private var shakeField: Field?
    #if os(iOS)
    @State private var focus: Field?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    #else
    @FocusState private var focus: Field?
    #endif

    private var chooseTitle: String {
        switch choice.provider {
        case .phone: "首次使用此手机号"
        case .google: "首次使用此 Google 账号"
        case .apple: "首次使用此 Apple 账号"
        }
    }

    private var verifiedDisplay: String {
        if let display = choice.display, !display.isEmpty { return display }
        if let phone = choice.phone, !phone.isEmpty {
            return phone.hasPrefix("+") ? phone : "+86 \(phone)"
        }
        switch choice.provider {
        case .phone: return "已验证手机号"
        case .google: return "Google 账号"
        case .apple: return "Apple ID"
        }
    }

    private var canLink: Bool {
        !email.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !password.isEmpty
    }

    private var linkButtonEnabled: Bool {
        #if os(iOS)
        return !model.isLoggingIn
        #else
        return canLink && !model.isLoggingIn
        #endif
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            switch step {
            case .choose:
                #if os(iOS)
                HStack {
                    AuthBackButton(disabled: model.isLoggingIn, action: cancelChoice).layoutPriority(1)
                    Spacer(minLength: 6)
                    AuthIdentityPill(mode: choice.provider.loginMode, text: verifiedDisplay)
                }
                Text(chooseTitle).font(Self.titleFont).accessibilityAddTraits(.isHeader)
                #else
                AuthBackButton(disabled: model.isLoggingIn, action: cancelChoice)
                Text(chooseTitle)
                    .font(Self.titleFont)
                    .foregroundStyle(Theme.foreground)
                AuthIdentityPill(mode: choice.provider.loginMode, text: verifiedDisplay)
                #endif
                Text("创建新账号会开启独立工作区，已有邮箱账号可选择绑定。")
                    .font(Self.copyFont)
                    .foregroundStyle(Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
                if let error {
                    AuthErrorBanner(text: error)
                }
                VStack(spacing: 12) {
                    AuthPrimaryButton(
                        title: model.isLoggingIn ? "正在创建…" : "创建新账号",
                        loading: model.isLoggingIn,
                        enabled: !model.isLoggingIn,
                        isDefaultAction: true
                    ) {
                        submit(.register)
                    }
                    AuthSecondaryButton(
                        title: "绑定已有邮箱账号",
                        enabled: !model.isLoggingIn
                    ) {
                        error = nil
                        password = ""
                        showPassword = false
                        step = .link
                    }
                }

            case .link:
                AuthBackButton(disabled: model.isLoggingIn) {
                    password = ""
                    showPassword = false
                    error = nil
                    focus = nil
                    step = .choose
                }
                Text("绑定已有邮箱账号")
                    .font(Self.titleFont)
                    .foregroundStyle(Theme.foreground)
                VStack(spacing: 14) {
                    AuthFieldContainer(label: "原账号邮箱", active: focus == .email,
                                       shake: shakeField == .email) {
                        #if os(iOS)
                        AuthInput(prompt: "输入原账号邮箱", label: "原账号邮箱", text: $email,
                                  focused: $focus.authFocus(.email), frozen: model.isLoggingIn,
                                  type: .username, keyboard: .emailAddress, returnKey: .next) { focus = .password }
                        #else
                        TextField("输入原账号邮箱", text: $email)
                            .textContentType(.username)
                            .focused($focus, equals: .email)
                            .submitLabel(.next)
                            .onSubmit { focus = .password }
                            .accessibilityLabel("原账号邮箱")
                        #endif
                    }
                    .onChange(of: email) { error = nil }

                    AuthFieldContainer(label: "原账号密码", active: focus == .password,
                                       shake: shakeField == .password, trailingPadding: 4) {
                        HStack(spacing: 4) {
                            #if os(iOS)
                            AuthInput(prompt: "输入原账号密码", label: "原账号密码", text: $password,
                                      focused: $focus.authFocus(.password), frozen: model.isLoggingIn,
                                      type: .password, secure: !showPassword, submit: link)
                            #else
                            Group {
                                if showPassword {
                                    TextField("输入原账号密码", text: $password)
                                } else {
                                    SecureField("输入原账号密码", text: $password)
                                }
                            }
                            .textContentType(.password)
                            .focused($focus, equals: .password)
                            .submitLabel(.go)
                            .onSubmit(link)
                            .accessibilityLabel("原账号密码")
                            #endif

                            Button {
                                let wasFocused = focus == .password
                                showPassword.toggle()
                                if wasFocused { Task { focus = .password } }
                            } label: {
                                Image(systemName: showPassword ? "eye.slash" : "eye")
                                    .foregroundStyle(Theme.muted)
                                    #if os(iOS)
                                    .frame(width: 44, height: 44)
                                    #else
                                    .frame(width: 36, height: 44)
                                    #endif
                                    .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            #if os(iOS)
                            .disabled(model.isLoggingIn)
                            #endif
                            .accessibilityLabel(showPassword ? "隐藏密码" : "显示密码")
                        }
                    }
                    .onChange(of: password) { if !password.isEmpty { error = nil } }

                    if let error {
                        AuthErrorBanner(text: error)
                    }

                    AuthPrimaryButton(
                        title: model.isLoggingIn ? "正在绑定…" : "验证并绑定",
                        loading: model.isLoggingIn,
                        enabled: linkButtonEnabled,
                        isDefaultAction: true,
                        action: link
                    )
                }
                .onAppear { focus = .email }
            }
        }
        #if os(iOS)
        .animation(.easeOut(duration: reduceMotion ? 0.16 : 0.22), value: step)
        .preference(key: AuthPresentationKey.self,
                    value: AuthPresentation(step: step == .link ? .bind : .choice, busy: model.isLoggingIn,
                                            privateEntry: focus == .password && !showPassword, error: error))
        #else
        .disabled(model.isLoggingIn)
        #endif
        .onChange(of: model.isLoggingIn) {
            if model.isLoggingIn { showPassword = false }
        }
    }

    #if os(macOS)
    private static let titleFont = Theme.font(21, weight: .semibold)
    private static let copyFont = Theme.font(13.5)
    #else
    private static let titleFont = Font.title2.weight(.semibold)
    private static let copyFont = Font.callout
    #endif

    private func cancelChoice() {
        password = ""
        showPassword = false
        model.cancelAccountChoice()
    }

    private func link() {
        let trimmedEmail = email.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedEmail.isEmpty else {
            error = "请输入原账号邮箱"
            focusAndShake(.email)
            return
        }
        guard !password.isEmpty else {
            error = "请输入原账号密码"
            focusAndShake(.password)
            return
        }
        let secret = password
        #if os(macOS)
        password = ""
        focus = nil
        #endif
        showPassword = false
        submit(.link(email: trimmedEmail, password: secret))
    }

    private func submit(_ decision: AccountDecision) {
        error = nil
        Task {
            #if os(iOS)
            defer { password = "" }
            #endif
            do { try await model.completeAccountChoice(decision) }
            catch {
                let failure = CoreError.wrap(error)
                if case .link = decision, failure.status == 400 {
                    let text = failure.message.trimmingCharacters(in: .whitespacesAndNewlines)
                    self.error = (!text.isEmpty && text != CoreError.statusText(400)) ? text : "原邮箱或密码不正确，请重新输入"
                } else {
                    self.error = failure.message
                }
            }
        }
    }

    private func focusAndShake(_ field: Field) {
        focus = field
        shakeField = nil
        DispatchQueue.main.async { shakeField = field }
    }
}

// MARK: - Browser sign-in

enum BrowserSignInEnd: Sendable {
    /// The page sent the user back to `nexbot://auth/complete` (no credential in it): time to poll.
    case returned
    /// The user closed the browser sheet or declined to open it.
    case closed
    case failed
}

/// The system browser sheet (`ASWebAuthenticationSession`, shared cookies) of a Core browser sign-in. Its end only
/// wakes or stops the poll: the session itself always comes from Core.
@MainActor
final class BrowserSignIn {
    private var session: ASWebAuthenticationSession?
    private var anchor: WebAnchorProvider?
    private var generation = 0
    private(set) var result: BrowserSignInEnd?

    /// Shows `url`; false when the sheet cannot be shown. `ended` is not called after ``cancel()``.
    func open(_ url: URL, ended: @escaping @MainActor @Sendable (BrowserSignInEnd) -> Void = { _ in }) -> Bool {
        cancel()
        let run = generation
        let deliver: @MainActor @Sendable (BrowserSignInEnd) -> Void = { [weak self] end in
            guard let self, self.generation == run else { return }
            self.session = nil; self.anchor = nil
            self.result = end
            ended(end)
        }
        // AuthenticationServices may call back on any thread: the handler is not main-actor isolated.
        let session = ASWebAuthenticationSession(url: url, callbackURLScheme: "nexbot") { @Sendable callbackURL, error in
            let end: BrowserSignInEnd
            if callbackURL != nil { end = .returned }
            else if let error = error as? ASWebAuthenticationSessionError, error.code == .canceledLogin { end = .closed }
            else { end = .failed }
            Task { @MainActor in deliver(end) }
        }
        let provider = WebAnchorProvider(anchor: signInAnchor())
        session.presentationContextProvider = provider
        session.prefersEphemeralWebBrowserSession = false
        self.session = session; anchor = provider
        guard session.start() else { self.session = nil; anchor = nil; return false }
        return true
    }

    /// Closes the sheet if it is up.
    func cancel() {
        generation += 1
        result = nil
        session?.cancel()
        session = nil; anchor = nil
    }
}

private final class WebAnchorProvider: NSObject {
    private let anchor: ASPresentationAnchor
    init(anchor: ASPresentationAnchor) { self.anchor = anchor }
}

extension WebAnchorProvider: ASWebAuthenticationPresentationContextProviding {
    nonisolated func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor { anchor }
}

// MARK: - Native Sign in with Apple (iOS only: macOS uses the browser flow and carries no Sign in with Apple entitlement)

#if os(iOS)
/// One `ASAuthorizationAppleIDRequest` (full name and email) with Core's hashed nonce.
@MainActor
final class AppleSignIn {
    /// Kept alive while the system sheet is up (the controller holds its delegate weakly).
    private var running: (controller: ASAuthorizationController, delegate: AppleSignInDelegate)?

    /// Throws ``CoreError/cancelled`` when the user closes the sheet.
    func authorize(hashedNonce: String) async throws -> AppleIDCredential {
        let request = ASAuthorizationAppleIDProvider().createRequest()
        request.requestedScopes = [.fullName, .email]
        request.nonce = hashedNonce
        let controller = ASAuthorizationController(authorizationRequests: [request])
        let delegate = AppleSignInDelegate(anchor: signInAnchor())
        controller.delegate = delegate
        controller.presentationContextProvider = delegate
        running = (controller, delegate)
        defer { running = nil }
        return try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<AppleIDCredential, Error>) in
            delegate.begin(continuation)
            controller.performRequests()
        }
    }
}

/// Turns the controller's callback (on whatever thread AuthenticationServices uses) into one resume of the waiting call.
private final class AppleSignInDelegate: NSObject {
    private let anchor: ASPresentationAnchor
    private let lock = NSLock()
    private var continuation: CheckedContinuation<AppleIDCredential, Error>?

    init(anchor: ASPresentationAnchor) { self.anchor = anchor }

    func begin(_ continuation: CheckedContinuation<AppleIDCredential, Error>) {
        lock.withLock { self.continuation = continuation }
    }

    func complete(_ result: Result<AppleIDCredential, Error>) {
        let waiting = lock.withLock { () -> CheckedContinuation<AppleIDCredential, Error>? in
            let current = self.continuation
            self.continuation = nil
            return current
        }
        waiting?.resume(with: result)
    }
}

extension AppleSignInDelegate: ASAuthorizationControllerDelegate, ASAuthorizationControllerPresentationContextProviding {
    nonisolated func presentationAnchor(for controller: ASAuthorizationController) -> ASPresentationAnchor { anchor }

    nonisolated func authorizationController(controller: ASAuthorizationController, didCompleteWithAuthorization authorization: ASAuthorization) {
        guard let credential = authorization.credential as? ASAuthorizationAppleIDCredential,
              let tokenData = credential.identityToken, let token = String(data: tokenData, encoding: .utf8), !token.isEmpty
        else { complete(.failure(CoreError(kind: .unsupported, message: "Apple 登录结果无效，请重试"))); return }
        complete(.success(AppleIDCredential(identityToken: token,
                                            authorizationCode: credential.authorizationCode.flatMap { String(data: $0, encoding: .utf8) },
                                            givenName: credential.fullName?.givenName,
                                            familyName: credential.fullName?.familyName)))
    }

    nonisolated func authorizationController(controller: ASAuthorizationController, didCompleteWithError error: any Error) {
        if let error = error as? ASAuthorizationError, error.code == .canceled { complete(.failure(CoreError.cancelled)); return }
        complete(.failure(CoreError(kind: .unsupported, message: "Apple 登录失败，请重试")))
    }
}

/// The system Sign in with Apple button (`ASAuthorizationAppleIDButton`, HIG): black on light, white on dark. Its tap runs
/// `action`, which first asks Core for the nonce; SwiftUI's `SignInWithAppleButton` would build the request before that.
struct AppleIDButton: View {
    let action: () -> Void
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        AppleIDButtonHost(style: scheme == .dark ? .white : .black, action: action).id(scheme)
    }
}

@MainActor
private final class AppleIDButtonTarget: NSObject {
    var action: () -> Void
    init(action: @escaping () -> Void) { self.action = action }
    @objc func tap() { action() }
}

private struct AppleIDButtonHost: UIViewRepresentable {
    let style: ASAuthorizationAppleIDButton.Style
    let action: () -> Void

    func makeCoordinator() -> AppleIDButtonTarget { AppleIDButtonTarget(action: action) }

    func makeUIView(context: Context) -> ASAuthorizationAppleIDButton {
        let button = ASAuthorizationAppleIDButton(authorizationButtonType: .continue, authorizationButtonStyle: style)
        button.cornerRadius = 12
        button.addTarget(context.coordinator, action: #selector(AppleIDButtonTarget.tap), for: .touchUpInside)
        return button
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: ASAuthorizationAppleIDButton, context: Context) -> CGSize? {
        guard let width = proposal.width, width.isFinite, let height = proposal.height, height.isFinite else { return nil }
        return CGSize(width: max(140, width), height: max(44, height))
    }

    func updateUIView(_ button: ASAuthorizationAppleIDButton, context: Context) {
        context.coordinator.action = action
        button.isEnabled = context.environment.isEnabled
    }
}
#endif

/// The key window, which presents the system sign-in sheets.
@MainActor
private func signInAnchor() -> ASPresentationAnchor {
    #if os(macOS)
    return NSApp.keyWindow ?? NSApp.mainWindow ?? NSApp.windows.first(where: { $0.isVisible }) ?? ASPresentationAnchor()
    #else
    let windows = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.flatMap(\.windows)
    return windows.first(where: { $0.isKeyWindow }) ?? windows.first ?? ASPresentationAnchor()
    #endif
}
