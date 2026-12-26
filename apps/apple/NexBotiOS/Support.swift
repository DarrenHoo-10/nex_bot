import SwiftUI
import NexClientKit

/// Shared look of the iOS screens, following the narrow layout of the web UI.
extension WorkspaceStore {
    func appearance(of bot: Bot) -> AgentAppearance { AgentAppearance.of(bot, firstID: firstCreatedBotID) }

    func companionState(of botID: String) -> CompanionState {
        if let bot = bot(botID), bot.isExternalBot {
            if connection == .resyncing { return .offline }
            if bot.externalWakeStatus == "failed" { return .failed }
            if isWaitingExternalReply(botID: botID) { return .thinking }
        }
        return CompanionState(task: state?.avatarTask(botID: botID), approval: approvals.contains { $0.botID == botID && !$0.isExternalGroup }, connected: connection != .resyncing)
    }

    /// `animated: nil` follows the web sidebar: move only while thinking or working. Detail passes `true`.
    func avatar(of bot: Bot, size: CGFloat, animated: Bool? = nil) -> some View {
        WorkspaceAgentAvatar(workspace: self, bot: bot, size: size, animated: animated)
    }
}

private struct WorkspaceAgentAvatar: View {
    let workspace: WorkspaceStore, bot: Bot, size: CGFloat, animated: Bool?
    @Environment(ContactPreferences.self) private var preferences
    var body: some View {
        let state = workspace.companionState(of: bot.id)
        AgentAvatar(appearance: workspace.appearance(of: bot), state: state, size: size,
                    animated: preferences.motionEnabled && (animated ?? [.thinking, .working].contains(state)))
    }
}

/// The signed-in account's display name or custom nickname from Core.
@MainActor func accountName(_ workspace: WorkspaceStore) -> String {
    resolvedNickname(workspace)
}

extension View {
    func cardStyle(radius: CGFloat = IOSToneRadius.lg, stroke: Color = Theme.hairline) -> some View {
        modifier(CardSurface(shape: RoundedRectangle(cornerRadius: radius, style: .continuous), stroke: stroke))
    }
}

/// Pill button of the web UI: ink primary, quiet secondary, or danger.
struct PillButtonStyle: ButtonStyle {
    var primary = false
    var danger = false
    /// Kept for call-site compatibility; primary actions use ink per Tone UI.
    var brand = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.isEnabled) private var isEnabled

    func makeBody(configuration: Configuration) -> some View {
        let shape = RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous)
        let pressed = configuration.isPressed && isEnabled
        configuration.label
            .font(.footnote.weight(.semibold))
            .foregroundStyle(primary ? Theme.primaryForeground : danger ? Theme.danger : Theme.foreground)
            .padding(.horizontal, 16).padding(.vertical, 8)
            .background(
                primary ? Theme.primary : danger ? Theme.danger.opacity(0.10) : Theme.secondary,
                in: shape
            )
            .overlay {
                if !primary {
                    shape
                        .strokeBorder(danger ? Theme.danger.opacity(0.28) : Theme.hairline, lineWidth: 0.5)
                        .allowsHitTesting(false)
                }
            }
            .chatHitTarget()
            .scaleEffect(reduceMotion || !pressed ? 1 : TonePressTarget.button.scale)
            .opacity(isEnabled ? (reduceMotion && pressed ? 0.72 : 1) : 0.45)
            .animation(ToneAnimation.press(pressed, reduceMotion: reduceMotion), value: pressed)
    }
}
