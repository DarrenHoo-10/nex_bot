import SwiftUI

/// Tone design-system radius tokens for iOS (`docs/plans/2026-12-16-tone-ui-redesign.md` §2).
enum IOSToneRadius {
    static let sm: CGFloat = 6
    static let md: CGFloat = 10
    static let lg: CGFloat = 16
    static let xl: CGFloat = 22
}

/// Tone motion curves and durations (§3). Always gate non-opacity motion through `accessibilityReduceMotion`.
enum IOSToneMotion {
    static let standard = Animation.timingCurve(0.23, 1, 0.32, 1, duration: 0.22)
    static let overlay = Animation.timingCurve(0.16, 1, 0.3, 1, duration: 0.30)
    static let tactile = Animation.timingCurve(0.22, 1.08, 0.36, 1, duration: 0.38)
    static let fade = Animation.easeOut(duration: 0.16)

    static func animation(_ curve: Animation = IOSToneMotion.standard, reduceMotion: Bool) -> Animation {
        reduceMotion ? fade : curve
    }
}

/// NexBot Tone bubble outlines using the 6 / 16 radius steps (tight corner on the top message edge).
enum IOSToneBubble {
    static let user = UnevenRoundedRectangle(
        topLeadingRadius: IOSToneRadius.lg,
        bottomLeadingRadius: IOSToneRadius.lg,
        bottomTrailingRadius: IOSToneRadius.lg,
        topTrailingRadius: IOSToneRadius.sm,
        style: .continuous
    )

    static func assistant(tail: Bool) -> UnevenRoundedRectangle {
        UnevenRoundedRectangle(
            topLeadingRadius: tail ? IOSToneRadius.sm : IOSToneRadius.lg,
            bottomLeadingRadius: IOSToneRadius.lg,
            bottomTrailingRadius: IOSToneRadius.lg,
            topTrailingRadius: IOSToneRadius.lg,
            style: .continuous
        )
    }
}

// MARK: - Surfaces

/// Opaque Tone card: 0.5pt hairline ring, subtle dark-mode top bevel, and layered soft shadow (no 1pt border).
struct IOSToneCardSurface<S: InsettableShape>: ViewModifier {
    let shape: S
    var fill: Color = Theme.card
    var stroke: Color = Theme.hairline
    @Environment(\.colorScheme) private var colorScheme

    func body(content: Content) -> some View {
        let dark = colorScheme == .dark
        content
            // shadow the card shape, not every text run inside it (offscreen passes made scrolling stutter)
            .background(
                shape.fill(fill)
                    .shadow(color: dark ? Color.black.opacity(0.45) : Theme.shadowInk.opacity(0.05), radius: dark ? 2 : 1.5, y: 1)
                    .shadow(color: dark ? Color.black.opacity(0.55) : Theme.shadowInk.opacity(0.10), radius: dark ? 16 : 14, y: dark ? 10 : 8)
            )
            .overlay {
                if dark {
                    shape
                        .strokeBorder(
                            LinearGradient(
                                colors: [Color.white.opacity(0.06), Color.clear],
                                startPoint: .top,
                                endPoint: .center
                            ),
                            lineWidth: 1
                        )
                        .allowsHitTesting(false)
                }
            }
            .overlay {
                shape
                    .strokeBorder(stroke, lineWidth: 0.5)
                    .allowsHitTesting(false)
            }
    }
}

/// Compact raised paper surface for active segmented thumbs, selected tabs, and small opaque chrome buttons.
struct IOSToneRaisedSurface<S: InsettableShape>: ViewModifier {
    let shape: S
    var fill: Color = Theme.card
    var stroke: Color = Theme.hairline
    @Environment(\.colorScheme) private var colorScheme

    func body(content: Content) -> some View {
        let dark = colorScheme == .dark
        content
            .background(shape.fill(fill))
            .overlay {
                shape
                    .strokeBorder(stroke, lineWidth: 0.5)
                    .allowsHitTesting(false)
            }
            .shadow(color: dark ? Color.black.opacity(0.45) : Theme.shadowInk.opacity(0.07), radius: dark ? 2 : 2, y: 1)
    }
}

/// Recessed opaque trough for search fields, form inputs, and segmented-control tracks.
struct IOSToneInsetSurface<S: InsettableShape>: ViewModifier {
    let shape: S
    var stroke: Color?
    @Environment(\.colorScheme) private var colorScheme

    func body(content: Content) -> some View {
        let dark = colorScheme == .dark
        content
            .background(shape.fill(Theme.inset))
            .overlay {
                if let stroke {
                    shape
                        .strokeBorder(stroke, lineWidth: 0.5)
                        .allowsHitTesting(false)
                } else {
                    shape
                        .strokeBorder(
                            LinearGradient(
                                colors: [
                                    dark ? Color.black.opacity(0.36) : Theme.shadowInk.opacity(0.10),
                                    dark ? Color.white.opacity(0.05) : Theme.shadowInk.opacity(0.03),
                                ],
                                startPoint: .top,
                                endPoint: .bottom
                            ),
                            lineWidth: 0.5
                        )
                        .allowsHitTesting(false)
                }
            }
    }
}

/// Translucent floating glass strictly reserved for overlays (menus, sheets, banners, floating pills).
/// Falls back to an opaque card surface when Reduce Transparency is enabled.
struct IOSToneFloatingSurface<S: InsettableShape>: ViewModifier {
    let shape: S
    var opacityLight: Double = 0.88
    var opacityDark: Double = 0.82
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorScheme) private var colorScheme

    func body(content: Content) -> some View {
        let dark = colorScheme == .dark
        content
            .background {
                if reduceTransparency {
                    shape.fill(Theme.card)
                } else {
                    ZStack {
                        shape.fill(.ultraThinMaterial)
                        shape.fill(Theme.card.opacity(dark ? opacityDark : opacityLight))
                    }
                }
            }
            .overlay {
                shape
                    .strokeBorder(Theme.hairline, lineWidth: 0.5)
                    .allowsHitTesting(false)
            }
            .shadow(color: dark ? Color.black.opacity(0.30) : Theme.shadowInk.opacity(0.06), radius: 2.5, y: 1.5)
            .shadow(color: dark ? Color.black.opacity(0.55) : Theme.shadowInk.opacity(0.16), radius: 18, y: 10)
    }
}

/// Opaque Tone composer shell with 0.5pt hairline ring, quiet focus ring, and dictation glow.
struct IOSToneComposerSurface: ViewModifier {
    let focused: Bool
    @ObservedObject var dictation: DictationController
    @Environment(\.colorScheme) private var colorScheme

    func body(content: Content) -> some View {
        let dark = colorScheme == .dark
        let shape = RoundedRectangle(cornerRadius: IOSToneRadius.xl, style: .continuous)
        content
            .background(shape.fill(Theme.card))
            .overlay {
                if dark {
                    shape
                        .strokeBorder(
                            LinearGradient(
                                colors: [Color.white.opacity(0.06), Color.clear],
                                startPoint: .top,
                                endPoint: .center
                            ),
                            lineWidth: 1
                        )
                        .allowsHitTesting(false)
                }
            }
            .overlay {
                shape
                    .strokeBorder(focused ? Theme.brand.opacity(0.65) : Theme.hairline, lineWidth: 0.5)
                    .allowsHitTesting(false)
            }
            .overlay {
                if focused {
                    shape
                        .stroke(Theme.brandSoft, lineWidth: 3)
                        .allowsHitTesting(false)
                }
            }
            .dictationComposerChrome(controller: dictation, accent: Theme.brand, cornerRadius: IOSToneRadius.xl)
            .shadow(color: dark ? Color.black.opacity(0.36) : Theme.shadowInk.opacity(0.04), radius: 2, y: 1)
            // docked, not floating: a short shadow like Web's composer
            .shadow(color: dark ? Color.black.opacity(0.40) : Theme.shadowInk.opacity(0.06), radius: 8, y: 3)
    }
}

// MARK: - Completion checkmark

/// Solid circular completion checkmark: ink in light mode, green in dark mode (`Theme.done` / `Theme.onDone`).
struct IOSToneDoneCheckmark: View {
    var size: CGFloat = 18

    var body: some View {
        ZStack {
            Circle().fill(Theme.done)
            Image(systemName: "checkmark")
                .font(.system(size: size * 0.52, weight: .semibold))
                .foregroundStyle(Theme.onDone)
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}

// MARK: - Segmented control

/// Recessed trough with a raised paper thumb that slides smoothly between options (fade-only under Reduce Motion).
struct IOSToneSegmentedControl<Item: Hashable & Identifiable>: View {
    let items: [Item]
    @Binding var selection: Item
    let label: (Item) -> String
    @Namespace private var thumbNamespace
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let outer = RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous)
        let inner = RoundedRectangle(cornerRadius: IOSToneRadius.sm, style: .continuous)
        HStack(spacing: 2) {
            ForEach(items) { item in
                let selected = selection == item
                Button {
                    withAnimation(IOSToneMotion.animation(IOSToneMotion.tactile, reduceMotion: reduceMotion)) {
                        selection = item
                    }
                } label: {
                    Text(label(item))
                        .font(Theme.font(13, weight: selected ? .semibold : .medium))
                        .foregroundStyle(selected ? Theme.foreground : Theme.muted)
                        .lineLimit(1)
                        .minimumScaleFactor(0.85)
                        .frame(maxWidth: .infinity)
                        .frame(height: 32)
                        .background {
                            if selected {
                                if reduceMotion {
                                    Color.clear.iosToneRaised(inner)
                                } else {
                                    Color.clear
                                        .iosToneRaised(inner)
                                        .matchedGeometryEffect(id: "thumb", in: thumbNamespace)
                                }
                            }
                        }
                        .contentShape(inner)
                }
                .chatPress(.row)
                .accessibilityAddTraits(selected ? .isSelected : [])
            }
        }
        .padding(3)
        .iosToneInset(outer)
        .chatFeedback(.selection, trigger: selection)
    }
}

// MARK: - Bottom sheets (confirmations & approvals)

/// Tone bottom sheet wrapper with drag indicator, 22pt corner radius, and `presentationDetents`.
struct IOSTonePromptSheet<Content: View>: View {
    let title: String
    var subtitle: String?
    var errorText: String?
    var detents: Set<PresentationDetent> = [.medium, .large]
    @ViewBuilder let content: () -> Content

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(title)
                    .font(Theme.font(15, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
                if let subtitle, !subtitle.isEmpty {
                    Text(subtitle)
                        .font(Theme.font(13))
                        .foregroundStyle(Theme.muted)
                        .lineLimit(1)
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 18)
            .padding(.top, 18)
            .padding(.bottom, 10)

            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    content()
                    if let errorText, !errorText.isEmpty {
                        Text(errorText)
                            .font(.footnote)
                            .foregroundStyle(Theme.danger)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .padding(.horizontal, 16)
                .padding(.bottom, 20)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .scrollBounceBehavior(.basedOnSize)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Theme.canvas)
        .presentationDetents(detents)
        .presentationDragIndicator(.visible)
        .presentationCornerRadius(IOSToneRadius.xl)
        .presentationBackground(Theme.canvas)
    }
}

/// Compact confirmation bottom sheet replacing center `.alert` and `.confirmationDialog` prompts on iOS.
/// No keyboard shortcut hints are shown on phone.
struct IOSToneConfirmSheet: View {
    let title: String
    var message: String?
    let confirmTitle: String
    var cancelTitle: String = "取消"
    var destructive: Bool = false
    var onCancel: (@MainActor () -> Void)? = nil
    let onConfirm: @MainActor () -> Void
    @Environment(\.dismiss) private var dismiss

    private var detents: Set<PresentationDetent> {
        let count = message?.count ?? 0
        if count > 120 { return [.medium, .large] }
        if count > 0 { return [.height(230), .medium] }
        return [.height(180)]
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(title)
                .font(Theme.font(17, weight: .semibold))
                .foregroundStyle(Theme.foreground)
                .fixedSize(horizontal: false, vertical: true)
            if let message, !message.isEmpty {
                ScrollView {
                    Text(message)
                        .font(.subheadline)
                        .foregroundStyle(Theme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .scrollBounceBehavior(.basedOnSize)
            }
            Spacer(minLength: 8)
            HStack(spacing: 10) {
                Spacer(minLength: 0)
                Button(cancelTitle) {
                    onCancel?()
                    dismiss()
                }
                .buttonStyle(PillButtonStyle())

                Button(confirmTitle) {
                    onConfirm()
                    dismiss()
                }
                .buttonStyle(PillButtonStyle(primary: !destructive, danger: destructive))
            }
        }
        .padding(.horizontal, 20)
        .padding(.top, 24)
        .padding(.bottom, 16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Theme.card)
        .foregroundStyle(Theme.foreground)
        .presentationDetents(detents)
        .presentationDragIndicator(.visible)
        .presentationCornerRadius(IOSToneRadius.xl)
        .presentationBackground(Theme.card)
    }
}

// MARK: - View helpers

extension View {
    func iosToneRaised<S: InsettableShape>(_ shape: S, fill: Color = Theme.card, stroke: Color = Theme.hairline) -> some View {
        modifier(IOSToneRaisedSurface(shape: shape, fill: fill, stroke: stroke))
    }

    func iosToneInset<S: InsettableShape>(_ shape: S, stroke: Color? = nil) -> some View {
        modifier(IOSToneInsetSurface(shape: shape, stroke: stroke))
    }

    func iosToneInset(radius: CGFloat = IOSToneRadius.md, stroke: Color? = nil) -> some View {
        modifier(IOSToneInsetSurface(shape: RoundedRectangle(cornerRadius: radius, style: .continuous), stroke: stroke))
    }

    func iosToneFloatingSurface<S: InsettableShape>(_ shape: S) -> some View {
        modifier(IOSToneFloatingSurface(shape: shape))
    }

    func iosToneFloatingSurface(radius: CGFloat = IOSToneRadius.lg) -> some View {
        modifier(IOSToneFloatingSurface(shape: RoundedRectangle(cornerRadius: radius, style: .continuous)))
    }

    func iosToneComposerSurface(focused: Bool, dictation: DictationController) -> some View {
        modifier(IOSToneComposerSurface(focused: focused, dictation: dictation))
    }

    func iosTonePress(_ kind: TonePressTarget = .button) -> some View {
        buttonStyle(TonePressStyle(kind))
    }

    func iosToneConfirmSheet(
        isPresented: Binding<Bool>,
        title: String,
        message: String? = nil,
        confirmTitle: String,
        cancelTitle: String = "取消",
        destructive: Bool = false,
        onCancel: (@MainActor () -> Void)? = nil,
        onConfirm: @escaping @MainActor () -> Void
    ) -> some View {
        sheet(isPresented: isPresented) {
            IOSToneConfirmSheet(
                title: title,
                message: message,
                confirmTitle: confirmTitle,
                cancelTitle: cancelTitle,
                destructive: destructive,
                onCancel: onCancel,
                onConfirm: onConfirm
            )
        }
    }

    func iosToneConfirmSheet<Item: Identifiable>(
        item: Binding<Item?>,
        title: @escaping @MainActor (Item) -> String,
        message: (@MainActor (Item) -> String?)? = nil,
        confirmTitle: @escaping @MainActor (Item) -> String,
        cancelTitle: String = "取消",
        destructive: Bool = false,
        onConfirm: @escaping @MainActor (Item) -> Void
    ) -> some View {
        sheet(item: item) { value in
            IOSToneConfirmSheet(
                title: title(value),
                message: message?(value),
                confirmTitle: confirmTitle(value),
                cancelTitle: cancelTitle,
                destructive: destructive,
                onConfirm: { onConfirm(value) }
            )
        }
    }
}

/// Keep the sheet legible even if the app appearance changes while it is open.
struct PhoneWorkspaceSheet: ViewModifier {
    @AppStorage(AppAppearance.storageKey) private var appearance = AppAppearance.system.rawValue

    func body(content: Content) -> some View {
        content
            .presentationDetents([.medium, .large])
            .presentationDragIndicator(.visible)
            .presentationCornerRadius(28)
            .presentationBackground(Theme.canvas)
            .preferredColorScheme(AppAppearance(rawValue: appearance)?.colorScheme)
    }
}

/// Keep a short list free of extra controls. Filtering stays in the sheet so it
/// doesn't invalidate the chat or rebuild the project directory on each key.
struct PhoneSwitcherList<Item: Identifiable, Row: View>: View {
    let items: [Item]
    let selected: Item.ID
    let prompt: String
    let matches: (Item, String) -> Bool
    @ViewBuilder let row: (Item) -> Row
    @State private var query = ""
    @FocusState private var searching: Bool

    var body: some View {
        let term = query.trimmingCharacters(in: .whitespacesAndNewlines)
        let results = term.isEmpty ? items : items.filter { matches($0, term) }
        if items.count > 6 || searching || !query.isEmpty {
            HStack(spacing: 8) {
                Image(systemName: "magnifyingglass").foregroundStyle(Theme.muted)
                    .accessibilityHidden(true)
                TextField(prompt, text: $query)
                    .focused($searching)
                    .textInputAutocapitalization(.never).autocorrectionDisabled()
                    .submitLabel(.search).onSubmit { searching = false }
                    .accessibilityLabel(Text(prompt))
                if !query.isEmpty {
                    Button { query = "" } label: {
                        Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.muted)
                            .frame(width: 44, height: 44).contentShape(Rectangle())
                    }
                    .chatPress(.icon).accessibilityLabel("清空搜索")
                }
            }
            .font(Theme.font(15)).padding(.leading, 14)
            .frame(minHeight: 44)
            .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 14))
        }
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(spacing: 4) {
                    if results.isEmpty {
                        Text("没有匹配结果").foregroundStyle(Theme.muted).padding(.top, 28)
                    }
                    ForEach(results) { item in
                        row(item).id(item.id)
                    }
                }
            }
            .scrollDismissesKeyboard(.interactively)
            .onAppear { proxy.scrollTo(selected, anchor: .center) }
            .onChange(of: term) { _, next in
                if next.isEmpty {
                    proxy.scrollTo(selected, anchor: .center)
                } else if let first = results.first {
                    proxy.scrollTo(first.id, anchor: .top)
                }
            }
        }
    }
}
