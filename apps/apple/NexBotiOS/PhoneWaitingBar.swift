import SwiftUI
import NexClientKit

struct PhoneWaitingBar<Avatar: View>: View {
    let name: String
    let line: String
    let count: Int
    @ViewBuilder var avatar: () -> Avatar
    let open: () -> Void
    @ScaledMetric private var scale: CGFloat = 1

    var body: some View {
        Button(action: open) {
            HStack(spacing: 11) {
                avatar().frame(width: 38, height: 38)
                VStack(alignment: .leading, spacing: 0) {
                    Text(verbatim: name).font(Theme.font(12 * scale)).foregroundStyle(Theme.muted)
                        .frame(minHeight: 16)
                    Text(verbatim: line).font(Theme.font(14 * scale, weight: .medium)).foregroundStyle(Theme.ink)
                        .frame(minHeight: 20)
                }
                .lineLimit(1)
                .frame(maxWidth: .infinity, alignment: .leading)
                if count > 1 {
                    Text("\(count) 件").font(Theme.font(13 * min(scale, 1.45), weight: .semibold))
                        .foregroundStyle(Theme.approval)
                        .padding(.horizontal, 8).frame(minHeight: 24)
                        .background(Theme.memoryAmber, in: Capsule()).fixedSize()
                }
            }
            .padding(.vertical, 10).padding(.leading, 12).padding(.trailing, 14)
            .background(Theme.card, in: RoundedRectangle(cornerRadius: 20))
            .contentShape(RoundedRectangle(cornerRadius: 20))
            .modifier(FloatingShadow())
        }
        .buttonStyle(.plain)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(count) 件等你处理，\(name)，\(line)")
        .padding(.horizontal, 14)
        .privacySensitive()
    }
}

struct WaitingFeedback: View {
    let done: Bool
    let count: Int
    let restore: () -> Void

    var body: some View {
        Group {
            if done {
                Text("都处理完了")
            } else if count > 0 {
                Button(action: restore) {
                    Text("放到稍后的 \(count) 件 · 放回")
                        .frame(minHeight: 44).contentShape(Rectangle())
                }.buttonStyle(.plain)
            }
        }
        .font(Theme.font(13)).foregroundStyle(Theme.muted)
        .frame(minHeight: 44)
    }
}
