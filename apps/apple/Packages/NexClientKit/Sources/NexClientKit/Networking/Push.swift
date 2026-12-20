#if os(iOS)
private struct PushRegistration: Encodable {
    let platform = "ios"
    let token: String
    let activityToken: String?
    let activityBotEnabled: Bool?
    let environment: String
    let bundleId: String
    let cliEnabled: Bool
    let replyBotIds: [String]
}

private struct PushStatus: Decodable, Sendable {
    let enabled: Bool
}

extension CoreClient {
    public func registerPush(token: String, environment: String, bundleID: String,
                             cliEnabled: Bool, replyBotIDs: [String],
                             activityToken: String? = nil, activityBotEnabled: Bool? = nil) async throws -> Bool {
        let body = PushRegistration(token: token, activityToken: activityToken,
                                    activityBotEnabled: activityBotEnabled, environment: environment,
                                    bundleId: bundleID, cliEnabled: cliEnabled, replyBotIds: replyBotIDs)
        let status: PushStatus = try await post("/api/client/push/register", body: body)
        return status.enabled
    }

    public func unregisterPush() async throws {
        try await post("/api/client/push/unregister", body: EmptyBody(), timeout: 3)
    }
}
#endif
