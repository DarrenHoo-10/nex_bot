import Foundation
import Security
#if os(macOS)
import LocalAuthentication
#endif

/// The persisted login record. The password is never stored.
public struct StoredCredential: Codable, Sendable, Equatable {
    public var origin: String
    public var name: String
    public var token: String
    public var coreId: String
    public var sessionId: String
    /// Epoch milliseconds.
    public var expiresAt: Double
    public init(origin: String, name: String, token: String, coreId: String, sessionId: String, expiresAt: Double) {
        self.origin = origin; self.name = name; self.token = token; self.coreId = coreId; self.sessionId = sessionId; self.expiresAt = expiresAt
    }
}

/// Storage for one login record (one profile).
public protocol CredentialStore: Sendable {
    func clientInstanceId() throws -> String?
    func load() throws -> StoredCredential?
    func save(_ credential: StoredCredential) throws
    func delete() throws
}

public extension CredentialStore {
    func clientInstanceId() throws -> String? { nil }
}

public struct KeychainError: Error, LocalizedError, Sendable {
    public let status: OSStatus
    public var errorDescription: String? { "钥匙串错误 (\(status))" }
}

/// Keychain generic password: service `com.nexbot.client`, account = profile or `default`.
/// Uses the legacy login keychain on macOS, so unsigned builds work without entitlements.
public struct KeychainCredentialStore: CredentialStore {
    public static let service = "com.nexbot.client"
    public let account: String

    public init(profile: String? = nil) { account = (profile?.isEmpty ?? true) ? "default" : profile! }

    private var query: [String: Any] {
        Self.genericPasswordQuery(service: Self.service, account: account)
    }

    public func load() throws -> StoredCredential? {
        guard let data = try Self.readGenericPassword(service: Self.service, account: account) else { return nil }
        return try? JSONDecoder().decode(StoredCredential.self, from: data)
    }

    /// Stable per-profile installation UUID for deduplicating sessions on Core.
    /// Stored in UserDefaults (non-secret) so macOS never shows an extra Keychain prompt for it.
    public func clientInstanceId() throws -> String? {
        let defaults = UserDefaults.standard
        let key = Self.service + ".installation." + account
        if let existing = defaults.string(forKey: key), UUID(uuidString: existing) != nil {
            return existing
        }
        // Keep the id an older build stored in the Keychain: Core recognises the computer by it,
        // and a fresh one would register this machine as a second device.
        let legacyQuery = Self.genericPasswordQuery(service: Self.service + ".installation", account: account)
        let id = Self.silentLegacyInstallationId(legacyQuery) ?? UUID().uuidString
        defaults.set(id, forKey: key)
        #if os(macOS)
        // Best-effort cleanup of the legacy Keychain installation entry (deleting does not prompt).
        _ = SecItemDelete(legacyQuery as CFDictionary)
        #endif
        return id
    }

    /// Reads the legacy installation UUID without ever showing a Keychain prompt.
    private static func silentLegacyInstallationId(_ query: [String: Any]) -> String? {
        var read = query
        read[kSecReturnData as String] = true
        read[kSecMatchLimit as String] = kSecMatchLimitOne
        #if os(macOS)
        let context = LAContext()
        context.interactionNotAllowed = true
        read[kSecUseAuthenticationContext as String] = context
        #endif
        var result: CFTypeRef?
        guard SecItemCopyMatching(read as CFDictionary, &result) == errSecSuccess,
              let data = result as? Data,
              let id = String(data: data, encoding: .utf8),
              UUID(uuidString: id) != nil else { return nil }
        return id
    }

    public func save(_ credential: StoredCredential) throws {
        try Self.writeGenericPassword(JSONEncoder().encode(credential), service: Self.service, account: account)
    }

    public func delete() throws {
        let status = SecItemDelete(query as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else { throw KeychainError(status: status) }
        #if os(macOS)
        UserDefaults.standard.removeObject(forKey: Self.aclStampKey(service: Self.service, account: account))
        #endif
    }

    /// Reads a generic password item. On macOS, detects items whose legacy login-keychain ACL
    /// belonged to an older signature (e.g. an ad-hoc build) and re-adds the same bytes once
    /// under the current Team-signed designated requirement so future launches never re-prompt.
    public static func readGenericPassword(service: String, account: String) throws -> Data? {
        let query = genericPasswordQuery(service: service, account: account)
        #if os(macOS)
        let silentContext = LAContext()
        silentContext.interactionNotAllowed = true
        var silentQuery = query
        silentQuery[kSecReturnData as String] = true
        silentQuery[kSecMatchLimit as String] = kSecMatchLimitOne
        silentQuery[kSecUseAuthenticationContext as String] = silentContext
        var result: CFTypeRef?
        var status = SecItemCopyMatching(silentQuery as CFDictionary, &result)
        var neededInteractiveAuth = false
        if status == errSecInteractionNotAllowed || status == errSecAuthFailed {
            neededInteractiveAuth = true
            result = nil
            var interactiveQuery = query
            interactiveQuery[kSecReturnData as String] = true
            interactiveQuery[kSecMatchLimit as String] = kSecMatchLimitOne
            status = SecItemCopyMatching(interactiveQuery as CFDictionary, &result)
        }
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else { throw KeychainError(status: status) }
        let stamp = stableSigningStamp()
        let stampKey = aclStampKey(service: service, account: account)
        let needsTeamRebind = stamp != nil && UserDefaults.standard.string(forKey: stampKey) != stamp
        if (neededInteractiveAuth || needsTeamRebind), !data.isEmpty {
            try? writeGenericPassword(data, service: service, account: account)
        }
        return data
        #else
        var readQuery = query
        readQuery[kSecReturnData as String] = true
        readQuery[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(readQuery as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else { throw KeychainError(status: status) }
        return data
        #endif
    }

    /// Writes a generic password item. On macOS, replaces via delete + add rather than `SecItemUpdate`
    /// because `SecItemUpdate` retains stale ACLs from older ad-hoc signatures.
    public static func writeGenericPassword(_ data: Data, service: String, account: String) throws {
        let query = genericPasswordQuery(service: service, account: account)
        #if os(macOS)
        let deleted = SecItemDelete(query as CFDictionary)
        guard deleted == errSecSuccess || deleted == errSecItemNotFound else { throw KeychainError(status: deleted) }
        var add = query
        add[kSecValueData as String] = data
        add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        let status = SecItemAdd(add as CFDictionary, nil)
        guard status == errSecSuccess else { throw KeychainError(status: status) }
        if let stamp = stableSigningStamp() {
            UserDefaults.standard.set(stamp, forKey: aclStampKey(service: service, account: account))
        }
        #else
        let update = SecItemUpdate(query as CFDictionary, [kSecValueData as String: data] as CFDictionary)
        if update == errSecSuccess { return }
        guard update == errSecItemNotFound else { throw KeychainError(status: update) }
        var add = query
        add[kSecValueData as String] = data
        add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        let status = SecItemAdd(add as CFDictionary, nil)
        guard status == errSecSuccess else { throw KeychainError(status: status) }
        #endif
    }

    private static func genericPasswordQuery(service: String, account: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: account]
    }

    #if os(macOS)
    private static func aclStampKey(service: String, account: String) -> String {
        "com.nexbot.keychain.acl.v1.\(service).\(account)"
    }

    /// Returns `<bundleIdentifier>:<teamIdentifier>` when the running binary has an Apple Team signature
    /// (Developer ID / Apple Development), or `nil` for ad-hoc / unsigned builds.
    private static func stableSigningStamp() -> String? {
        var code: SecCode?
        guard SecCodeCopySelf(SecCSFlags(), &code) == errSecSuccess, let code else { return nil }
        var staticCode: SecStaticCode?
        guard SecCodeCopyStaticCode(code, SecCSFlags(), &staticCode) == errSecSuccess, let staticCode else { return nil }
        var info: CFDictionary?
        guard SecCodeCopySigningInformation(staticCode, SecCSFlags(rawValue: UInt32(kSecCSSigningInformation)), &info) == errSecSuccess,
              let dict = info as? [String: Any],
              let teamID = dict[kSecCodeInfoTeamIdentifier as String] as? String, !teamID.isEmpty,
              let identifier = dict[kSecCodeInfoIdentifier as String] as? String, !identifier.isEmpty
        else { return nil }
        return "\(identifier):\(teamID)"
    }
    #endif
}

/// Volatile store for tests and previews.
public final class InMemoryCredentialStore: CredentialStore, @unchecked Sendable {
    private let lock = NSLock()
    private var value: StoredCredential?
    public init(_ value: StoredCredential? = nil) { self.value = value }
    public func load() throws -> StoredCredential? { lock.withLock { value } }
    public func save(_ credential: StoredCredential) throws { lock.withLock { value = credential } }
    public func delete() throws { lock.withLock { value = nil } }
}
