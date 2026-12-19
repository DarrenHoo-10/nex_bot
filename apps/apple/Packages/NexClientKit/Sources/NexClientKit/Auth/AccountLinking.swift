import Foundation

/// Authenticated account settings. The phone value is Core's masked display string.
public struct AccountMethods: Decodable, Sendable {
    public let email: String
    public let phone: String
    public let google: Bool
    public let apple: Bool
    public let canBind: Bool
    private let available: [String]

    public func linked(_ provider: AccountProvider) -> Bool {
        switch provider {
        case .phone: !phone.isEmpty
        case .google: google
        case .apple: apple
        }
    }

    public var providers: [AccountProvider] {
        AccountProvider.allCases.filter { linked($0) || (canBind && available.contains($0.rawValue)) }
    }
}

/// A short-lived ticket scoped to the current account. It cannot establish or replace a login session.
public struct AccountLink: Sendable {
    fileprivate let ticket: String
    public let provider: AccountProvider
    public let expiresAt: Date
    public let authorizeURL: URL?
    public let resendAt: Date
}

private struct LinkStartBody: Encodable {
    let provider: AccountProvider
    let password: String
    let phone: String?
    let appReturn: Bool?
}

private struct LinkStart: Decodable {
    let ticket: String
    let expiresAt: Double
    let authorizeUrl: String?
    let resendAfterSeconds: Double?
}

private struct LinkResponse: Decodable {
    let status: String
    let label: String?
}

extension CoreClient {
    /// Older Cores lack account linking. Keep the rest of settings available there.
    public func accountMethods() async throws -> AccountMethods? {
        do {
            return try await post("/api/account/methods", body: EmptyBody(), as: AccountMethods.self)
        } catch let error as CoreError where error.status == 404 || error.status == 405 || error.status == 501 {
            return nil
        }
    }

    public func startAccountLink(_ provider: AccountProvider, password: String, phone: String? = nil) async throws -> AccountLink {
        guard origin.allowsPasswordLogin else { throw CoreError(kind: .unsupported, message: "账号绑定需要 HTTPS 后端地址") }
        let body = LinkStartBody(provider: provider, password: password, phone: provider == .phone ? phone : nil,
                                 appReturn: provider == .phone ? nil : true)
        let start: LinkStart = try await post("/api/account/link/start", body: body)
        let url = start.authorizeUrl.flatMap { URL(string: $0) }
        if provider != .phone {
            guard let url, let scheme = url.scheme?.lowercased(), ["https", "http"].contains(scheme), url.host != nil else {
                throw CoreError(kind: .unsupported, message: "授权地址无效，请重试")
            }
        }
        guard !start.ticket.isEmpty else { throw CoreError(kind: .decoding, message: "未能开始绑定，请重试") }
        return AccountLink(ticket: start.ticket, provider: provider, expiresAt: Date(timeIntervalSince1970: start.expiresAt / 1000),
                           authorizeURL: provider == .phone ? nil : url, resendAt: Date().addingTimeInterval(start.resendAfterSeconds ?? 60))
    }

    /// The browser return only wakes the poll. The displayed identity must come from Core.
    public func pollAccountLink(_ link: AccountLink) async throws -> String? {
        let response: LinkResponse = try await post("/api/account/link/poll", body: ["ticket": link.ticket])
        if response.status == "pending" { return nil }
        guard response.status == "ready", let label = response.label, !label.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw CoreError(kind: .decoding, message: "无法确认授权账号，请重新授权")
        }
        return label
    }

    public func confirmAccountLink(_ link: AccountLink, code: String? = nil) async throws {
        var body = ["ticket": link.ticket]
        if link.provider == .phone {
            guard let code, !code.isEmpty else { throw CoreError(kind: .unsupported, message: "请输入验证码") }
            body["code"] = code
        }
        let response: LinkResponse = try await post("/api/account/link/confirm", body: body)
        guard response.status == "linked" else { throw CoreError(kind: .decoding, message: "未能确认绑定结果，请刷新登录方式") }
    }
}
