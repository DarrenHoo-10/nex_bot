import SwiftUI
import NexClientKit

// The floating glass workspace of `src/personal/glass.css`, shared by the Mac and iOS apps:
// translucent panels, card bubbles, the document card, the tool capsule and the journal rows.

// MARK: - Surfaces

enum GlassLift { case float, card, none }

/// A translucent panel: material, tint, a light edge and a soft shadow. Reduce Transparency swaps it for an opaque fill.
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
            .overlay { shape.strokeBorder(Theme.glassEdge, lineWidth: 1) }
            .shadow(color: Theme.shadowInk.opacity(lift == .none ? 0 : dark ? 0.4 : 0.13), radius: lift == .float ? 22 : 12, y: lift == .float ? 14 : 8)
            .shadow(color: Theme.shadowInk.opacity(lift == .none ? 0 : dark ? 0.25 : 0.06), radius: 3, y: 2)
    }
}

/// An opaque card with a subtle border and soft card shadow (message bubbles, document cards, journal tiles).
struct CardSurface<S: InsettableShape>: ViewModifier {
    let shape: S
    var fill: Color = Theme.card
    @Environment(\.colorScheme) private var scheme

    func body(content: Content) -> some View {
        content
            .background(shape.fill(fill))
            .overlay { shape.strokeBorder(Theme.border, lineWidth: 1) }
            .shadow(color: Theme.shadowInk.opacity(scheme == .dark ? 0.28 : 0.055), radius: 14, y: 6)
            .shadow(color: Theme.shadowInk.opacity(scheme == .dark ? 0.25 : 0.04), radius: 1.5, y: 1)
    }
}

extension View {
    func glass<S: InsettableShape>(_ shape: S, strong: Bool = false, lift: GlassLift = .float) -> some View {
        modifier(GlassSurface(shape: shape, strong: strong, lift: lift))
    }
    func cardSurface<S: InsettableShape>(_ shape: S, fill: Color = Theme.card) -> some View {
        modifier(CardSurface(shape: shape, fill: fill))
    }
}

/// Bubble outlines: 18pt corners, with the 6pt tail corner on the last message of a group (`theme.css`).
enum Bubble {
    static func assistant(tail: Bool) -> UnevenRoundedRectangle {
        UnevenRoundedRectangle(topLeadingRadius: 18, bottomLeadingRadius: tail ? 6 : 18, bottomTrailingRadius: 18, topTrailingRadius: 18, style: .continuous)
    }
    static let user = UnevenRoundedRectangle(topLeadingRadius: 18, bottomLeadingRadius: 18, bottomTrailingRadius: 6, topTrailingRadius: 18, style: .continuous)
}

/// A round glass icon button (header actions, toolbars). Active state uses soft brand fill + border like Web.
struct RoundGlassButton: View {
    let symbol: String
    let label: String
    var selected = false
    var badgeDot = false
    var size: CGFloat = 34
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol).font(.system(size: size * 0.42, weight: .medium))
                .foregroundStyle(selected ? Theme.brand : Theme.foreground)
                .frame(width: size, height: size)
                .background { Circle().fill(selected ? Theme.brandSoft : .clear) }
                .glass(Circle(), strong: selected, lift: .card)
                .overlay { if selected { Circle().strokeBorder(Theme.brand.opacity(0.45), lineWidth: 1) } }
                .overlay(alignment: .topTrailing) {
                    if badgeDot {
                        Circle()
                            .fill(Theme.brand)
                            .frame(width: 7.5, height: 7.5)
                            .overlay(Circle().stroke(Theme.card, lineWidth: 1.5))
                            .offset(x: -1, y: 1)
                    }
                }
                .contentShape(Circle())
        }
        .plainActionFeedback()
        .help(label).accessibilityLabel(label)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

// MARK: - Identity colour

extension AgentAppearance {
    /// The Agent's identity colour: its companion colour, else the NexBot bright blue.
    var accentHex: UInt32 {
        guard case .companion(_, let color) = self else { return Theme.defaultAccent }
        switch color {
        case "ink": return 0x414853
        case "blue": return 0x426DAC
        case "clay": return 0xB26351
        case "plum": return 0x7C608F
        default: return Theme.defaultAccent
        }
    }
    var accent: Color { Color(hex: accentHex) }
}

/// The unified NexBot Bright-Blue user bubble gradient (`--me-a` to `--me-b` in `src/personal/theme.css`).
func userBubbleGradient(accentHex: UInt32 = Theme.defaultAccent, dark: Bool) -> LinearGradient {
    let top: UInt32 = dark ? 0x4678F2 : 0x4B81F8
    let bottom: UInt32 = dark ? 0x2B59D4 : 0x2D60E5
    return LinearGradient(
        colors: [Color(hex: top), Color(hex: bottom)],
        startPoint: UnitPoint(x: 0.33, y: 0),
        endPoint: UnitPoint(x: 0.67, y: 1)
    )
}

/// `color-mix(in srgb, a weight, b)`.
func mixHex(_ a: UInt32, _ b: UInt32, _ weight: Double) -> UInt32 {
    func channel(_ shift: UInt32) -> UInt32 {
        let x = Double(a >> shift & 0xFF), y = Double(b >> shift & 0xFF)
        return UInt32((x * weight + y * (1 - weight)).rounded())
    }
    return channel(16) << 16 | channel(8) << 8 | channel(0)
}

/// Text colour of chat Markdown; white inside the user bubble.
private struct ChatInkKey: EnvironmentKey { static let defaultValue: Color = Theme.foreground }
private struct ChatOnAccentKey: EnvironmentKey { static let defaultValue = false }
extension EnvironmentValues {
    /// True inside the user bubble, where code spans and links sit on the identity colour.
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
    private let clamp: CGFloat = 230
    private var tall: Bool { measuredTall ?? initiallyTall }
    private var clamped: Bool { tall && !open }

    var body: some View {
        let shape = Bubble.assistant(tail: tail)
        VStack(alignment: .leading, spacing: 0) {
            if !outline.isEmpty {
                OutlineFlow(spacing: 6) {
                    ForEach(Array(outline.enumerated()), id: \.offset) { _, title in
                        Button { withAnimation(.easeOut(duration: 0.2)) { open = true } } label: {
                            Text(title).font(.system(size: 11.5)).lineLimit(1).foregroundStyle(Theme.muted)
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
                Button { withAnimation(.easeOut(duration: 0.2)) { open.toggle() } } label: {
                    HStack(spacing: 4) {
                        Text(open ? "收起" : "展开全文")
                        Image(systemName: "chevron.down").font(.system(size: 9, weight: .semibold)).rotationEffect(.degrees(open ? 180 : 0))
                    }
                    .font(.system(size: 12)).foregroundStyle(Theme.muted)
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
        .cardSurface(shape)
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
                        Image(systemName: symbol).font(.system(size: 10.5, weight: .semibold)).foregroundStyle(Theme.identityAccent)
                            .frame(width: 22, height: 22)
                            .background(Theme.card, in: Circle())
                            .overlay(Circle().strokeBorder(Theme.glassStrong, lineWidth: 2))
                    }
                }
                .accessibilityHidden(true)
            }
            (Text("\(summary.count) 项操作") + (summary.failed > 0 ? Text(" · \(summary.failed) 项失败").foregroundStyle(Theme.danger) : Text("")))
                .font(.system(size: 12)).foregroundStyle(Theme.muted)
            Image(systemName: "chevron.down").font(.system(size: 9, weight: .semibold)).foregroundStyle(Theme.muted)
                .rotationEffect(.degrees(expanded ? 180 : 0)).accessibilityHidden(true)
        }
        .padding(.leading, 6).padding(.trailing, 12).padding(.vertical, 5)
        .glass(Capsule(), lift: .none)
        .contentShape(Capsule())
        .accessibilityElement(children: .combine)
        .accessibilityLabel("执行记录 \(summary.count) 项操作" + (summary.failed > 0 ? "，\(summary.failed) 项失败" : ""))
    }
}

// MARK: - Inspector parts

/// Segmented rounded-rect tabs of the agent panel (`theme.css:865-880`).
struct PillTabs<T: Hashable>: View {
    let items: [T]
    let title: (T) -> String
    @Binding var selection: T

    var body: some View {
        let outer = RoundedRectangle(cornerRadius: 12, style: .continuous)
        let inner = RoundedRectangle(cornerRadius: 9, style: .continuous)
        HStack(spacing: 2) {
            ForEach(items, id: \.self) { item in
                let on = selection == item
                Button { withAnimation(.easeOut(duration: 0.15)) { selection = item } } label: {
                    Text(title(item)).font(.system(size: 12.5, weight: on ? .semibold : .medium))
                        .foregroundStyle(on ? Theme.brandInk : Theme.muted)
                        .frame(maxWidth: .infinity).padding(.vertical, 6)
                        .background {
                            if on {
                                inner.fill(Theme.card)
                                    .overlay(inner.strokeBorder(Theme.border, lineWidth: 0.8))
                                    .shadow(color: Theme.shadowInk.opacity(0.08), radius: 2.5, y: 1)
                            }
                        }
                        .contentShape(inner)
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(on ? .isSelected : [])
            }
        }
        .padding(3)
        .background(Theme.wash, in: outer)
    }
}

/// A large avatar with a soft NexBot bright-blue halo (`theme.css:859-864`).
struct HeroHalo<Content: View>: View {
    let accent: Color
    @ViewBuilder let content: () -> Content
    @State private var pulse = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        ZStack {
            Circle()
                .fill(RadialGradient(colors: [Theme.brand.opacity(0.22), .clear], center: .center, startRadius: 0, endRadius: 56))
                .frame(width: 124, height: 124).blur(radius: 6)
                .scaleEffect(pulse ? 1.05 : 0.96).opacity(pulse ? 1 : 0.78)
            content()
        }
        .frame(width: 132, height: 132)
        .onAppear {
            guard !reduceMotion else { pulse = true; return }
            withAnimation(.easeInOut(duration: 2.5).repeatForever(autoreverses: true)) { pulse = true }
        }
    }
}

/// Tone of a run status.
enum RunTone { case success, warn, live, pending }

/// Run-status presentation shared by both inspectors.
enum RunPresentation {
    static func symbol(_ status: String) -> String {
        switch status {
        case "succeeded": "checkmark"
        case "running": "arrow.triangle.2.circlepath"
        case "pending", "queued": "clock"
        default: "exclamationmark.circle"
        }
    }
    static func tone(_ status: String) -> RunTone {
        switch status {
        case "succeeded": .success
        case "running": .live
        case "pending", "queued": .pending
        default: .warn
        }
    }
}
