import Foundation
import Observation

/// Step 2b (create account) draft created after `POST /api/auth/email/continue` answers `"register"`.
@MainActor @Observable
public final class EmailRegistration {
    public enum Action: Sendable { case sendCode, createAccount }

    public let email: String
    public var code = ""
    public var password = ""
    public var passwordConfirm = ""
    public private(set) var resendAt: Date?
    public private(set) var error: String?
    public private(set) var pending: Action?
    @ObservationIgnored private var request: Task<Void, Never>?

    public init(email: String, resendAfterSeconds: Double = 60, sentAt: Date = Date()) {
        self.email = email.trimmingCharacters(in: .whitespacesAndNewlines)
        self.resendAt = resendAfterSeconds > 0 ? sentAt.addingTimeInterval(resendAfterSeconds) : nil
    }

    public static func isValidEmail(_ value: String) -> Bool {
        let address = value.trimmingCharacters(in: .whitespacesAndNewlines)
        return address.utf16.count <= 254 &&
            address.range(of: #"^[^\s@]+@(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z]{2,63}$"#, options: .regularExpression) != nil
    }

    public func resendWait(at date: Date = Date()) -> Int {
        guard let resendAt else { return 0 }
        return max(0, Int(resendAt.timeIntervalSince(date).rounded(.up)))
    }

    public func clearError() {
        if error != nil { error = nil }
    }

    private func validationError(_ action: Action) -> String? {
        guard Self.isValidEmail(email) else { return "请输入有效的邮箱地址" }
        if action == .createAccount {
            if !AppModel.isValidSMSCode(code) { return "请输入 6 位邮箱验证码" }
            if password.unicodeScalars.count < 8 { return "密码至少 8 个字符" }
            if password.utf8.count > 128 { return "密码过长，请缩短后重试" }
            if password != passwordConfirm { return "两次输入的密码不一致" }
        }
        return nil
    }

    private func cancelRequest() {
        request?.cancel()
        request = nil
        pending = nil
    }

    func clear() {
        cancelRequest()
        code = ""
        password = ""
        passwordConfirm = ""
        resendAt = nil
        error = nil
    }

    func perform(
        _ action: Action,
        service: LoginService,
        origin: String,
        name: String,
        completed: @escaping @MainActor (RegistrationOutcome) -> Void
    ) -> Task<Void, Never>? {
        guard pending == nil, action != .sendCode || resendWait() == 0 else { return nil }
        error = validationError(action)
        guard error == nil else { return nil }
        pending = action
        let targetEmail = email
        let enteredCode = code
        let secret = password
        let secretConfirm = passwordConfirm
        request = Task {
            // A cancelled attempt must never clear the next attempt's busy state or countdown.
            do {
                if action == .sendCode {
                    let wait = try await service.sendRegistrationCode(origin: origin, email: targetEmail)
                    guard !Task.isCancelled else { return }
                    request = nil; pending = nil
                    code = ""
                    resendAt = Date().addingTimeInterval(wait)
                } else {
                    let outcome = try await service.registerAccount(
                        origin: origin,
                        name: name,
                        email: targetEmail,
                        code: enteredCode,
                        password: secret,
                        passwordConfirm: secretConfirm
                    )
                    guard !Task.isCancelled else { return }
                    request = nil; pending = nil
                    completed(outcome)
                }
            } catch {
                guard !Task.isCancelled else { return }
                request = nil; pending = nil
                let failure = CoreError.wrap(error)
                if failure.status == 401, failure.message == CoreError.statusText(401) {
                    self.error = "邮箱验证码错误或已过期"
                } else if !failure.isCancellation {
                    self.error = failure.message
                }
            }
        }
        return request
    }
}

struct RegisterCodeBody: Encodable, Sendable {
    let email: String
}

struct RegisterCodeReply: Decodable, Sendable {
    let status: String
    let resendAfterSeconds: Double?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        status = c.lenient(.init("status"))?.stringValue ?? ""
        resendAfterSeconds = c.lenient(.init("resendAfterSeconds"))?.doubleValue
    }
}

struct RegisterAccountBody: Encodable, Sendable {
    let email: String
    let code: String
    let password: String
    let passwordConfirm: String
    let autoLogin: Bool
    let name: String
    let clientInstanceId: String?
}

struct RegistrationReply: Decodable, Sendable {
    let status: String
    let token: String?
    let sessionId: String?
    let expiresAt: Double?
    let coreId: String?
    let needsNickname: Bool?
    let suggestedNickname: String?
    let autoLoginFailed: Bool?

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: AnyKey.self)
        status = c.lenient(.init("status"))?.stringValue ?? ""
        token = c.lenient(.init("token"))?.stringValue
        sessionId = c.lenient(.init("sessionId"))?.stringValue
        expiresAt = c.lenient(.init("expiresAt"))?.doubleValue
        coreId = c.lenient(.init("coreId"))?.stringValue
        needsNickname = c.lenient(.init("needsNickname"))?.boolValue
        suggestedNickname = c.lenient(.init("suggestedNickname"))?.stringValue
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .flatMap { $0.isEmpty ? nil : $0 }
        autoLoginFailed = c.lenient(.init("autoLoginFailed"))?.boolValue
    }
}
