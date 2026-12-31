import SwiftUI
import Observation
import NexClientKit

// Agent area phase 3: cross-view peek/pin actions (EnvironmentValues for session list,
// team panel and upcoming tasks view) and macOS right-hand pinned sessions pane.

/// Shared multi-session actions exposed via SwiftUI Environment to Agent area views.
struct AgentSessionMultiActions {
    let peek: @MainActor (CliSessionKey) -> Void
    /// Pins a session to the right-hand pane on macOS; nil on iOS.
    let pinRight: (@MainActor (CliSessionKey) -> Void)?
    let isPinned: @MainActor (CliSessionKey) -> Bool
    let unpin: (@MainActor (CliSessionKey) -> Void)?
}

private struct AgentSessionMultiActionsKey: EnvironmentKey {
    static var defaultValue: AgentSessionMultiActions? { nil }
}

private struct AgentPeekSessionKey: EnvironmentKey {
    static var defaultValue: (@MainActor (CliSessionKey) -> Void)? { nil }
}

private struct AgentPinSessionKey: EnvironmentKey {
    static var defaultValue: (@MainActor (CliSessionKey) -> Void)? { nil }
}

extension EnvironmentValues {
    /// Combined multi-session actions (`peek`, `pinRight`, `isPinned`, `unpin`).
    var agentSessionMultiActions: AgentSessionMultiActions? {
        get { self[AgentSessionMultiActionsKey.self] }
        set { self[AgentSessionMultiActionsKey.self] = newValue }
    }

    /// Opens a read-only peek overlay for the given CLI session key.
    var agentPeekSession: (@MainActor (CliSessionKey) -> Void)? {
        get { self[AgentPeekSessionKey.self] ?? self[AgentSessionMultiActionsKey.self]?.peek }
        set { self[AgentPeekSessionKey.self] = newValue }
    }

    /// Pins a CLI session to the right-hand pane (macOS only; nil on iOS).
    var agentPinSession: (@MainActor (CliSessionKey) -> Void)? {
        get { self[AgentPinSessionKey.self] ?? self[AgentSessionMultiActionsKey.self]?.pinRight }
        set { self[AgentPinSessionKey.self] = newValue }
    }
}

extension View {
    /// Injects `agentSessionMultiActions`, `agentPeekSession`, and `agentPinSession` into the view tree.
    func agentMultiSessionActions(_ actions: AgentSessionMultiActions) -> some View {
        self
            .environment(\.agentSessionMultiActions, actions)
            .environment(\.agentPeekSession, actions.peek)
            .environment(\.agentPinSession, actions.pinRight)
    }
}

#if os(macOS)
/// Observable store for sessions pinned to the macOS Agent right-hand pane.
/// Persists per account under `nexbot.cliPinned:<scope>` (`CliPinnedSessions.storageKey(scope:)`).
@MainActor @Observable
final class AgentPinnedSessionsStore {
    @ObservationIgnored private let defaults: UserDefaults
    public private(set) var scope: String?
    public private(set) var pinned: [CliSessionKey]
    var activeKey: CliSessionKey?

    init(defaults: UserDefaults = .standard, scope: String? = nil) {
        self.defaults = defaults
        let normalized = Self.normalizedScope(scope)
        self.scope = normalized
        let restored = normalized.map { CliPinnedSessions.load(from: defaults, scope: $0) } ?? []
        self.pinned = restored
        self.activeKey = restored.last
    }

    private static func normalizedScope(_ raw: String?) -> String? {
        let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return trimmed.isEmpty ? nil : trimmed
    }

    /// Switches persistence to another account scope without modifying the previous scope's saved pins
    /// or touching legacy global storage before the account's session list is confirmed.
    func setScope(_ nextScope: String?) {
        let normalized = Self.normalizedScope(nextScope)
        guard normalized != scope else { return }
        scope = normalized
        let restored = normalized.map { CliPinnedSessions.load(from: defaults, scope: $0) } ?? []
        pinned = restored
        activeKey = restored.last
    }

    func contains(_ key: CliSessionKey) -> Bool {
        pinned.contains(key)
    }

    /// An empty account may still need to claim pins saved before account scoping.
    var hasPinsToReconcile: Bool {
        !pinned.isEmpty || defaults.object(forKey: CliPinnedSessions.storageKey) != nil
    }

    func pin(_ key: CliSessionKey) {
        guard let scope else { return }
        let next = CliPinnedSessions.pin(key, in: pinned)
        if next != pinned {
            pinned = next
            CliPinnedSessions.save(next, to: defaults, scope: scope)
        }
        if next.contains(key) {
            activeKey = key
        }
    }

    func unpin(_ key: CliSessionKey) {
        guard let scope else { return }
        let next = CliPinnedSessions.unpin(key, from: pinned)
        guard next != pinned else { return }
        pinned = next
        CliPinnedSessions.save(next, to: defaults, scope: scope)
        if activeKey == key {
            activeKey = next.last
        }
    }

    /// Replaces `oldKey` with `newKey` in place when a pinned session's key changes (continue / launch promotion).
    func rekey(from oldKey: CliSessionKey, to newKey: CliSessionKey) {
        guard let scope else { return }
        let next = CliPinnedSessions.rekey(pinned, from: oldKey, to: newKey)
        if next != pinned {
            pinned = next
            CliPinnedSessions.save(next, to: defaults, scope: scope)
        }
        if activeKey == oldKey {
            activeKey = next.contains(newKey) ? newKey : next.last
        }
    }

    /// Drops keys that no longer exist once the session list has loaded.
    func prune(existing: Set<CliSessionKey>) {
        guard let scope else { return }
        let next = CliPinnedSessions.prune(pinned, existing: existing)
        if next != pinned {
            pinned = next
            CliPinnedSessions.save(next, to: defaults, scope: scope)
        }
        if let active = activeKey, !next.contains(active) {
            activeKey = next.last
        }
    }

    /// Reconciles persisted pins against the authoritative session list: prunes missing/archived/deleted
    /// sessions and claims matching legacy global pins into this account scope without destroying other accounts' pins.
    func reconcile(existing: Set<CliSessionKey>) {
        guard let scope else { return }
        let next = CliPinnedSessions.reconcile(pinned, in: defaults, scope: scope, existing: existing)
        if next != pinned {
            pinned = next
        }
        if let active = activeKey {
            if !next.contains(active) {
                activeKey = next.last
            }
        } else {
            activeKey = next.last
        }
    }

    /// Pinned keys currently visible in the right-hand pane (hides the main-pane session).
    func visible(excluding mainKey: CliSessionKey?, existing: Set<CliSessionKey>? = nil) -> [CliSessionKey] {
        let candidates = existing.map { set in pinned.filter { set.contains($0) } } ?? pinned
        return CliPinnedSessions.visible(candidates, excluding: mainKey)
    }

    func resolvedActive(excluding mainKey: CliSessionKey?, existing: Set<CliSessionKey>? = nil) -> CliSessionKey? {
        CliPinnedSessions.resolveActive(activeKey, in: visible(excluding: mainKey, existing: existing))
    }
}

/// Right-hand side-by-side pinned sessions column for macOS Agent mode.
/// Renders compact pin tabs at the top and reuses `AgentSessionDetail` for the active pinned session.
struct AgentPinnedSessionsPane: View {
    let model: CliAgentsModel
    let workspace: WorkspaceStore
    let store: AgentPinnedSessionsStore
    let mainSessionKey: CliSessionKey?
    let existingKeys: Set<CliSessionKey>
    let openAssistant: (String) -> Void
    let openInMain: (CliSessionKey) -> Void

    @State private var hoveredTab: CliSessionKey?

    private var visibleKeys: [CliSessionKey] {
        store.visible(excluding: mainSessionKey, existing: existingKeys)
    }

    private var activeKey: CliSessionKey? {
        store.resolvedActive(excluding: mainSessionKey, existing: existingKeys)
    }

    private func session(for key: CliSessionKey) -> CliSession? {
        model.displaySession(for: key)
    }

    private func dotColor(for key: CliSessionKey, session: CliSession?) -> Color? {
        if let phase = model.attention?.byKey[key]?.phase {
            switch phase {
            case .error: return Theme.danger
            case .needsYou, .decide: return Theme.approval
            case .asked, .done: return Theme.attentionDone
            case .working, .dispatched: return Theme.nexAgentAccent
            case .reviewing, .completed, .failed, .cancelled, .idle: return nil
            }
        }
        if (model.pendingCounts[key] ?? 0) > 0 || session?.state == .waiting {
            return Theme.approval
        }
        if session?.online == true && session?.state == .running {
            return Theme.nexAgentAccent
        }
        return nil
    }

    var body: some View {
        let tabs = visibleKeys
        let current = activeKey
        VStack(spacing: 0) {
            HStack(spacing: 4) {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 4) {
                        ForEach(tabs, id: \.self) { key in
                            tabPill(key: key, selected: key == current)
                        }
                    }
                    .padding(.vertical, 5)
                }
                if let current {
                    Button {
                        openInMain(current)
                    } label: {
                        Image(systemName: "arrow.up.left.and.arrow.down.right")
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .frame(width: 24, height: 24)
                            .contentShape(Rectangle()).hitSlop()
                    }
                    .buttonStyle(.plain)
                    .help("在主区打开")
                    .accessibilityLabel("在主区打开")
                }
            }
            .padding(.horizontal, 8)
            .frame(minHeight: 36)
            .background(Theme.nexAgentNav)
            .overlay(alignment: .bottom) {
                Rectangle().fill(Theme.nexAgentBorder).frame(height: 1)
            }

            if let current {
                AgentSessionDetail(
                    model: model,
                    workspace: workspace,
                    key: current,
                    openAssistant: openAssistant
                ) { nextKey in
                    if nextKey == mainSessionKey {
                        openInMain(nextKey)
                    } else if store.contains(nextKey) {
                        store.activeKey = nextKey
                    } else {
                        store.pin(nextKey)
                    }
                }
                .id(model.logicalSessionIdentity(for: current))
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .background(Theme.nexAgentCanvas)
        .onChange(of: current, initial: true) { _, next in
            if let next, store.activeKey != next {
                store.activeKey = next
            }
        }
    }

    private func tabPill(key: CliSessionKey, selected: Bool) -> some View {
        let s = session(for: key)
        let title = s.map { model.displayTitle(for: $0) } ?? "会话"
        let dot = dotColor(for: key, session: s)
        let hovered = hoveredTab == key
        return HStack(spacing: 5) {
            Button {
                store.activeKey = key
            } label: {
                HStack(spacing: 5) {
                    Image(systemName: "pin.fill")
                        .font(.system(size: 9))
                        .foregroundStyle(selected ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                    if let dot {
                        Circle()
                            .fill(dot)
                            .frame(width: 6, height: 6)
                    }
                    Text(title)
                        .font(Theme.font(11.5, weight: selected ? .semibold : .regular))
                        .foregroundStyle(selected ? Theme.nexAgentInk : Theme.nexAgentMuted)
                        .lineLimit(1)
                        .frame(maxWidth: 148, alignment: .leading)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityAddTraits(selected ? .isSelected : [])

            Button {
                store.unpin(key)
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 9, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .frame(width: 16, height: 16)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help("关闭标签")
            .accessibilityLabel("关闭固定标签 \(title)")
        }
        .padding(.leading, 8).padding(.trailing, 4).padding(.vertical, 4)
        .background(
            selected ? Theme.nexAgentSurface : hovered ? Theme.nexAgentInset : Color.clear,
            in: RoundedRectangle(cornerRadius: 7, style: .continuous)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 7, style: .continuous)
                .strokeBorder(selected ? Theme.nexAgentBorderStrong : Theme.nexAgentBorder.opacity(hovered ? 0.8 : 0))
        )
        .onHover { inside in
            if inside { hoveredTab = key }
            else if hoveredTab == key { hoveredTab = nil }
        }
        .help(title)
    }
}
#endif
