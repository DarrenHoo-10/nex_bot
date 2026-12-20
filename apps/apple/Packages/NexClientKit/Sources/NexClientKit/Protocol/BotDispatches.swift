import Foundation

// Bot dispatches (派活): a Bot's titled cli.send opens one; the session's attention entry carries it.

struct BotDispatchCancelBody: Encodable { let id: String?; let key: String? }

extension CoreClient {
    /// `POST /api/bots/dispatches/cancel`: cancels an open dispatch by dispatch id or session key.
    public func cancelBotDispatch(id: String? = nil, key: CliSessionKey? = nil) async throws {
        try await post("/api/bots/dispatches/cancel", body: BotDispatchCancelBody(id: id, key: key))
    }
}
