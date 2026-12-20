/// One return destination per tab, owned by a single connected window.
/// Only leaving a detail records it. A list selection can outlive the detail.
public struct ConversationTabHistory: Sendable {
    public enum Tab: Hashable, Sendable { case bot, agent }

    private var scope: String?
    private var destinations: [Tab: String] = [:]

    public init() {}

    public mutating func leave(
        _ tab: Tab, detail: String?, scope: String?, isOpen: (String) -> Bool = { _ in true }
    ) {
        changeScope(to: scope)
        destinations[tab] = detail.flatMap { scope != nil && isOpen($0) ? $0 : nil }
    }

    /// Consume once so a later Back gesture cannot revive a previously restored chat.
    public mutating func resume(
        _ tab: Tab, scope: String?, explicit: String? = nil, available: (String) -> Bool
    ) -> String? {
        changeScope(to: scope)
        let previous = destinations.removeValue(forKey: tab)
        guard let target = explicit ?? previous, available(target) else { return nil }
        return target
    }

    private mutating func changeScope(to scope: String?) {
        guard self.scope != scope else { return }
        self.scope = scope
        destinations.removeAll()
    }
}
