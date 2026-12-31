import SwiftUI
import NexClientKit

enum AuthStep {
    case launch, entry, password, register, phone, waiting, choice, bind, nickname
}

struct AuthPresentation: Equatable {
    var step: AuthStep
    var busy = false
    var privateEntry = false
    var error: String?
}

struct AuthPresentationKey: PreferenceKey {
    static let defaultValue: AuthPresentation? = nil
    static func reduce(value: inout AuthPresentation?, nextValue: () -> AuthPresentation?) {
        value = value ?? nextValue()
    }
}

private struct SheetHeightKey: PreferenceKey {
    static let defaultValue: CGFloat = 0
    static func reduce(value: inout CGFloat, nextValue: () -> CGFloat) {
        value = max(value, nextValue())
    }
}

extension EnvironmentValues {
    @Entry var compactAuth = false
    @Entry var denseAuth = false
}

/// The system changes the available height as the keyboard moves. Measure only the
/// form's intrinsic height and leave overflow to the native scrolling container.
struct AuthSheet<Content: View>: View {
    @ViewBuilder let content: () -> Content
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var measured: CGFloat = 0

    var body: some View {
        GeometryReader { proxy in
            let size = proxy.size
            let compact = size.height < 560 || proxy.safeAreaInsets.bottom > 100
            let minimumStage = min(size.height, compact ? 44 : 120)
            let height = min(size.height - minimumStage, max(measured, size.height * (compact ? 0.58 : 0.38)))
            let shape = UnevenRoundedRectangle(topLeadingRadius: 28, topTrailingRadius: 28)
            ScrollView {
                content()
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, size.width < 351 ? 16 : 24)
                    .padding(.vertical, size.height < 335 ? 7 : compact ? 10 : 22)
                    .onGeometryChange(for: CGFloat.self) { ceil($0.size.height) } action: { measured = $0 }
            }
            .scrollDismissesKeyboard(.interactively)
            .scrollBounceBehavior(.basedOnSize)
            .environment(\.compactAuth, compact)
            .environment(\.denseAuth, size.height < 405)
            .frame(height: height)
            .clipShape(shape)
            .background {
                shape.fill(Theme.canvas)
                    .shadow(color: .black.opacity(0.08), radius: 16, y: -4)
                    .ignoresSafeArea(.container, edges: .bottom)
            }
            .frame(maxHeight: .infinity, alignment: .bottom)
            .preference(key: SheetHeightKey.self, value: height)
            .animation(reduceMotion ? nil : .spring(duration: 0.46, bounce: 0.08), value: measured)
        }
    }
}

/// Read frames in window coordinates. The real destinations live in different
/// hosting views (navigation toolbar, List cell and safe-area inset).
@MainActor final class AuthLanding {
    enum Slot { case assistant, agent, chat }
    private var markers: [Slot: WeakMarker] = [:]
    private struct WeakMarker { weak var view: UIView? }

    func attach(_ view: UIView, to slot: Slot) { markers[slot] = WeakMarker(view: view) }

    func frame(_ slot: Slot) -> CGRect? {
        guard let view = markers[slot]?.view, let window = view.window, !view.bounds.isEmpty else { return nil }
        let rect = view.convert(view.bounds, to: window)
        return window.bounds.contains(rect) ? rect : nil
    }
}

extension EnvironmentValues {
    @Entry var authLanding: AuthLanding?
    @Entry var openFirstAssistant = false
}

private struct AuthMarker: UIViewRepresentable {
    let landing: AuthLanding
    let slot: AuthLanding.Slot

    func makeUIView(context: Context) -> UIView {
        let view = UIView()
        view.isUserInteractionEnabled = false
        return view
    }

    func updateUIView(_ view: UIView, context: Context) { landing.attach(view, to: slot) }
}

private struct LandingTarget: ViewModifier {
    let slot: AuthLanding.Slot?
    @Environment(\.authLanding) private var landing

    func body(content: Content) -> some View {
        content.background {
            if let slot, let landing { AuthMarker(landing: landing, slot: slot).accessibilityHidden(true) }
        }
    }
}

extension View {
    func authTarget(_ slot: AuthLanding.Slot?) -> some View { modifier(LandingTarget(slot: slot)) }
}

/// Keep a single pair of actors across launch, every login step and nickname.
/// Destinations mount immediately underneath the non-interactive exit animation.
struct AuthStageView<Content: View>: View {
    let model: AppModel
    let starting: Bool
    @ViewBuilder let content: () -> Content
    @State private var sheetHeight: CGFloat = 0
    @State private var presentation = AuthPresentation(step: .entry)
    @State private var nicknameSession: String?
    @State private var intro = true
    @State private var mounted = true
    @State private var landing = AuthLanding()
    @State private var arriving = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var loggingIn: Bool {
        if case .loggedOut = model.phase { return true }
        return false
    }

    private var justNamed: Bool {
        nicknameSession != nil && nicknameSession == model.activeSessionKey
    }

    private var visible: Bool {
        if loggingIn || model.needsNickname { return true }
        // Interactive logins needn't wait for a directory refresh. Keep the
        // original launch gate for resume, and never bypass account checks.
        if model.lastLoginWasInteractive || justNamed, model.phase == .connected, !model.isResolvingNicknameStatus,
           model.workspace != nil { return false }
        return starting
    }

    private var launching: Bool { starting || (intro && loggingIn && !reduceMotion) }

    var body: some View {
        ZStack {
            content()
                .environment(\.openFirstAssistant, mounted && justNamed && model.opensOnDirectory)
                .environment(\.authLanding, !visible && mounted && !reduceMotion ? landing : nil)
                .allowsHitTesting(!visible).accessibilityHidden(visible)
            if mounted || visible {
                stage
                    .allowsHitTesting(visible)
                    .accessibilityHidden(!visible)
                    .transition(.opacity)
            }
        }
        .task {
            try? await Task.sleep(for: .milliseconds(900))
            if !Task.isCancelled { intro = false }
        }
        .onChange(of: model.activeSessionKey) { nicknameSession = nil }
        .task(id: visible) {
            if visible {
                mounted = true
                arriving = false
                landing = AuthLanding()
                return
            }
            do {
                if !reduceMotion && (model.lastLoginWasInteractive || justNamed) && model.workspace != nil {
                    try await Task.sleep(for: .milliseconds(175))
                    arriving = true
                    try await Task.sleep(for: .milliseconds(310))
                }
                withAnimation(.easeOut(duration: 0.1)) { mounted = false }
            } catch { /* An auth screen replaced the workspace. */ }
        }
    }

    private var stage: some View {
        ZStack {
            LinearGradient(colors: [
                Theme.dynamic(light: 0xF1F5FE, dark: 0x12192B),
                Theme.dynamic(light: 0xDCE9FC, dark: 0x1C2C50)
            ], startPoint: .top, endPoint: .bottom)
            .ignoresSafeArea()
            .opacity(visible ? 1 : 0)
            .animation(.easeOut(duration: 0.24), value: visible)
            .onTapGesture {
                UIApplication.shared.sendAction(#selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil)
            }
            ZStack {
                GeometryReader { proxy in
                    let launch = visible && launching
                    let height = max(0, proxy.size.height - (launch ? 0 : sheetHeight))
                    let compact = proxy.size.height < 560 || proxy.safeAreaInsets.bottom > 100
                    AuthActors(presentation: launch ? AuthPresentation(step: .launch) : presentation,
                               size: CGSize(width: proxy.size.width, height: height), compact: compact,
                               spacious: !model.loginMethods.showsMethodSelector,
                               exiting: !visible, arriving: arriving, landing: landing,
                               origin: proxy.frame(in: .global).origin)
                        .accessibilityHidden(true)
                        .allowsHitTesting(false)
                }
                if loggingIn {
                    LoginView(model: model)
                        .offset(y: launching && !reduceMotion ? sheetHeight + 50 : 0)
                        .opacity(launching ? 0 : 1)
                        .accessibilityHidden(launching)
                        .allowsHitTesting(!launching)
                        .animation(reduceMotion ? .easeOut(duration: 0.16) : .spring(duration: 0.46, bounce: 0.08),
                                   value: launching)
                } else if model.needsNickname {
                    NicknameOnboardingView(model: model, onSubmittingSession: { nicknameSession = $0 })
                        .id(model.activeSessionKey)
                }
                if visible && launching {
                    Color.clear.contentShape(Rectangle())
                        .onTapGesture { intro = false }
                        .accessibilityElement(children: .ignore)
                        .accessibilityLabel("NexBot 正在启动")
                }
            }
            .frame(maxWidth: 480)
            .foregroundStyle(Theme.foreground)
            .onPreferenceChange(SheetHeightKey.self) { if $0 > 0 { sheetHeight = $0 } }
            .onPreferenceChange(AuthPresentationKey.self) { if let value = $0 { presentation = value } }
        }
    }
}

private struct AuthActors: View {
    let presentation: AuthPresentation
    let size: CGSize
    let compact: Bool
    let spacious: Bool
    let exiting: Bool
    let arriving: Bool
    let landing: AuthLanding
    let origin: CGPoint
    @Environment(\.colorScheme) private var colors
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var previous: AuthLayout?
    @State private var failure = false
    @State private var celebrating = false
    @State private var pressed = false

    private var step: AuthStep { presentation.step }
    private var mood: PlushMotion.AuthMood {
        if step == .launch { return .launch }
        if step == .waiting { return .watching }
        if presentation.busy { return .anticipating }
        return presentation.privateEntry ? .privatePeek : .idle
    }

    var body: some View {
        let current = AuthLayout(step: step, size: size, compact: compact, spacious: spacious)
        let layout = exiting ? previous ?? current : current
        ZStack {
            // The two small keys share one motion layer, paused with the keyboard.
            TimelineView(.animation(minimumInterval: 1.0 / 30,
                                    paused: compact || exiting || reduceMotion || scenePhase != .active)) { clock in
                let wave = sin(clock.date.timeIntervalSinceReferenceDate * 1.5)
                ZStack {
                    key("home-command", width: 56, at: layout.command)
                    key("home-prompt", width: 64, at: layout.prompt)
                }
                .offset(y: reduceMotion || compact ? 0 : 3 * wave)
            }
            key("enter-light", width: 200, at: layout.enter)
                .offset(y: pressed ? 5 : 0)
                .animation(.spring(duration: 0.16, bounce: 0.22), value: pressed)
            actor(.green, at: layout.green)
                .zIndex(step == .phone || step == .waiting ? 2 : 0)
            actor(.blue, at: layout.blue).zIndex(1)
            if step == .launch {
                Text("NexBot").font(.title2.weight(.semibold))
                    .position(x: size.width / 2, y: layout.blue.y + layout.blue.scale * 194)
            }
        }
        .opacity(size.height < 36 ? 0 : 1)
        .animation(reduceMotion ? nil : .spring(duration: 0.46, bounce: 0.08), value: layout)
        .animation(reduceMotion ? nil : .easeOut(duration: 0.22), value: presentation.privateEntry)
        .onChange(of: current, initial: true) { if !exiting { previous = current } }
        .task(id: presentation.error) {
            failure = presentation.error != nil && !reduceMotion
            if failure {
                try? await Task.sleep(for: .milliseconds(520))
                if !Task.isCancelled { failure = false }
            }
        }
        .task(id: exiting ? 2 : step == .nickname ? 1 : 0) {
            guard !reduceMotion, exiting || step == .nickname else {
                celebrating = false
                pressed = false
                return
            }
            celebrating = true
            pressed = true
            do {
                try await Task.sleep(for: .milliseconds(95))
                pressed = false
                try await Task.sleep(for: .milliseconds(245))
                celebrating = false
            } catch { /* Screen replaced. */ }
        }
    }

    private func actor(_ avatar: PlushAvatar, at pose: AuthPose) -> some View {
        let blue = avatar == .blue
        let width: CGFloat = blue ? 160 : 152
        let chat = step == .nickname
        let destination = arriving && !reduceMotion
            ? landing.frame(blue ? (chat ? .chat : .assistant) : .agent) : nil
        let farewell = arriving && !blue && (chat || destination == nil)
        let target = farewell ? nil : destination
        let scale = target.map { $0.width / width } ?? (farewell ? 0.30 : pose.scale)
        let x = target.map { $0.midX - origin.x } ?? (farewell ? size.width * 0.78 : pose.x)
        let y = target.map { $0.midY - origin.y } ?? (farewell ? 18 : pose.y)
        let state: CompanionState = celebrating || exiting ? .done : failure && blue ? .failed : .idle
        return PlushAvatarBody(avatar: avatar, state: state, size: width, animated: !reduceMotion && pose.opacity > 0 && size.height >= 36, authMood: mood)
            .scaleEffect(scale)
            .rotationEffect(.degrees(arriving ? (farewell ? 14 : 0) : pose.angle))
            .position(x: x, y: y)
            .opacity(arriving && target == nil ? 0 : pose.opacity)
            .animation(reduceMotion ? nil : .easeOut(duration: 0.30), value: arriving)
    }

    @ViewBuilder private func key(_ name: String, width: CGFloat, at pose: AuthPose) -> some View {
        if let image = PlushArtwork.image(name, small: false) {
            Image(decorative: image, scale: 1).resizable().scaledToFit().frame(width: width)
                .brightness(colors == .dark ? -0.08 : 0)
                .shadow(color: .black.opacity(colors == .dark ? 0.4 : 0.14), radius: 10, y: 9)
                .scaleEffect(pose.scale)
                .rotationEffect(.degrees(pose.angle))
                .position(x: pose.x, y: pose.y)
                .opacity(arriving ? 0 : pose.opacity)
                .animation(.easeOut(duration: 0.20), value: arriving)
        }
    }
}

private struct AuthPose: Equatable {
    let x, y, scale: CGFloat
    let angle, opacity: Double
    init(_ x: CGFloat, _ y: CGFloat, _ scale: CGFloat, _ angle: Double, _ opacity: Double = 1) {
        self.x = x
        self.y = y
        self.scale = scale
        self.angle = angle
        self.opacity = opacity
    }
}

/// Coordinates use the prototype's 390pt canvas, measured from the top safe edge.
private struct AuthLayout: Equatable {
    let blue, green, enter, command, prompt: AuthPose

    init(step: AuthStep, size: CGSize, compact: Bool, spacious: Bool) {
        let w = size.width, h = size.height
        if step == .launch {
            let s = min(w / 390, h / 760)
            blue = .init(w / 2 - 2 * s, h * 0.42, 0.98 * s, -1)
            green = .init(w / 2 + 48 * s, h * 0.42 - 26 * s, 0.52 * s, 8, 0)
            enter = .init(w / 2, h * 0.42 + 88 * s, 0.94 * s, 0)
            command = .init(w * 0.18, h * 0.23, 0.86 * s, -12)
            prompt = .init(w * 0.83, h * 0.52, 0.86 * s, 10)
            return
        }
        if compact || h < 118 {
            let s = min(w / 390, 1, (h + 8) / 86)
            let b = step == .register ? min(0.35, 0.37 * s) : 0.39 * s
            blue = .init(w * 0.425, h - 30 * s, b, -2)
            green = .init(w * 0.585, h - 32 * s, b * 0.92, 5)
            enter = .init(w * 0.43, h + 14, 0.42 * s, 0, 0)
            command = .init(w * 0.16, 16, 0.42 * s, -14, 0)
            prompt = .init(w * 0.84, 18, 0.42 * s, 14, 0)
            return
        }
        let s = min(w / 390, h / 260, 1.06)
        let b, g, y: CGFloat
        switch step {
        case .entry, .nickname, .launch:
            let nick = step == .nickname
            b = (nick ? 0.95 : spacious ? 0.94 : 0.89) * s
            g = (nick ? 0.80 : spacious ? 0.78 : 0.74) * s
            y = h * (spacious ? 0.52 : 0.51)
            blue = .init(w * (nick ? 0.415 : 0.42), y, b, nick ? -1 : -2)
            green = .init(w * (nick ? 0.675 : 0.655), y - 30 * b, g, nick ? -4 : 5.5)
            command = .init(w * 0.16, y - 80 * b, 0.76 * b, -11)
            prompt = .init(w * 0.86, y + 28 * b, 0.78 * b, 9)
        case .password:
            b = 0.94 * s
            y = h * 0.5
            blue = .init(w * 0.455, y, b, 1.5)
            green = .init(w * 0.745, y - 42 * b, 0.62 * s, 7)
            command = .init(w * 0.15, y - 62 * b, 0.72 * b, -15)
            prompt = .init(w * 0.86, y + 22 * b, 0.62 * b, 14)
        case .register:
            let rs = min(w / 390, h / 190, 0.84)
            b = 0.82 * rs
            y = h * 0.46
            blue = .init(w * 0.38, y, b, -1.5)
            green = .init(w * 0.635, y - 10 * b, 0.74 * rs, 4)
            command = .init(w * 0.135, y - 44 * b, 0.66 * b, -12)
            prompt = .init(w * 0.87, y + 16 * b, 0.66 * b, 10)
        case .phone:
            b = 0.84 * s
            y = h * 0.5
            blue = .init(w * 0.36, y, b, -3)
            green = .init(w * 0.665, y - 12 * b, b, -3.5)
            command = .init(w * 0.14, y - 66 * b, 0.70 * b, -12)
            prompt = .init(w * 0.865, y - 58 * b, 0.82 * b, 11)
        case .waiting:
            b = 0.88 * s
            y = h * 0.5
            blue = .init(w * 0.35, y, b, -3)
            green = .init(w * 0.68, y - 28 * b, 0.86 * s, 4)
            command = .init(w * 0.16, y - 82 * b, 0.8 * b, -10)
            prompt = .init(w * 0.86, y + 32 * b, 0.78 * b, 10)
        case .choice, .bind:
            b = 0.86 * s
            y = h * 0.5
            blue = .init(w * 0.355, y, b, 3)
            green = .init(w * 0.67, y - 12 * b, 0.80 * s, -5)
            command = .init(w * 0.145, y - 76 * b, 0.74 * b, -12)
            prompt = .init(w * 0.855, y - 72 * b, 0.74 * b, 12)
        }
        enter = .init(blue.x + 0.015 * w, y + (step == .register ? 52 : 56) * b, b * 0.97, 0)
    }
}

extension PlushMotion {
    enum AuthMood { case launch, idle, privatePeek, anticipating, watching }

    static func auth(_ mood: AuthMood, avatar: PlushAvatar, state: CompanionState, elapsed: Double) -> Self {
        let blue = avatar == .blue
        if state == .done { return .sample(state: .done, elapsed: elapsed * 2.8, small: false) }
        if state == .failed { return .sample(state: .failed, elapsed: elapsed * 1.2, small: false) }
        var pose = sample(state: .idle, elapsed: elapsed + (blue ? 0 : 1.2), small: false)
        if !blue { pose.lift = 0.025 * sin(elapsed * 2 * .pi / 3.8) }
        switch mood {
        case .launch:
            var pose = launch(elapsed: elapsed)
            pose.lift += 0.11 * sin(.pi * min(1, max(0, elapsed / 0.48)))
            return pose
        case .idle:
            pose.gazeX = blue ? 0.03 : -0.13
            pose.gazeY = 0.19
        case .privatePeek:
            pose.rotation = blue ? -5 : 3
            pose.gazeX = blue ? 0.20 : -0.16
            pose.gazeY = -0.24
        case .anticipating:
            let t = elapsed * 2 * .pi / (blue ? 1.35 : 1.65)
            pose.lift = 0.026 * (1 - cos(t))
            pose.gazeX = 0.08 * sin(t)
            pose.gazeY = 0.15
        case .watching:
            let t = elapsed * 2 * .pi / 3.4
            pose.gazeX = 0.17 * sin(t)
            pose.gazeY = -0.18
            if !blue {
                pose.rotation = 7 * sin(t)
                pose.lift = 0.045 * (1 - cos(t))
            }
        }
        return pose
    }
}
