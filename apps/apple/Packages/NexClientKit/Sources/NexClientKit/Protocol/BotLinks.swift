import Foundation

extension CoreClient {
    /// Accept the dispatch captured when the decision was presented.
    public func acceptBotDispatch(id: String) async throws {
        struct Body: Encodable { let id: String }
        try await post("/api/bots/dispatches/accept", body: Body(id: id))
    }
}
