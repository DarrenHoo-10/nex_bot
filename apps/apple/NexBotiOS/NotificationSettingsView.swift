import SwiftUI
import NexClientKit

/// 「设置 → 通知」. The form only edits values, so it can be drawn without a workspace.
struct NotificationSettingsForm: View {
    struct Problem: Equatable {
        let text: String
        var action: String?
    }

    @Binding var rules: MobileNotificationRules
    @Binding var liveActivity: Bool
    var mutedBots: [String] = []
    var problem: Problem?
    var fix: () -> Void = {}
    var openMuted: () -> Void = {}

    var body: some View {
        VStack(alignment: .leading, spacing: 20) {
            if let problem { notice(problem) }

            VStack(spacing: 0) {
                toggle("等你处理", "批准、提问、出错", isOn: $rules.attention)
                line
                VStack(alignment: .leading, spacing: 10) {
                    Text("任务完成").font(.body).foregroundStyle(Theme.foreground)
                    IOSToneSegmentedControl(
                        items: MobileNotificationRules.Completion.allCases,
                        selection: $rules.completion,
                        label: { switch $0 { case .always: "每次"; case .long: "超过 5 分钟"; case .off: "不提醒" } }
                    )
                    .accessibilityLabel("任务完成")
                }
                .padding(.horizontal, 16).padding(.vertical, 12)
                line
                toggle("Bot 回复", isOn: $rules.replies)
                if rules.replies, !mutedBots.isEmpty {
                    line
                    Button(action: openMuted) {
                        HStack(spacing: 8) {
                            Text("已静音").font(.body).foregroundStyle(Theme.foreground)
                            Spacer(minLength: 12)
                            Text(mutedBots.joined(separator: "、")).font(.subheadline).foregroundStyle(Theme.muted).lineLimit(1)
                            Image(systemName: "chevron.right").font(.caption.weight(.semibold)).foregroundStyle(Theme.muted)
                        }
                        .padding(.horizontal, 16).frame(minHeight: 48)
                        .contentShape(Rectangle())
                    }
                    .iosTonePress(.row)
                }
            }
            .cardStyle()

            VStack(spacing: 0) {
                toggle("安静时段", "完成不提醒，等你处理不响铃", isOn: $rules.quiet)
                if rules.quiet {
                    line
                    HStack(spacing: 10) {
                        time("开始", $rules.quietStart)
                        Text("到").font(.subheadline).foregroundStyle(Theme.muted)
                        time("结束", $rules.quietEnd)
                        Spacer(minLength: 0)
                    }
                    .padding(.horizontal, 16).padding(.vertical, 10)
                }
            }
            .cardStyle()

            VStack(spacing: 0) { toggle("灵动岛与锁屏卡片", isOn: $liveActivity) }
                .cardStyle()
        }
    }

    private var line: some View { Divider().overlay(Theme.hairline).padding(.leading, 16) }

    private func toggle(_ title: String, _ detail: String? = nil, isOn: Binding<Bool>) -> some View {
        Toggle(isOn: isOn) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(.body).foregroundStyle(Theme.foreground)
                if let detail { Text(detail).font(.caption).foregroundStyle(Theme.muted) }
            }
        }
        .tint(Theme.brand)
        .padding(.horizontal, 16).padding(.vertical, 11)
    }

    private func time(_ label: String, _ minutes: Binding<Int>) -> some View {
        let day = Calendar.current.startOfDay(for: Date())
        return DatePicker(label, selection: Binding(
            get: { day.addingTimeInterval(Double(minutes.wrappedValue) * 60) },
            set: {
                let parts = Calendar.current.dateComponents([.hour, .minute], from: $0)
                minutes.wrappedValue = (parts.hour ?? 0) * 60 + (parts.minute ?? 0)
            }
        ), displayedComponents: .hourAndMinute)
        .labelsHidden()
    }

    private func notice(_ problem: Problem) -> some View {
        HStack(spacing: 12) {
            Text(problem.text).font(.subheadline).foregroundStyle(Theme.danger)
                .frame(maxWidth: .infinity, alignment: .leading)
            if let action = problem.action {
                Button(action, action: fix).buttonStyle(PillButtonStyle(danger: true))
            }
        }
        .padding(.horizontal, 16).padding(.vertical, 12)
        .background(Theme.danger.opacity(0.08), in: RoundedRectangle(cornerRadius: IOSToneRadius.lg, style: .continuous))
    }
}
