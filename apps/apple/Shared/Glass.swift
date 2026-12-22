import SwiftUI
import NexClientKit
#if os(macOS)
import AppKit
#endif

// Tone surfaces, hierarchy, press feedback, bubbles and shared inspector controls
// (`docs/plans/2026-12-16-tone-ui-redesign.md` §2–§3, `src/personal/tone.css`, `motion.css`).

// MARK: - Radius & Motion

enum ToneRadius {
    static let sm: CGFloat = 6
    static let md: CGFloat = 10
    static let lg: CGFloat = 16
    static let xl: CGFloat = 22
}

enum ToneAnimation {
    static func press(_ pressed: Bool, reduceMotion: Bool) -> Animation {
        #if os(iOS)
        if reduceMotion { return .easeOut(duration: 0.16) }
        return pressed ? .easeOut(duration: 0.09) : .spring(response: 0.22, dampingFraction: 0.76)
        #else
        if reduceMotion { return .linear(duration: 0.10) }
        return pressed
            ? .timingCurve(0.23, 1, 0.32, 1, duration: 0.09)
            : .timingCurve(0.22, 1.04, 0.36, 1, duration: 0.20)
        #endif
    }

    static func standard(reduceMotion: Bool) -> Animation {
        reduceMotion ? .linear(duration: 0.12) : .timingCurve(0.23, 1, 0.32, 1, duration: 0.20)
    }

    static func sheet(reduceMotion: Bool) -> Animation {
        reduceMotion ? .linear(duration: 0.14) : .timingCurve(0.16, 1, 0.3, 1, duration: 0.30)
    }

    static func tactile(reduceMotion: Bool) -> Animation {
        reduceMotion ? .linear(duration: 0.12) : .timingCurve(0.22, 1.08, 0.36, 1, duration: 0.38)
    }

    /// Gliding list highlight between rows (`motion.css` `.hover-lens`, `composer.css` `[data-glide]`).
    static func glide(reduceMotion: Bool) -> Animation? {
        reduceMotion ? nil : .timingCurve(0.23, 1, 0.32, 1, duration: 0.22)
    }

    static func glideFade(visible: Bool, reduceMotion: Bool) -> Animation {
        reduceMotion ? .linear(duration: 0.10) : .timingCurve(0.23, 1, 0.32, 1, duration: visible ? 0.14 : 0.16)
    }
}

enum TonePressTarget {
    case button
    case row
    case icon

    var scale: CGFloat {
        switch self {
        case .button: 0.96
        case .row: 0.985
        case .icon: 0.94
        }
    }
}

enum ChatFeedback {
    case send, selection, confirmation

    #if os(iOS)
    var sensory: SensoryFeedback {
        switch self {
        case .send: .impact(weight: .light)
        case .selection: .selection
        case .confirmation: .impact(weight: .medium)
        }
    }
    #endif
}

extension View {
    /// Apply outside painted backgrounds, inside the button's label.
    @ViewBuilder func chatHitTarget() -> some View {
        #if os(iOS)
        frame(minWidth: 44, minHeight: 44).contentShape(Rectangle())
        #else
        self
        #endif
    }

    func chatPress(_ target: TonePressTarget = .button) -> some View {
        #if os(iOS)
        buttonStyle(TonePressStyle(target, expandTarget: true))
        #else
        buttonStyle(.plain)
        #endif
    }

    func chatFeedback<Value: Equatable>(
        _ feedback: ChatFeedback, trigger: Value,
        when: @escaping (Value, Value) -> Bool = { _, _ in true }
    ) -> some View {
        #if os(iOS)
        sensoryFeedback(feedback.sensory, trigger: trigger, condition: when)
        #else
        self
        #endif
    }
}

struct TonePressStyle: ButtonStyle {
    let target: TonePressTarget
    let expandTarget: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.isEnabled) private var isEnabled

    init(_ target: TonePressTarget = .button, expandTarget: Bool = false) {
        self.target = target
        self.expandTarget = expandTarget
    }

    func makeBody(configuration: Configuration) -> some View {
        let pressed = configuration.isPressed && isEnabled
        Group {
            if expandTarget { configuration.label.chatHitTarget() } else { configuration.label }
        }
        .scaleEffect(!reduceMotion && pressed ? target.scale : 1)
        #if os(iOS)
        .opacity(reduceMotion && pressed ? 0.72 : 1)
        #else
        .opacity(reduceMotion && pressed ? 0.82 : 1)
        #endif
        .animation(ToneAnimation.press(pressed, reduceMotion: reduceMotion), value: pressed)
    }
}

// MARK: - Surfaces

enum GlassLift { case float, card, none }

/// A translucent floating overlay (menus, popovers, toasts). Sidebars and content panes stay opaque.
/// Reduce Transparency swaps the material for an opaque card fill.
struct GlassSurface<S: InsettableShape>: ViewModifier {
    let shape: S
    var strong = false
    var lift: GlassLift = .float
    @Environment(\.accessibilityReduceTransparency) private var reduce
    @Environment(\.colorScheme) private var scheme

    func body(content: Content) -> some View {
        let dark = scheme == .dark
        content
            .background {
                if reduce {
                    shape.fill(strong ? Theme.card : Theme.sidebar)
                } else {
                    shape.fill(.ultraThinMaterial)
                    shape.fill(strong ? Theme.glassStrong : Theme.glass)
                }
            }
            .overlay {
                shape.strokeBorder(Theme.hairline, lineWidth: 0.5)
                    .allowsHitTesting(false)
            }
            .shadow(color: Theme.shadowInk.opacity(lift == .none ? 0 : dark ? 0.52 : 0.14), radius: lift == .float ? 20 : 12, y: lift == .float ? 12 : 6)
            .shadow(color: Theme.shadowInk.opacity(lift == .none ? 0 : dark ? 0.30 : 0.06), radius: 2.5, y: 1.5)
    }
}

/// An opaque paper card with a 0.5pt hairline ring and layered soft shadow (no stacked 1pt border).
struct CardSurface<S: InsettableShape>: ViewModifier {
    let shape: S
    var fill: Color = Theme.card
    @Environment(\.colorScheme) private var scheme

    func body(content: Content) -> some View {
        let dark = scheme == .dark
        content
            .background {
                // The shadow belongs to the opaque card shape. Shadowing the whole content rendered every text run
                // offscreen on each frame, which made long chats stutter while scrolling.
                Group {
                    if dark {
                        shape.fill(fill.shadow(.inner(color: Color.white.opacity(0.05), radius: 0, y: 1)))
                    } else {
                        shape.fill(fill)
                    }
                }
                .shadow(color: Theme.shadowInk.opacity(dark ? 0.42 : 0.08), radius: 14, y: 6)
                .shadow(color: Theme.shadowInk.opacity(dark ? 0.30 : 0.04), radius: 1.5, y: 1)
            }
            .overlay {
                shape.strokeBorder(Theme.hairline, lineWidth: 0.5)
                    .allowsHitTesting(false)
            }
    }
}

/// A raised control or selected sidebar row: 0.5pt hairline ring plus a crisp short shadow.
struct RaisedSurface<S: InsettableShape>: ViewModifier {
    let shape: S
    var fill: Color = Theme.thumb
    @Environment(\.colorScheme) private var scheme

    func body(content: Content) -> some View {
        let dark = scheme == .dark
        content
            .background {
                if dark {
                    shape.fill(fill.shadow(.inner(color: Color.white.opacity(0.05), radius: 0, y: 1)))
                } else {
                    shape.fill(fill)
                }
            }
            .overlay {
                shape.strokeBorder(Theme.hairline, lineWidth: 0.5)
                    .allowsHitTesting(false)
            }
            .shadow(color: Theme.shadowInk.opacity(dark ? 0.46 : 0.06), radius: 3, y: 1.5)
            .shadow(color: Theme.shadowInk.opacity(dark ? 0.28 : 0.05), radius: 1, y: 0.5)
    }
}

/// A recessed trough for segmented controls and search fields (`--trough` + `--recessed`).
struct RecessedSurface<S: InsettableShape>: ViewModifier {
    let shape: S
    var fill: Color = Theme.trough
    @Environment(\.colorScheme) private var scheme

    func body(content: Content) -> some View {
        let dark = scheme == .dark
        content
            .background(
                shape.fill(fill.shadow(.inner(color: Color.black.opacity(dark ? 0.35 : 0.08), radius: 1, y: 1)))
            )
            .overlay {
                shape.strokeBorder(dark ? Color.white.opacity(0.06) : Color(hex: 0x1A1A17).opacity(0.06), lineWidth: 0.5)
                    .allowsHitTesting(false)
            }
    }
}

extension View {
    func glass<S: InsettableShape>(_ shape: S, strong: Bool = false, lift: GlassLift = .float) -> some View {
        modifier(GlassSurface(shape: shape, strong: strong, lift: lift))
    }
    func cardSurface<S: InsettableShape>(_ shape: S, fill: Color = Theme.card) -> some View {
        modifier(CardSurface(shape: shape, fill: fill))
    }
    func raisedSurface<S: InsettableShape>(_ shape: S, fill: Color = Theme.thumb) -> some View {
        modifier(RaisedSurface(shape: shape, fill: fill))
    }
    func recessedSurface<S: InsettableShape>(_ shape: S, fill: Color = Theme.trough) -> some View {
        modifier(RecessedSurface(shape: shape, fill: fill))
    }
}

/// Recessed segmented control with a raised paper thumb that slides across (`motion.css` `.seg`).
struct ToneSegmentedControl<Option: Hashable, Label: View>: View {
    let options: [Option]
    let selection: Option
    var vertical = false
    var expandItems = false
    let onSelect: (Option) -> Void
    @ViewBuilder let label: (Option, Bool) -> Label
    @Namespace private var thumbNamespace
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let layout = vertical
            ? AnyLayout(VStackLayout(spacing: 2))
            : AnyLayout(HStackLayout(spacing: 2))
        layout {
            ForEach(options, id: \.self) { option in
                let active = option == selection
                Button {
                    if option == selection {
                        onSelect(option)
                        return
                    }
                    withAnimation(ToneAnimation.tactile(reduceMotion: reduceMotion)) {
                        onSelect(option)
                    }
                } label: {
                    label(option, active)
                        .frame(maxWidth: expandItems && !vertical ? .infinity : nil)
                        .background {
                            if active {
                                if reduceMotion {
                                    Capsule()
                                        .fill(Color.clear)
                                        .raisedSurface(Capsule())
                                        .transition(.opacity)
                                } else {
                                    Capsule()
                                        .fill(Color.clear)
                                        .raisedSurface(Capsule())
                                        .matchedGeometryEffect(id: "tone-seg-thumb", in: thumbNamespace)
                                }
                            }
                        }
                        .contentShape(Capsule())
                }
                .buttonStyle(TonePressStyle(.button, expandTarget: true))
                .accessibilityAddTraits(active ? .isSelected : [])
            }
        }
        .id(vertical)
        .chatFeedback(.selection, trigger: selection)
        .padding(3)
        .recessedSurface(Capsule())
    }
}

/// Bubble outlines matching `src/personal/tone.css` (20pt outer corners, 7pt top corner on the sender's side).
enum Bubble {
    static func assistant(tail: Bool) -> UnevenRoundedRectangle {
        UnevenRoundedRectangle(topLeadingRadius: 7, bottomLeadingRadius: 20, bottomTrailingRadius: 20, topTrailingRadius: 20, style: .continuous)
    }
    static let user = UnevenRoundedRectangle(topLeadingRadius: 20, bottomLeadingRadius: 20, bottomTrailingRadius: 20, topTrailingRadius: 7, style: .continuous)
}

/// Flat icon button for header actions and toolbars (`tone.css:132-137`).
struct RoundGlassButton: View {
    let symbol: String
    let label: String
    var selected = false
    var badgeDot = false
    var size: CGFloat = 34
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol).font(.system(size: size * 0.42, weight: .medium))
                .foregroundStyle(selected || hovering ? Theme.foreground : Theme.muted)
                .frame(width: size, height: size)
                .background {
                    Circle().fill(selected || hovering ? Theme.wash : .clear)
                }
                .overlay(alignment: .topTrailing) {
                    if badgeDot {
                        Circle()
                            .fill(Theme.brand)
                            .frame(width: 7.5, height: 7.5)
                            .overlay(Circle().stroke(Theme.card, lineWidth: 1.5))
                            .offset(x: -2, y: 2)
                    }
                }
                .contentShape(Circle())
        }
        .buttonStyle(TonePressStyle(.icon))
        #if os(macOS)
        .onHover { hovering = $0 }
        #endif
        .help(label).accessibilityLabel(label)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

// MARK: - Identity colour

extension AgentAppearance {
    var accentHex: UInt32 {
        guard case .plush(let avatar) = self else { return Theme.defaultAccent }
        switch avatar {
        case .blue: return Theme.defaultAccent
        case .green: return 0x12825F
        case .apricot: return 0xAF5A0B
        case .iris: return 0x7846C0
        case .petal: return 0xBF405D
        case .slate: return 0x465C7F
        }
    }
    var accent: Color { Color(hex: accentHex) }
}

/// Flat ink user bubble fill retained under the legacy `LinearGradient` signature for iOS compatibility.
func userBubbleGradient(accentHex: UInt32 = Theme.defaultAccent, dark: Bool) -> LinearGradient {
    let color = Color(hex: dark ? 0xE9E8E3 : 0x1A1A17)
    return LinearGradient(colors: [color, color], startPoint: .top, endPoint: .bottom)
}

/// `color-mix(in srgb, a weight, b)`.
func mixHex(_ a: UInt32, _ b: UInt32, _ weight: Double) -> UInt32 {
    func channel(_ shift: UInt32) -> UInt32 {
        let x = Double(a >> shift & 0xFF), y = Double(b >> shift & 0xFF)
        return UInt32((x * weight + y * (1 - weight)).rounded())
    }
    return channel(16) << 16 | channel(8) << 8 | channel(0)
}

/// Text colour of chat Markdown; `Theme.onUserBubble` inside the user bubble.
private struct ChatInkKey: EnvironmentKey { static let defaultValue: Color = Theme.foreground }
private struct ChatOnAccentKey: EnvironmentKey { static let defaultValue = false }
extension EnvironmentValues {
    /// True inside the user bubble, where code spans and links sit on the ink bubble.
    var chatOnAccent: Bool {
        get { self[ChatOnAccentKey.self] }
        set { self[ChatOnAccentKey.self] = newValue }
    }
    var chatInk: Color {
        get { self[ChatInkKey.self] }
        set { self[ChatInkKey.self] = newValue }
    }
}

// MARK: - Document card

private struct DocumentHeightKey: PreferenceKey {
    static let defaultValue: CGFloat = 0
    static func reduce(value: inout CGFloat, nextValue: () -> CGFloat) { value = max(value, nextValue()) }
}

/// A long reply: outline chips from its own headings, a body clamped to about 230pt that fades out, and 展开全文 / 收起.
/// Starts clamped on the first frame so long replies never flash at full 2000pt height before collapsing.
struct DocumentCard<Content: View>: View {
    let outline: [String]
    var tail = true
    var initiallyTall = true
    @ViewBuilder let content: () -> Content
    @State private var open = false
    @State private var measuredTall: Bool?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    private let clamp: CGFloat = 230
    private var tall: Bool { measuredTall ?? initiallyTall }
    private var clamped: Bool { tall && !open }

    var body: some View {
        let shape = Bubble.assistant(tail: tail)
        VStack(alignment: .leading, spacing: 0) {
            if !outline.isEmpty {
                OutlineFlow(spacing: 6) {
                    ForEach(Array(outline.enumerated()), id: \.offset) { _, title in
                        Button { withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) { open = true } } label: {
                            Text(title).font(Theme.font(12)).lineLimit(1).foregroundStyle(Theme.muted)
                                .padding(.horizontal, 10).padding(.vertical, 3)
                                .background(Theme.wash, in: Capsule()).contentShape(Capsule())
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, 16).padding(.top, 12)
                .accessibilityLabel("大纲")
            }
            content()
                .fixedSize(horizontal: false, vertical: true)
                .background(GeometryReader { Color.clear.preference(key: DocumentHeightKey.self, value: $0.size.height) })
                .frame(maxWidth: .infinity, alignment: .topLeading)
                .frame(maxHeight: clamped ? clamp : nil, alignment: .top)
                .contentShape(Rectangle()) // Clipping alone leaves the hidden text view hit-testable.
                .clipped()
                .mask {
                    if clamped {
                        LinearGradient(stops: [.init(color: .black, location: 0), .init(color: .black, location: 0.62), .init(color: .clear, location: 1)], startPoint: .top, endPoint: .bottom)
                    } else {
                        Color.black
                    }
                }
                .padding(.horizontal, 18).padding(.top, 10).padding(.bottom, tall ? 4 : 14)
            if tall {
                Button { withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) { open.toggle() } } label: {
                    HStack(spacing: 4) {
                        Text(open ? "收起" : "展开全文")
                        Image(systemName: "chevron.down").font(.system(size: 9, weight: .semibold)).rotationEffect(.degrees(open ? 180 : 0))
                    }
                    .font(Theme.font(12)).foregroundStyle(Theme.muted)
                    .padding(.horizontal, 6).padding(.vertical, 4).contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .padding(.leading, 12).padding(.bottom, 10)
                .accessibilityLabel(open ? "收起" : "展开全文")
            }
        }
        .onPreferenceChange(DocumentHeightKey.self) { height in
            guard height > 0 else { return }
            let next = height > clamp + 8
            if measuredTall != next { measuredTall = next }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.assistantBubble, in: shape)
        .clipShape(shape)
    }
}

/// Chips that wrap onto further rows.
struct OutlineFlow: Layout {
    var spacing: CGFloat = 6
    var trailing = false

    private struct Row {
        var tiles: [(index: Int, size: CGSize)] = []
        var width: CGFloat = 0
        var height: CGFloat = 0
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let rows = rows(for: proposal.width ?? .infinity, subviews: subviews)
        let height = rows.reduce(CGFloat.zero) { $0 + $1.height } + CGFloat(max(0, rows.count - 1)) * spacing
        return CGSize(width: proposal.width ?? rows.map(\.width).max() ?? 0, height: height)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var y = bounds.minY
        for row in rows(for: bounds.width, subviews: subviews) {
            var x = trailing ? bounds.maxX - row.width : bounds.minX
            for tile in row.tiles {
                subviews[tile.index].place(at: CGPoint(x: x, y: y), proposal: ProposedViewSize(tile.size))
                x += tile.size.width + spacing
            }
            y += row.height + spacing
        }
    }

    private func rows(for width: CGFloat, subviews: Subviews) -> [Row] {
        var rows: [Row] = []
        var row = Row()
        for index in subviews.indices {
            let size = subviews[index].sizeThatFits(ProposedViewSize(width: width, height: nil))
            let tile = CGSize(width: min(size.width, width), height: size.height)
            if !row.tiles.isEmpty && row.width + spacing + tile.width > width {
                rows.append(row)
                row = Row()
            }
            if !row.tiles.isEmpty { row.width += spacing }
            row.tiles.append((index, tile))
            row.width += tile.width
            row.height = max(row.height, tile.height)
        }
        if !row.tiles.isEmpty { rows.append(row) }
        return rows
    }
}

/// Caps a single child's width without stretching a narrower child to fill `maxWidth`.
struct MaxWidthCap: Layout {
    let maxWidth: CGFloat

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        guard let child = subviews.first else { return .zero }
        let capped = proposal.width.map { min($0, maxWidth) } ?? maxWidth
        return child.sizeThatFits(ProposedViewSize(width: capped, height: proposal.height))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        guard let child = subviews.first else { return }
        child.place(at: bounds.origin, proposal: ProposedViewSize(bounds.size))
    }
}

/// Vertical popover list container that hugs its content up to `maxHeight` and scrolls only when taller.
/// Avoids fixed-height `ScrollView` fallbacks inside `ViewThatFits`, which inflate macOS `NSPopover`
/// min-size probing to `maxHeight` and leave blank space around short lists.
struct PopoverAdaptiveScroll<Content: View>: View {
    let maxHeight: CGFloat
    let content: Content

    init(maxHeight: CGFloat, @ViewBuilder content: () -> Content) {
        self.maxHeight = maxHeight
        self.content = content()
    }

    var body: some View {
        PopoverVerticalCapLayout(maxHeight: maxHeight) {
            ViewThatFits(in: .vertical) {
                content.fixedSize(horizontal: false, vertical: true)
                ScrollView { content }
                    .scrollBounceBehavior(.basedOnSize)
            }
        }
    }
}

private struct PopoverVerticalCapLayout: Layout {
    let maxHeight: CGFloat

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        guard let child = subviews.first else { return .zero }
        let limit = proposal.height.map { min($0, maxHeight) } ?? maxHeight
        let size = child.sizeThatFits(ProposedViewSize(width: proposal.width, height: limit))
        return CGSize(width: size.width, height: min(size.height, limit))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        guard let child = subviews.first else { return }
        child.place(at: bounds.origin, anchor: .topLeading, proposal: ProposedViewSize(bounds.size))
    }
}

// MARK: - Tool capsule

struct ToolCodeBlock: View {
    let text: String
    var maxHeight: CGFloat = 220

    var body: some View {
        ViewThatFits(in: .vertical) {
            code
            ScrollView(.vertical) { code }
        }
        .frame(maxWidth: .infinity, maxHeight: maxHeight, alignment: .topLeading)
    }

    private var code: some View {
        Text(verbatim: text)
            .font(.system(size: 11, design: .monospaced))
            .textSelection(.enabled)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(8)
    }
}

/// The collapsed tool activity: up to three kind icons, `N 项操作` and, in red, ` · M 项失败`.
struct ToolCapsuleLabel: View {
    let summary: ToolActivity.Summary
    let expanded: Bool

    var body: some View {
        HStack(spacing: 8) {
            if !summary.symbols.isEmpty {
                HStack(spacing: -5) {
                    ForEach(summary.symbols, id: \.self) { symbol in
                        Image(systemName: symbol).font(.system(size: 10.5, weight: .semibold)).foregroundStyle(Theme.muted)
                            .frame(width: 22, height: 22)
                            .background(Theme.secondary, in: Circle())
                            .overlay(Circle().strokeBorder(Theme.card, lineWidth: 2))
                    }
                }
                .accessibilityHidden(true)
            }
            (Text("\(summary.count) 项操作") + (summary.failed > 0 ? Text(" · \(summary.failed) 项失败").foregroundStyle(Theme.danger) : Text("")))
                .font(Theme.font(12)).foregroundStyle(Theme.muted)
            Image(systemName: "chevron.down").font(.system(size: 9, weight: .semibold)).foregroundStyle(Theme.muted)
                .rotationEffect(.degrees(expanded ? 180 : 0)).accessibilityHidden(true)
        }
        .padding(.leading, 6).padding(.trailing, 12).padding(.vertical, 5)
        .raisedSurface(Capsule(), fill: Theme.card)
        .contentShape(Capsule())
        .accessibilityElement(children: .combine)
        .accessibilityLabel("执行记录 \(summary.count) 项操作" + (summary.failed > 0 ? "，\(summary.failed) 项失败" : ""))
    }
}

// MARK: - Inspector parts

/// Recessed pill segmented tabs of the agent panel (`tone.css:313-327`).
struct PillTabs<T: Hashable>: View {
    let items: [T]
    let title: (T) -> String
    @Binding var selection: T

    var body: some View {
        ToneSegmentedControl(options: items, selection: selection, expandItems: true) { item in
            selection = item
        } label: { item, on in
            Text(title(item))
                .font(Theme.font(12.5, weight: on ? .semibold : .medium))
                .foregroundStyle(on ? Theme.foreground : Theme.muted)
                .padding(.vertical, 6)
        }
    }
}

/// A large avatar with a subtle neutral halo.
struct HeroHalo<Content: View>: View {
    let accent: Color
    @ViewBuilder let content: () -> Content
    @State private var pulse = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        ZStack {
            Circle()
                .fill(RadialGradient(colors: [Theme.foreground.opacity(0.07), .clear], center: .center, startRadius: 0, endRadius: 56))
                .frame(width: 124, height: 124).blur(radius: 6)
                .scaleEffect(reduceMotion ? 1 : (pulse ? 1.05 : 0.96)).opacity(pulse ? 1 : 0.78)
            content()
        }
        .frame(width: 132, height: 132)
        .onAppear {
            guard !reduceMotion else { pulse = true; return }
            withAnimation(.easeInOut(duration: 2.5).repeatForever(autoreverses: true)) { pulse = true }
        }
    }
}

#if os(macOS)
/// Local keyDown monitor for Esc (53) and Return/Enter (36, 76) on macOS approval and request cards.
///
/// A key decides a request, so the monitor only acts when nothing else can want it: the key goes to the card's own
/// window (set by `ToneRequestKeyWindow`), that window is key with no sheet on it, keyboard focus is not in any text
/// input or control (an empty composer, the terminal, a web view or a search field all keep Return and Esc), and the
/// card is the only one listening in that window. Otherwise the key passes through untouched.
@MainActor
final class ToneRequestKeyMonitor {
    private var token: Any?
    /// The window the card is in; only keys sent to it count.
    weak var window: NSWindow?
    private static var live: [WeakMonitor] = []
    private struct WeakMonitor { weak var monitor: ToneRequestKeyMonitor? }

    func install(_ handler: @escaping @MainActor (_ keyCode: UInt16) -> Bool) {
        remove()
        Self.live.append(WeakMonitor(monitor: self))
        token = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            let code = event.keyCode
            guard code == 53 || code == 36 || code == 76 else { return event }
            let flags = event.modifierFlags.intersection([.shift, .control, .option, .command])
            guard flags.isEmpty else { return event }
            let handled = MainActor.assumeIsolated { () -> Bool in
                guard let self, let window = event.window, window === self.window,
                      window.isKeyWindow, window.attachedSheet == nil else { return false }
                if let responder = window.firstResponder,
                   responder is NSText || responder is NSTextInputClient || responder is NSControl {
                    return false
                }
                let listening = Self.live.filter { $0.monitor?.token != nil && $0.monitor?.window === window }
                guard listening.count == 1 else { return false }
                return handler(code)
            }
            return handled ? nil : event
        }
    }

    func remove() {
        if let token { NSEvent.removeMonitor(token) }
        token = nil
        Self.live.removeAll { $0.monitor == nil || $0.monitor === self }
    }
}

/// Tells a `ToneRequestKeyMonitor` which window its card is in. Put it in the card's background.
struct ToneRequestKeyWindow: NSViewRepresentable {
    let monitor: ToneRequestKeyMonitor

    func makeNSView(context: Context) -> Reader {
        let view = Reader()
        view.monitor = monitor
        return view
    }

    func updateNSView(_ nsView: Reader, context: Context) {
        nsView.monitor = monitor
        monitor.window = nsView.window
    }

    final class Reader: NSView {
        weak var monitor: ToneRequestKeyMonitor?
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            monitor?.window = window
        }
    }
}
#endif

/// Tone of a run status.
enum RunTone { case success, warn, live, pending }

/// Run-status presentation shared by both inspectors.
enum RunPresentation {
    static func symbol(_ status: String) -> String {
        switch status {
        case "succeeded": "checkmark"
        case "running": "arrow.triangle.2.circlepath"
        case "retrying": "clock.arrow.2.circlepath"
        case "pending", "queued": "clock"
        default: "exclamationmark.circle"
        }
    }
    static func tone(_ status: String) -> RunTone {
        switch status {
        case "succeeded": .success
        case "running": .live
        case "pending", "queued", "retrying": .pending
        default: .warn
        }
    }
}
