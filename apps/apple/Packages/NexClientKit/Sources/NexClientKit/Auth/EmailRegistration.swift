import Foundation
import Observation

/// A single visit to the registration form. Never serialized or used to create a session.
@MainActor @Observable
public final class EmailRegistration {
    public enum Action: Sendable { case sendCode, createAccount }

    public var displayName = ""
    public var email = "" {
        didSet {
            if address != oldValue.trimmingCharacters(in: .whitespacesAndNewlines) {
                cancelRequest()
                code = ""
                resendAt = nil
                error = nil
            }
        }
    }
    public var code = ""
    public var password = ""
    public var invite = ""
    public private(set) var requiresInvite = false
    public private(set) var resendAt: Date?
    public private(set) var error: String?
    public private(set) var pending: Action?
    @ObservationIgnored private var request: Task<Void, Never>?

    private var address: String { email.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var name: String { displayName.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var invitation: String? { requiresInvite ? invite.trimmingCharacters(in: .whitespacesAndNewlines) : nil }

    public func resendWait(at date: Date = Date()) -> Int {
        guard let resendAt else { return 0 }
        return max(0, Int(resendAt.timeIntervalSince(date).rounded(.up)))
    }

    private func validationError(_ action: Action) -> String? {
        if action == .createAccount {
            if name.isEmpty { return "请输入昵称" }
            if name.unicodeScalars.count > 80 { return "昵称不能超过 80 个字符" }
        }
        guard address.utf16.count <= 254,
              address.range(of: #"^[^\s@]+@(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z]{2,63}$"#, options: .regularExpression) != nil
        else { return "请输入有效的邮箱地址" }
        if invitation == "" { return "请输入邀请码" }
        if action == .createAccount {
            if !AppModel.isValidSMSCode(code) { return "请输入 6 位邮箱验证码" }
            if password.unicodeScalars.count < 8 { return "密码至少 8 个字符" }
            if password.utf8.count > 128 { return "密码过长，请缩短后重试" }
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
        displayName = ""; email = ""; code = ""; password = ""; invite = ""
        requiresInvite = false; resendAt = nil; error = nil
    }

    func perform(_ action: Action, service: LoginService, origin: String,
                 registered: @escaping @MainActor (String) -> Void) -> Task<Void, Never>? {
        guard pending == nil, action != .sendCode || resendWait() == 0 else { return nil }
        error = validationError(action)
        guard error == nil else { return nil }
        pending = action
        let email = address
        let body = RegistrationBody(email: email, invite: invitation,
                                    displayName: action == .createAccount ? name : nil,
                                    code: action == .createAccount ? code : nil,
                                    password: action == .createAccount ? password : nil)
        request = Task {
            // A cancelled attempt must never clear the next attempt's busy state or countdown.
            do {
                try await service.register(origin: origin, action: action, body: body)
                guard !Task.isCancelled else { return }
                request = nil; pending = nil
                if action == .sendCode {
                    code = ""
                    resendAt = Date().addingTimeInterval(60)
                } else {
                    registered(email)
                }
            } catch {
                guard !Task.isCancelled else { return }
                request = nil; pending = nil
                let failure = CoreError.wrap(error)
                if failure.status == 409, failure.code == "invite_required" {
                    requiresInvite = true
                    self.error = body.invite == nil ? "请输入邀请码" : "请检查邀请码后重试"
                } else if failure.status == 401, failure.message == CoreError.statusText(401) {
                    self.error = "邮箱验证码错误或已过期"
                } else if !failure.isCancellation {
                    self.error = failure.message
                }
            }
        }
        return request
    }
}

/// JSONEncoder omits nil values, including invite until the Core explicitly asks for it.
struct RegistrationBody: Encodable, Sendable {
    let email: String
    let invite: String?
    let displayName: String?
    let code: String?
    let password: String?
}

struct RegistrationReply: Decodable {
    let status: String
}
