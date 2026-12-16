import SwiftUI

/// Floating entry bar shown in `ChatView.bottomInsetBar` above `ComposerView` while a bot task
/// is actively operating a Mac via `device.computer`.
struct ComputerPreviewEntryBar: View {
    let deviceName: String
    let subtitle: String
    var animateDot = true
    let onTap: () -> Void

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var breathing = false

    private var resolvedSubtitle: String {
        let trimmed = subtitle.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? "点按查看实时画面" : trimmed
    }

    private var shape: RoundedRectangle {
        RoundedRectangle(cornerRadius: 14, style: .continuous)
    }

    var body: some View {
        Button(action: onTap) {
            HStack(spacing: 10) {
                iconBadge
                VStack(alignment: .leading, spacing: 2) {
                    Text("正在操作 \(deviceName)")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(Theme.foreground)
                        .lineLimit(1)
                        .truncationMode(.tail)
                    Text(resolvedSubtitle)
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.muted)
                        .lineLimit(1)
                        .truncationMode(.tail)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                HStack(spacing: 3) {
                    Text("查看")
                        .font(.system(size: 13, weight: .semibold))
                    Image(systemName: "chevron.right")
                        .font(.system(size: 11, weight: .semibold))
                }
                .foregroundStyle(Theme.brand)
                .fixedSize()
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 9)
            .frame(maxWidth: .infinity, minHeight: 52, alignment: .leading)
            .glass(shape, strong: true, lift: .card)
            .contentShape(shape)
        }
        .plainActionFeedback()
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("正在操作 \(deviceName)，查看实时画面")
        .accessibilityAddTraits(.isButton)
        .onAppear {
            guard animateDot, !reduceMotion else {
                breathing = false
                return
            }
            withAnimation(.easeInOut(duration: 1.2).repeatForever(autoreverses: true)) {
                breathing = true
            }
        }
        .onChange(of: reduceMotion) { _, reduced in
            if reduced || !animateDot {
                breathing = false
            } else {
                withAnimation(.easeInOut(duration: 1.2).repeatForever(autoreverses: true)) {
                    breathing = true
                }
            }
        }
    }

    private var iconBadge: some View {
        ZStack(alignment: .bottomTrailing) {
            Circle()
                .fill(Theme.brandSoft)
                .frame(width: 34, height: 34)
                .overlay {
                    Image(systemName: "display")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(Theme.brand)
                }
            Circle()
                .fill(Theme.success)
                .frame(width: 9, height: 9)
                .overlay(Circle().stroke(Theme.card, lineWidth: 2))
                .opacity((reduceMotion || !animateDot) ? 1 : (breathing ? 0.35 : 1))
        }
        .accessibilityHidden(true)
    }
}
