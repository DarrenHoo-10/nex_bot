import Foundation

// Bot dispatches (派活): a Bot's titled cli.send opens one; the session's attention entry carries it.

struct BotDispatchCancelBody: Encodable { let id: String?; let key: String? }

extension AgentMessage {
    /// Older result markers only carry a turn reason. Explicit events describe
    /// that message even if a later turn has changed the dispatch's status.
    public var cliDispatchState: CliBoardDispatchStatus {
        switch cliDispatchEvent {
        case "start", "rework", "approval": return .running
        case "question", "recovery", "escalated": return .needsUser
        default:
            let event = cliDispatchEvent ?? cliDispatchStatus
            let status = event.flatMap(CliBoardDispatchStatus.init(rawValue:)) ?? .reviewing
            return status.resolved(reason: cliDispatchReason ?? event)
        }
    }
}

extension CoreClient {
    /// `POST /api/bots/dispatches/cancel`: cancels an open dispatch by dispatch id or session key.
    public func cancelBotDispatch(id: String? = nil, key: CliSessionKey? = nil) async throws {
        try await post("/api/bots/dispatches/cancel", body: BotDispatchCancelBody(id: id, key: key))
    }
}
