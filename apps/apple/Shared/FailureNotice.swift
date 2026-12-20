import SwiftUI
import NexClientKit

/// An error is always plain text, even when the surrounding chat renders Markdown.
struct FailureNotice: View {
    let text: String

    var body: some View {
        let lines = FailureText.report(text).split(separator: "\n", maxSplits: 1)
        let reason = String(lines.last ?? "")
        let stopped = ["用户取消", "已取消", "已停止", "任务已取消", "任务已停止", "已中断", "你已停止"].contains { reason.hasPrefix($0) }
        let tint = stopped ? Theme.muted : Theme.danger
        HStack(alignment: .top, spacing: 9) {
            Image(systemName: stopped ? "stop.circle" : "exclamationmark.circle")
                .font(.system(size: 16, weight: .medium))
                .foregroundStyle(tint).accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 3) {
                if lines.count == 2 {
                    Text(verbatim: String(lines[0])).font(Theme.font(14, weight: .semibold))
                }
                Text(verbatim: reason).font(Theme.font(14)).textSelection(.enabled)
            }
            .foregroundStyle(Theme.foreground)
            .fixedSize(horizontal: false, vertical: true)
        }
        .padding(.horizontal, 13).padding(.vertical, 10)
        .background(tint.opacity(0.06), in: RoundedRectangle(cornerRadius: 14))
        .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(tint.opacity(0.2)))
        .accessibilityElement(children: .combine)
    }
}
