import Foundation

public enum CliAccountStatus: String, Codable, Sendable, Hashable {
    case ok, unauth, missing, conflict, unknown
}

public enum CliAuthMethod: String, Codable, Sendable, Hashable {
    case device, browser, oauth, apikey
}

public enum CliAuthFlowPhase: String, Codable, Sendable, Hashable {
    case starting
    case deviceCode = "device_code"
    case browser
    case codeInput = "code_input"
    case submitting
    case succeeded
    case failed
    case cancelled
}

public struct CliAccountWeeklyWindow: Sendable, Hashable, Codable {
    public var provider: String?
    public var usedPercent: Double
    public var resetsAt: Int?
    public var observedAt: Int

    public init(provider: String? = nil, usedPercent: Double, resetsAt: Int? = nil, observedAt: Int) {
        self.provider = provider
        self.usedPercent = usedPercent
        self.resetsAt = resetsAt
        self.observedAt = observedAt
    }

    public var isFresh: Bool {
        let nowMs = Int(Date().timeIntervalSince1970 * 1000)
        let age = nowMs - observedAt
        return age >= -5 * 60 * 1000 && age < 30 * 60 * 1000
    }
}

/// An API configuration as other devices see it. The key itself stays on the computer that runs it.
public struct CliAccountApi: Sendable, Hashable, Codable {
    public var baseUrl: String
    public var keyHint: String
    public var model: String?

    public init(baseUrl: String, keyHint: String = "", model: String? = nil) {
        self.baseUrl = baseUrl
        self.keyHint = keyHint
        self.model = model
    }

    public var host: String {
        guard let url = URL(string: baseUrl), let host = url.host() else { return baseUrl }
        return url.port.map { "\(host):\($0)" } ?? host
    }

    public var summary: String {
        [host, model].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
    }
}

/// One shell alias or function on the computer that starts a CLI with its own endpoint and key.
public struct CliShellImport: Sendable, Hashable, Identifiable, Decodable {
    public var id: String
    public var name: String
    public var engine: CliEngine
    public var baseUrl: String
    public var keyHint: String
    public var model: String?
    public var added: Bool

    public var api: CliAccountApi { .init(baseUrl: baseUrl, keyHint: keyHint, model: model) }
}

public struct CliAccountView: Sendable, Hashable, Identifiable, Codable {
    public var id: String
    public var deviceId: String?
    public var engine: CliEngine
    public var name: String
    public var builtIn: Bool
    public var isDefault: Bool
    public var sharedHome: Bool
    public var continuationKey: String
    public var dirLabel: String
    public var status: CliAccountStatus
    public var statusDetail: String?
    public var weekly: [CliAccountWeeklyWindow]?
    /// Set when this account is an endpoint and key rather than a sign-in.
    public var api: CliAccountApi?
    /// An AGY account backed by a remote account pool.
    public var agyPool: CliAgyPool?
    /// Lead agents may pick this account for their workers.
    public var team: Bool?

    public init(
        id: String,
        deviceId: String? = nil,
        engine: CliEngine,
        name: String,
        builtIn: Bool = false,
        isDefault: Bool = false,
        sharedHome: Bool = false,
        continuationKey: String = "",
        dirLabel: String = "",
        status: CliAccountStatus = .unknown,
        statusDetail: String? = nil,
        weekly: [CliAccountWeeklyWindow]? = nil,
        api: CliAccountApi? = nil,
        agyPool: CliAgyPool? = nil,
        team: Bool? = nil
    ) {
        self.id = id
        self.deviceId = deviceId
        self.engine = engine
        self.name = name
        self.builtIn = builtIn
        self.isDefault = isDefault
        self.sharedHome = sharedHome
        self.continuationKey = continuationKey
        self.dirLabel = dirLabel
        self.status = status
        self.statusDetail = statusDetail
        self.weekly = weekly
        self.api = api
        self.agyPool = agyPool
        self.team = team
    }
}

public struct CliAuthFlowView: Sendable, Hashable, Identifiable, Codable {
    public var flowId: String
    public var deviceId: String?
    public var accountId: String
    public var engine: CliEngine
    public var method: CliAuthMethod
    public var phase: CliAuthFlowPhase
    public var url: String?
    public var userCode: String?
    public var error: String?
    public var errorCode: String?
    public var expiresAt: Int?
    public var updatedAt: Int
    public var id: String { flowId }

    public var isTerminal: Bool {
        phase == .succeeded || phase == .failed || phase == .cancelled
    }
}

public struct CliAccountApiInput: Sendable, Encodable {
    public var baseUrl: String
    /// Nil keeps the saved key.
    public var key: String?
    public var model: String

    public init(baseUrl: String, key: String? = nil, model: String = "") {
        self.baseUrl = baseUrl
        self.key = key
        self.model = model
    }
}

public struct CliAccountUpsertInput: Sendable, Encodable {
    public var id: String?
    public var engine: CliEngine
    public var name: String
    public var sharedHome: Bool?
    public var configDir: String?
    public var mainDir: String?
    public var api: CliAccountApiInput?
    public var agyPool: CliAgyPoolInput?
    public var team: Bool?

    public init(id: String? = nil, engine: CliEngine, name: String, sharedHome: Bool? = nil, configDir: String? = nil, mainDir: String? = nil,
                api: CliAccountApiInput? = nil, agyPool: CliAgyPoolInput? = nil, team: Bool? = nil) {
        self.id = id
        self.engine = engine
        self.name = name
        self.sharedHome = sharedHome
        self.configDir = configDir
        self.mainDir = mainDir
        self.api = api
        self.agyPool = agyPool
        self.team = team
    }
}

public struct CliSwitchAccountResult: Sendable, Decodable {
    public var mode: String
    public var session: CliWorkbenchSession
}
