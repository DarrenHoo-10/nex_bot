import SwiftUI

/// Lucide glyphs that Web, Windows and Android draw where no SF Symbol looks the same.
/// SF `network` is a globe, while the collaboration button everywhere else is Lucide's node tree.
enum LucideGlyph {
    /// `network`: three boxes joined by a bus, the collaboration (协作) icon.
    case network
    case gitBranch
    /// `share-2`: three joined dots, the hand-off (交给助手) icon.
    case share
    /// Option A sidebar expand (`> ≡`): three uneven horizontal lines with a right-pointing chevron.
    case sidebarExpand
    /// Option A sidebar collapse (`< ≡`): three uneven horizontal lines with a left-pointing chevron.
    case sidebarCollapse
}

struct LucideIcon: View {
    let glyph: LucideGlyph
    var size: CGFloat = 17
    /// Lucide's 2px stroke on a 24px grid.
    var lineWidth: CGFloat? = nil

    var body: some View {
        LucideShape(glyph: glyph)
            .stroke(style: StrokeStyle(lineWidth: lineWidth ?? max(1.2, size / 12), lineCap: .round, lineJoin: .round))
            .frame(width: size, height: size)
            .accessibilityHidden(true)
    }
}

private struct LucideShape: Shape {
    let glyph: LucideGlyph

    func path(in rect: CGRect) -> Path {
        let unit = min(rect.width, rect.height) / 24
        let originX = rect.midX - 12 * unit
        let originY = rect.midY - 12 * unit
        func point(_ x: CGFloat, _ y: CGFloat) -> CGPoint { CGPoint(x: originX + x * unit, y: originY + y * unit) }
        var path = Path()
        switch glyph {
        case .network:
            let boxes: [(CGFloat, CGFloat)] = [(16, 16), (2, 16), (9, 2)]
            for (x, y) in boxes {
                path.addRoundedRect(in: CGRect(origin: point(x, y), size: CGSize(width: 6 * unit, height: 6 * unit)),
                                    cornerSize: CGSize(width: unit, height: unit))
            }
            path.move(to: point(5, 16))
            path.addLine(to: point(5, 13))
            path.addQuadCurve(to: point(6, 12), control: point(5, 12))
            path.addLine(to: point(18, 12))
            path.addQuadCurve(to: point(19, 13), control: point(19, 12))
            path.addLine(to: point(19, 16))
            path.move(to: point(12, 12))
            path.addLine(to: point(12, 8))
        case .gitBranch:
            path.move(to: point(6, 3))
            path.addLine(to: point(6, 15))
            path.move(to: point(18, 9))
            path.addCurve(to: point(9, 18), control1: point(18, 14), control2: point(14, 18))
            for (x, y) in [(CGFloat(6), CGFloat(18)), (18, 6)] {
                path.addEllipse(in: CGRect(origin: point(x - 3, y - 3), size: CGSize(width: 6 * unit, height: 6 * unit)))
            }
        case .share:
            let dots: [(CGFloat, CGFloat)] = [(18, 5), (6, 12), (18, 19)]
            for (x, y) in dots {
                path.addEllipse(in: CGRect(origin: point(x - 3, y - 3), size: CGSize(width: 6 * unit, height: 6 * unit)))
            }
            path.move(to: point(8.59, 13.51))
            path.addLine(to: point(15.42, 17.49))
            path.move(to: point(15.41, 6.51))
            path.addLine(to: point(8.59, 10.49))
        case .sidebarExpand:
            path.move(to: point(9.5, 6.5))
            path.addLine(to: point(20.5, 6.5))
            path.move(to: point(11.5, 12))
            path.addLine(to: point(20.5, 12))
            path.move(to: point(9.5, 17.5))
            path.addLine(to: point(20.5, 17.5))
            path.move(to: point(3.5, 8.5))
            path.addLine(to: point(7, 12))
            path.addLine(to: point(3.5, 15.5))
        case .sidebarCollapse:
            path.move(to: point(9.5, 6.5))
            path.addLine(to: point(20.5, 6.5))
            path.move(to: point(11.5, 12))
            path.addLine(to: point(20.5, 12))
            path.move(to: point(9.5, 17.5))
            path.addLine(to: point(20.5, 17.5))
            path.move(to: point(7, 8.5))
            path.addLine(to: point(3.5, 12))
            path.addLine(to: point(7, 15.5))
        }
        return path
    }
}
