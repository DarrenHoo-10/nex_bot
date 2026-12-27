import Foundation
import CryptoKit

/// The sign-in methods of `GET /api/client/identity` that the Apple apps show.
public struct LoginMethods: Sendable, Equatable {
    /// How a platform signs in with Apple.
    public enum AppleFlow: Sendable, Equatable {
        /// `apple`: `ASAuthorizationAppleIDProvider` (iOS; needs the Sign in with Apple entitlement).
        case native
        /// `browser:apple`: the system browser, like Google (macOS, which ships outside the App Store without that entitlement).
        case browser

        /// This build's flow: browser on macOS, native on iOS.
        public static var platform: AppleFlow {
            #if os(macOS)
            return .browser
            #else
            return .native
            #endif
        }
        /// The `loginMethods` value of the flow.
        public var method: String { self == .native ? "apple" : "browser:apple" }
    }

    /// 邮箱 + 密码.
    public var password: Bool
    /// 手机号验证码.
    public var sms: Bool
    /// Google in the system browser (`browser:google`).
    public var google: Bool
    /// Apple sign-in through ``appleFlow``; the other Apple value is ignored.
    public var apple: Bool
    public var appleFlow: AppleFlow

    public init(_ methods: [String], appleFlow: AppleFlow = .platform) {
        let sms = methods.contains("sms"), google = methods.contains("browser:google"), apple = methods.contains(appleFlow.method)
        self.sms = sms; self.google = google; self.apple = apple; self.appleFlow = appleFlow
        // Nothing usable listed: keep the password form, whose submit explains what the Core lacks.
        password = methods.contains("password") || !(sms || google || apple)
    }

    /// What older Cores offer, and the form shown before the Core answered.
    public static let passwordOnly = LoginMethods(["password"])

    /// True when either email/password or SMS phone login is offered.
    public var hasPrimaryForm: Bool { password || sms }

    /// True when either Google or Apple sign-in is offered for this platform.
    public var hasExternalSignIn: Bool { google || apple }

    /// All offered login methods in fixed dropdown order (`邮箱`, `手机号`, `Google`, `Apple`).
    public var availableMethods: [LoginMode] { LoginMode.offered(self) }

    /// True when more than one sign-in method is offered (hides the dropdown when only one exists).
    public var showsMethodSelector: Bool { availableMethods.count > 1 }
}

/// Unified sign-in method selector options in fixed display order.
public enum LoginMode: String, Hashable, Sendable, CaseIterable {
    case email, phone, google, apple

    /// Offered methods in fixed display order (`邮箱`, `手机号`, `Google`, `Apple`).
    public static func offered(_ methods: LoginMethods) -> [LoginMode] {
        var result: [LoginMode] = []
        if methods.password { result.append(.email) }
        if methods.sms { result.append(.phone) }
        if methods.google { result.append(.google) }
        if methods.apple { result.append(.apple) }
        return result
    }

    /// Keeps the chosen mode while the Core offers it, otherwise falls back to the first offered method.
    public static func current(_ chosen: LoginMode?, _ methods: LoginMethods) -> LoginMode {
        let list = offered(methods)
        if let chosen, list.contains(chosen) { return chosen }
        return list.first ?? .email
    }
}

/// Result of `POST /api/auth/email/continue`.
public enum EmailContinueOutcome: Sendable, Equatable {
    case login(email: String)
    case register(email: String, resendAfterSeconds: Double)
}

/// Result of `POST /api/auth/register` with `autoLogin: true`.
public enum RegistrationOutcome: Sendable {
    case connected(Connection)
    case autoLoginFailed(email: String)
}

/// A login Core has opened and that waits for the user's next step.
public struct PendingLogin: Sendable, Equatable {
    public let origin: CoreOrigin
    /// The Core the transaction was opened on; the issued session must come from the same one.
    public let coreId: String
    /// The device name sent with the login.
    public let name: String
    public let transactionId: String
    let bindingToken: String
    let stepId: String
    /// Epoch milliseconds.
    public let expiresAt: Double
}

/// A login code was texted to ``phone``. Answer it with `LoginService.verifySMS(_:code:)`; a wrong code may be retried.
public struct SMSLogin: Sendable, Equatable {
    public let pending: PendingLogin
    /// The number as sent.
    public let phone: String
    public let sentAt: Date
    public let resendAfterSeconds: Double
    /// When another code may be requested (a new transaction).
    public var resendAt: Date { sentAt.addingTimeInterval(resendAfterSeconds) }
    /// Whole seconds until another code may be requested; 0 when it may.
    public func resendWait(at date: Date = Date()) -> Int { max(0, Int(resendAt.timeIntervalSince(date).rounded(.up))) }
}

/// A browser sign-in: open ``authorizeURL`` in the system browser, then poll Core every ``pollInterval`` seconds.
public struct BrowserLogin: Sendable, Equatable {
    public let pending: PendingLogin
    public let authorizeURL: URL
    public let pollInterval: Double
}

/// Native Sign in with Apple: the Apple ID request carries ``hashedNonce``.
public struct AppleLogin: Sendable, Equatable {
    public let pending: PendingLogin
    /// Core's nonce. The Apple ID request gets ``hashedNonce`` instead.
    public let nonce: String
    /// `ASAuthorizationAppleIDRequest.nonce`: lowercase hex SHA-256 of Core's nonce.
    public var hashedNonce: String { AppleNonce.sha256Hex(nonce) }
}

/// The strings of an `ASAuthorizationAppleIDCredential` that Core needs. The name only comes with the first authorization.
public struct AppleIDCredential: Sendable, Equatable {
    public var identityToken: String
    public var authorizationCode: String?
    public var givenName: String?
    public var familyName: String?

    public init(identityToken: String, authorizationCode: String?, givenName: String? = nil, familyName: String? = nil) {
        self.identityToken = identityToken; self.authorizationCode = authorizationCode
        self.givenName = givenName; self.familyName = familyName
    }
}

public enum AppleNonce {
    /// Lowercase hex SHA-256 of the UTF-8 bytes.
    public static func sha256Hex(_ value: String) -> String {
        SHA256.hash(data: Data(value.utf8)).map { String(format: "%02x", $0) }.joined()
    }
}

public enum AccountProvider: String, Codable, Sendable, CaseIterable {
    case phone, google, apple
}

/// The verified identity still needs an account. Only a completed login may replace a saved session.
public struct AccountChoice: Sendable, Equatable {
    public let provider: AccountProvider
    public let pending: PendingLogin
    public let phone: String?
    public let display: String?

    public init(provider: AccountProvider, pending: PendingLogin, phone: String? = nil, display: String? = nil) {
        self.provider = provider
        self.pending = pending
        self.phone = phone
        self.display = display
    }
}

public enum LoginOutcome: Sendable {
    case connected(Connection)
    case chooseAccount(AccountChoice)
}

public enum AccountDecision: Sendable {
    case link(email: String, password: String)
    case register
}

// MARK: - Wire

/// Older Cores return a session directly, with no status field.
enum VerifiedLogin: Decodable, Sendable {
    case session(LoginSession)
    case choice(AccountProvider, LoginTransaction, display: String?)

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: AnyKey.self)
        if fields.lenient(.init("status"))?.stringValue == "choose_account" {
            let provider = try fields.decode(AccountProvider.self, forKey: .init("provider"))
            let display = fields.lenient(.init("display"))?.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines).nonEmpty
                ?? fields.lenient(.init("label"))?.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines).nonEmpty
                ?? fields.lenient(.init("email"))?.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines).nonEmpty
                ?? fields.lenient(.init("phone"))?.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines).nonEmpty
            self = .choice(provider, try LoginTransaction(from: decoder), display: display)
        } else {
            self = .session(try LoginSession(from: decoder))
        }
    }
}

struct EmailContinueBody: Encodable, Sendable {
    let email: String
}

struct EmailContinueReply: Decodable, Sendable {
    let status: String
    let email: String?
    let resendAfterSeconds: Double?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        status = c.lenient(.init("status"))?.stringValue ?? ""
        email = c.lenient(.init("email"))?.stringValue
        resendAfterSeconds = c.lenient(.init("resendAfterSeconds"))?.doubleValue
    }
}

struct AccountDecisionBody: Encodable {
    let transactionId: String, bindingToken: String, stepId: String
    let choice: String, email: String?, password: String?

    init(_ pending: PendingLogin, decision: AccountDecision) {
        transactionId = pending.transactionId; bindingToken = pending.bindingToken; stepId = pending.stepId
        switch decision {
        case .link(let email, let password):
            choice = "link"; self.email = email.trimmingCharacters(in: .whitespacesAndNewlines); self.password = password
        case .register:
            choice = "register"; email = nil; password = nil
        }
    }
}

/// `POST /api/auth/start` for `sms` and `apple`.
struct LoginStep: Decodable, Sendable {
    let transactionId: String, bindingToken: String, stepId: String
    /// `sms_otp` or `apple_id_token`.
    let challenge: String
    let expiresAt: Double
    let resendAfterSeconds: Double?
    let nonce: String?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        guard let t = c.lenient(.init("transactionId"))?.stringValue, let b = c.lenient(.init("bindingToken"))?.stringValue, let s = c.lenient(.init("stepId"))?.stringValue
        else { throw DecodingError.dataCorrupted(.init(codingPath: [], debugDescription: "Incomplete login transaction")) }
        transactionId = t; bindingToken = b; stepId = s
        challenge = c.lenient(.init("challenge"))?.stringValue ?? ""
        expiresAt = c.lenient(.init("expiresAt"))?.doubleValue ?? 0
        resendAfterSeconds = c.lenient(.init("resendAfterSeconds"))?.doubleValue
        nonce = c.lenient(.init("nonce"))?.stringValue
    }
}

/// `POST /api/auth/start` for `browser`.
struct BrowserStart: Decodable, Sendable {
    let transactionId: String, bindingToken: String, authorizeUrl: String
    let expiresAt: Double
    let pollIntervalSeconds: Double

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        guard let t = c.lenient(.init("transactionId"))?.stringValue, let b = c.lenient(.init("bindingToken"))?.stringValue, let u = c.lenient(.init("authorizeUrl"))?.stringValue
        else { throw DecodingError.dataCorrupted(.init(codingPath: [], debugDescription: "Incomplete browser login")) }
        transactionId = t; bindingToken = b; authorizeUrl = u
        expiresAt = c.lenient(.init("expiresAt"))?.doubleValue ?? 0
        pollIntervalSeconds = c.lenient(.init("pollIntervalSeconds"))?.doubleValue ?? 2
    }
}

/// `POST /api/auth/start` with a `method`. Nil fields are left out.
struct MethodStartBody: Encodable {
    let method: String
    var provider: String? = nil
    var account: String? = nil
    let name: String
    let clientInstanceId: String?
    var appReturn: Bool? = nil
}

/// `POST /api/auth/respond` with an SMS code.
struct SMSRespondBody: Encodable {
    let transactionId: String, bindingToken: String, stepId: String, code: String
    init(_ pending: PendingLogin, code: String) {
        transactionId = pending.transactionId; bindingToken = pending.bindingToken; stepId = pending.stepId; self.code = code
    }
}

/// `POST /api/auth/respond` with the Apple ID credential. Nil fields are left out.
struct AppleRespondBody: Encodable {
    let transactionId: String, bindingToken: String, stepId: String
    let identityToken: String
    let authorizationCode: String?
    let givenName: String?, familyName: String?
    init(_ pending: PendingLogin, credential: AppleIDCredential) {
        transactionId = pending.transactionId; bindingToken = pending.bindingToken; stepId = pending.stepId
        identityToken = credential.identityToken; authorizationCode = credential.authorizationCode
        givenName = credential.givenName?.nonEmpty; familyName = credential.familyName?.nonEmpty
    }
}

/// `POST /api/auth/poll`.
struct PollBody: Encodable { let transactionId: String; let bindingToken: String }

/// `POST /api/account/delete`.
struct AccountDeleteBody: Encodable { let confirm = "DELETE" }
