import Foundation
import CryptoKit
import ImageIO

// HTTP side of Agent mode, on the existing CoreClient transport (Bearer auth, no redirects). Failures are `CoreError`s whose
// `code` is Core's machine-readable code; `CliErrorText.text(for:)` turns one into the line to show.

private struct CliKeyBody: Encodable { let key: String }
/// Where a branch ends: the reply it was made from and that reply's turn (as items carry it). Only for computers that
/// list the `forkAt` feature; without it a branch carries the whole session.
public struct CliForkPoint: Encodable, Sendable, Hashable {
    public let itemId: String
    public let turnId: String?
    public init(itemId: String, turnId: String? = nil) { self.itemId = itemId; self.turnId = turnId }
}

public struct CliContinueResult: Sendable, Decodable {
    public let key: CliSessionKey
    public let pendingHandoff: Bool?

    public init(key: CliSessionKey, pendingHandoff: Bool? = nil) {
        self.key = key
        self.pendingHandoff = pendingHandoff
    }
}

public struct CliMaterializeResult: Sendable, Decodable {
    public let key: CliSessionKey
    public let permissions: CliPermissionMode?

    public init(key: CliSessionKey, permissions: CliPermissionMode? = nil) {
        self.key = key
        self.permissions = permissions
    }
}

private struct CliContinueBody: Encodable { let key: String; let effort: String?; let model: String?; var permissions: String? = nil; var accountId: String? = nil }
private struct CliStartBody: Encodable {
    let deviceId: String; let engine: String; let cwd: String
    var accountId: String? = nil
    var branch: String? = nil
    /// what happens to uncommitted changes when that switch hits a dirty tree: discard, or carry them over
    var branchDirty: String? = nil
    /// create `branch` via `git switch -c` inside `cwd` when it does not exist yet
    var branchCreate: Bool? = nil
    var worktreeBranch: String? = nil; var worktreeBaseBranch: String? = nil; var worktreeName: String? = nil
    var requestId: String? = nil; var model: String? = nil; var effort: String? = nil; var createDir: Bool? = nil
    var permissions: String? = nil
    var parentId: String? = nil
    var forkFrom: String? = nil
    var forkAt: CliForkPoint? = nil
}
private struct CliSendBody: Encodable {
    let key: String; let text: String
    var delivery: String? = nil; var clientMessageId: String? = nil; var requestId: String? = nil
    var questionId: String? = nil
    var interruptWaiting: Bool? = nil
    var revisesMessageId: String? = nil
    var claudeSettings: CliClaudeSettings? = nil
    var pasteRanges: [CliPasteRange]? = nil
}
private struct CliImageResult: Decodable, Sendable { let path: String }
private struct CliHideBody: Encodable { let key: String; let hidden: Bool }
private struct CliHideManyBody: Encodable { let keys: [String]; let hidden: Bool }
private struct CliAnswerBody: Encodable { let id: String; let decision: CliDecision; let answers: [String: String]?; var always: Bool? = nil }
private struct CliForkBody: Encodable { let key: String; let botId: String; let itemId: String? }
private struct CliSupervisionBody: Encodable { let settings: Settings
    struct Settings: Encodable { let transientRetry: Bool?; let usageLimit: Bool?; let wakeup: Bool?; let triage: Bool?; let decide: Bool?; let wake: Bool? }
}

public struct CliTranslationSelection: Codable, Sendable, Equatable {
    public let connectionId: String
    public let model: String

    public init(connectionId: String, model: String) {
        self.connectionId = connectionId; self.model = model
    }
}

public struct AutoApprovalSettings: Decodable, Sendable {
    public let enabled: Bool
    public let selection: CliTranslationSelection?
    public let available: Bool
    public let script: String
    public let defaultScript: String
    public let version: Int
    public var rules: String { script.isEmpty ? defaultScript : script }
}

public struct AutoApprovalRecord: Decodable, Identifiable, Sendable {
    public let id: Int
    public let createdAt: Int
    public let source: String
    public let tool: String
    public let summary: String
    public let model: String
    public let version: Int
    public let decision: String
    public let reason: String
    public let elapsedMs: Int
}

public struct CliTranslationSettings: Decodable, Sendable, Equatable {
    public let selection: CliTranslationSelection?
    public let available: Bool
    public let version: Int
    public let auto: Bool

    public init(selection: CliTranslationSelection?, available: Bool, version: Int, auto: Bool = false) {
        self.selection = selection
        self.available = available
        self.version = version
        self.auto = auto
    }

    enum CodingKeys: String, CodingKey { case selection, available, version, auto }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        selection = try c.decodeIfPresent(CliTranslationSelection.self, forKey: .selection)
        available = try c.decode(Bool.self, forKey: .available)
        version = try c.decode(Int.self, forKey: .version)
        auto = (try? c.decodeIfPresent(Bool.self, forKey: .auto)) == true
    }
}

public struct CliDispatchTarget: Codable, Sendable, Equatable {
    public var deviceId: String?
    public var engine: CliEngine?
    public var model: String
    public var effort: String

    public init(deviceId: String? = nil, engine: CliEngine? = nil, model: String = "", effort: String = "") {
        self.deviceId = deviceId
        self.engine = engine
        self.model = model
        self.effort = effort
    }

    public static let empty = CliDispatchTarget()
    public var isEmpty: Bool { deviceId == nil && engine == nil && model.isEmpty && effort.isEmpty }

    enum CodingKeys: String, CodingKey { case deviceId, engine, model, effort }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let rawDev = (try? c.decodeIfPresent(String.self, forKey: .deviceId))?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        deviceId = rawDev.isEmpty ? nil : rawDev
        engine = try? c.decodeIfPresent(CliEngine.self, forKey: .engine)
        model = (try? c.decodeIfPresent(String.self, forKey: .model)) ?? ""
        effort = (try? c.decodeIfPresent(String.self, forKey: .effort)) ?? ""
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(deviceId, forKey: .deviceId)
        try c.encode(engine, forKey: .engine)
        try c.encode(model, forKey: .model)
        try c.encode(effort, forKey: .effort)
    }
}

/// Who a Bot puts on one part of the work when it takes several Agents.
public struct CliTeamRole: Codable, Sendable, Equatable, Identifiable {
    public var role: String
    public var engine: CliEngine
    public var model: String
    public var effort: String
    public var id: String { role }

    public init(role: String, engine: CliEngine, model: String = "", effort: String = "") {
        self.role = role
        self.engine = engine
        self.model = model
        self.effort = effort
    }

    public static let limit = 6
    public static let engines: [CliEngine] = [.claude, .codex, .agy, .pi]
    public static let usual = [CliTeamRole(role: "把关", engine: .claude), .init(role: "实现", engine: .agy), .init(role: "审查", engine: .codex)]
}

public struct CliDispatchConfig: Codable, Sendable, Equatable {
    public var primary: CliDispatchTarget
    public var fallback: CliDispatchTarget?
    /// Read only here: Core keeps the roles when a saved config leaves them out. `saveBotTeam` changes them.
    public var team: [CliTeamRole] = []

    public init(primary: CliDispatchTarget = .empty, fallback: CliDispatchTarget? = nil) {
        self.primary = primary
        self.fallback = fallback
    }

    public static let empty = CliDispatchConfig()
    public var isEmpty: Bool { primary.isEmpty && (fallback?.isEmpty ?? true) }

    enum CodingKeys: String, CodingKey { case primary, fallback, team }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        team = (try? c.decodeIfPresent([CliTeamRole].self, forKey: .team)) ?? []
        if c.contains(.primary) || c.contains(.fallback) {
            primary = (try? c.decodeIfPresent(CliDispatchTarget.self, forKey: .primary)) ?? .empty
            let rawFb = try? c.decodeIfPresent(CliDispatchTarget.self, forKey: .fallback)
            fallback = (rawFb?.engine != nil) ? rawFb : nil
        } else {
            primary = (try? CliDispatchTarget(from: decoder)) ?? .empty
            fallback = nil
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(primary, forKey: .primary)
        try c.encode(fallback, forKey: .fallback)
    }
}

public struct CliDispatchDefaults: Codable, Sendable, Equatable {
    public var global: CliDispatchConfig
    public var bots: [String: CliDispatchConfig]

    public init(global: CliDispatchConfig = .empty, bots: [String: CliDispatchConfig] = [:]) {
        self.global = global
        self.bots = bots
    }

    public static let empty = CliDispatchDefaults()
}

extension CoreClient {
    public func cliTranslationSettings(summary: Bool = false) async throws -> CliTranslationSettings {
        try await get(Self.cliBase + (summary ? "/summary-settings" : "/translation-settings"))
    }

    public func autoApprovalSettings() async throws -> AutoApprovalSettings {
        try await get(Self.cliBase + "/auto-approval")
    }

    public func autoApprovalHistory() async throws -> [AutoApprovalRecord] {
        try await get(Self.cliBase + "/auto-approval/history")
    }

    public func saveAutoApproval(enabled: Bool, selection: CliTranslationSelection?, script: String, version: Int) async throws -> AutoApprovalSettings {
        struct Body: Encodable {
            let enabled: Bool
            let selection: CliTranslationSelection?
            let script: String
            let version: Int
            enum CodingKeys: String, CodingKey { case enabled, selection, script, version }
            func encode(to encoder: Encoder) throws {
                var c = encoder.container(keyedBy: CodingKeys.self)
                try c.encode(enabled, forKey: .enabled)
                try c.encode(selection, forKey: .selection)
                try c.encode(script, forKey: .script)
                try c.encode(version, forKey: .version)
            }
        }
        let body = Body(enabled: enabled, selection: selection, script: script, version: version)
        return try await send(request(Self.cliBase + "/auto-approval", query: [], body: JSONEncoder().encode(body), method: "PUT"), as: AutoApprovalSettings.self)
    }

    public func cliDispatchDefaults() async throws -> CliDispatchDefaults {
        try await get(Self.cliBase + "/dispatch-defaults")
    }

    public func saveGlobalCliDispatchDefaults(_ config: CliDispatchConfig?) async throws -> CliDispatchDefaults {
        struct Body: Encodable {
            let global: CliDispatchConfig?
            enum CodingKeys: String, CodingKey { case global }
            func encode(to encoder: Encoder) throws {
                var c = encoder.container(keyedBy: CodingKeys.self)
                try c.encode(global, forKey: .global)
            }
        }
        return try await send(request(Self.cliBase + "/dispatch-defaults", query: [], body: JSONEncoder().encode(Body(global: config)), method: "PUT"), as: CliDispatchDefaults.self)
    }

    public func saveBotCliDispatchDefaults(botID: String, config: CliDispatchConfig?) async throws -> CliDispatchDefaults {
        struct Body: Encodable {
            let botId: String
            let config: CliDispatchConfig?
            enum CodingKeys: String, CodingKey { case botId, config }
            func encode(to encoder: Encoder) throws {
                var c = encoder.container(keyedBy: CodingKeys.self)
                try c.encode(botId, forKey: .botId)
                try c.encode(config, forKey: .config)
            }
        }
        return try await send(request(Self.cliBase + "/dispatch-defaults", query: [], body: JSONEncoder().encode(Body(botId: botID, config: config)), method: "PUT"), as: CliDispatchDefaults.self)
    }

    /// Changes only the roles; the Bot's device and Harness stay as they are.
    public func saveBotTeam(botID: String, team: [CliTeamRole]) async throws -> CliDispatchDefaults {
        struct Body: Encodable {
            struct Config: Encodable { let team: [CliTeamRole] }
            let botId: String
            let config: Config
        }
        return try await send(request(Self.cliBase + "/dispatch-defaults", query: [], body: JSONEncoder().encode(Body(botId: botID, config: .init(team: team))), method: "PUT"), as: CliDispatchDefaults.self)
    }

    public func saveCliTranslationSettings(_ selection: CliTranslationSelection?, version: Int, summary: Bool = false) async throws -> CliTranslationSettings {
        struct Body: Encodable {
            let selection: CliTranslationSelection?
            let version: Int
            enum CodingKeys: String, CodingKey { case selection, version }

            func encode(to encoder: Encoder) throws {
                var values = encoder.container(keyedBy: CodingKeys.self)
                try values.encode(selection, forKey: .selection)
                try values.encode(version, forKey: .version)
            }
        }
        let body = Body(selection: selection, version: version)
        if summary {
            return try await send(request(Self.cliBase + "/summary-settings", query: [], body: JSONEncoder().encode(body), method: "PUT"), as: CliTranslationSettings.self)
        }
        return try await post(Self.cliBase + "/translation-settings", body: body)
    }

    public func sessionSummary(key: CliSessionKey) async throws -> CliSessionSummary? {
        struct Response: Decodable, Sendable { let summary: CliSessionSummary? }
        let response: Response = try await get(Self.cliBase + "/session-summary", query: [("key", key)])
        return response.summary
    }

    static let cliBase = "/api/cli-agents"
    /// Core refuses a message over this many UTF-8 bytes.
    public static let cliMaxSendBytes = 32 * 1024
    public static let cliMaxAttachBytes = 8 * 1024 * 1024
    public static let cliPageSize = 20 // complete conversation turns
    public static let cliDetailPageSize = 50 // process records

    /// `GET /api/cli-agents`: computers, sessions and pending requests. A malformed row is dropped, not fatal.
    public func cliSnapshot() async throws -> CliSnapshot { try await get(Self.cliBase) }

    /// The newest 20 turns or the page before a raw turn anchor. Older Cores ignore `view`.
    public func cliItems(key: CliSessionKey, before: String? = nil) async throws -> CliItemsPage {
        var query = [("key", key), ("view", "conversation")]
        if let before { query.append(("before", before)) }
        return try await get(Self.cliBase + "/items", query: query, timeout: 30)
    }

    /// The Git inspector needs status labels, not the underlying tool history.
    public func cliActivity(key: CliSessionKey) async throws -> CliSessionActivity {
        struct Row: Decodable, Sendable { let title: String; let state: String }
        struct Summary: Decodable, Sendable { let view: String; let todos: [Row]; let agents: [Row]; let jobs: [Row] }
        let summary: Summary = try await get(Self.cliBase + "/items", query: [("view", "activity"), ("key", key)], timeout: 30)
        guard summary.view == "activity" else { throw CoreError(kind: .http, message: "活动读取失败") }
        func entries(_ rows: [Row], _ kind: String) -> [CliSessionActivity.Entry] {
            rows.enumerated().map { index, row in
                CliSessionActivity.Entry(id: "\(kind):\(index):\(row.title)", title: row.title, state: row.state)
            }
        }
        return CliSessionActivity(todos: entries(summary.todos, "todo"), agents: entries(summary.agents, "agent"), jobs: entries(summary.jobs, "job"))
    }

    /// Unlike conversation pages, detail pages use the oldest *record* id as the cursor.
    public func cliTurnDetails(key: CliSessionKey, turnId: String, epoch: Int, before: String? = nil) async throws -> CliItemsPage {
        var query = [("key", key), ("view", "detail"), ("turnId", turnId), ("epoch", String(epoch))]
        if let before { query.append(("before", before)) }
        return try await get(Self.cliBase + "/items", query: query, timeout: 30)
    }

    public func cliTranslateReplyOutcome(key: CliSessionKey, itemId: String, source: String, manual: Bool = false, settled: Bool = false) async throws -> CliTranslationResponse {
        struct Body: Encodable { let key: String; let itemId: String; let source: String; let manual: Bool?; let settled: Bool? }
        let body = try JSONEncoder().encode(Body(key: key, itemId: itemId, source: source, manual: manual ? true : nil, settled: settled ? true : nil))
        return try await send(request(Self.cliBase + "/translate", query: [], body: body, timeout: 60), as: CliTranslationResponse.self)
    }

    public func cliTranslateReply(key: CliSessionKey, itemId: String, source: String, manual: Bool = false, settled: Bool = false) async throws -> String? {
        try await cliTranslateReplyOutcome(key: key, itemId: itemId, source: source, manual: manual, settled: settled).translation
    }

    /// `GET /api/cli-agents/requests?key=`: the pending requests of one session.
    public func cliRequests(key: CliSessionKey) async throws -> [CliRequest] {
        struct Body: Decodable, Sendable { let requests: LossyList<CliRequest>? }
        let body: Body = try await get(Self.cliBase + "/requests", query: [("key", key)])
        return (body.requests?.values ?? []).filter { $0.key == key }
    }

    /// Starts a CLI in `cwd` (optionally switching it to `branch`), or in a new worktree of it on `worktreeBranch`
    /// (off `worktreeBaseBranch`, with `requestId` making a retry reuse that tree). A worktree of a large repository
    /// takes a while to check out: this request waits longer than the others.
    /// `permissions` is "full" or "ask"; nil leaves the computer's default (full access for a new session).
    public func cliStart(deviceId: String, engine: CliEngine, cwd: String, worktreeBranch: String? = nil, requestId: String? = nil, model: String? = nil, effort: String? = nil, createDir: Bool = false,
                         permissions: CliPermissionMode? = nil, branch: String? = nil, branchDirty: String? = nil, branchCreate: Bool? = nil, worktreeBaseBranch: String? = nil, worktreeName: String? = nil, parentId: String? = nil, forkFrom: CliSessionKey? = nil,
                         forkAt: CliForkPoint? = nil, accountId: String? = nil) async throws -> CliSessionKey {
        let trimmedWorktree = worktreeBranch?.trimmingCharacters(in: .whitespacesAndNewlines)
        let wtBranch = trimmedWorktree?.isEmpty == false ? trimmedWorktree : nil
        let trimmedBase = worktreeBaseBranch?.trimmingCharacters(in: .whitespacesAndNewlines)
        let wtBase = wtBranch != nil && trimmedBase?.isEmpty == false ? trimmedBase : nil
        let trimmedWorktreeName = worktreeName?.trimmingCharacters(in: .whitespacesAndNewlines)
        let wtName = wtBranch != nil && trimmedWorktreeName?.isEmpty == false ? String(trimmedWorktreeName!.prefix(CliWorktrees.nameMaxLength)) : nil
        let trimmedBranch = branch?.trimmingCharacters(in: .whitespacesAndNewlines)
        let inPlaceBranch = wtBranch == nil && !createDir && trimmedBranch?.isEmpty == false ? trimmedBranch : nil
        let body = CliStartBody(deviceId: deviceId, engine: engine.rawValue, cwd: cwd, accountId: accountId?.isEmpty == false ? accountId : nil, branch: inPlaceBranch,
                                branchDirty: inPlaceBranch != nil ? branchDirty : nil,
                                branchCreate: inPlaceBranch != nil && branchCreate == true ? true : nil,
                                worktreeBranch: wtBranch, worktreeBaseBranch: wtBase, worktreeName: wtName,
                                requestId: wtBranch == nil ? nil : requestId,
                                model: model?.isEmpty == false ? model : nil, effort: effort?.isEmpty == false ? effort : nil, createDir: createDir && wtBranch == nil ? true : nil,
                                permissions: permissions?.rawValue, parentId: parentId, forkFrom: forkFrom,
                                forkAt: forkFrom != nil ? forkAt : nil)
        let r: CliKeyResult = try await send(request(Self.cliBase + "/start", query: [], body: JSONEncoder().encode(body), timeout: 90), as: CliKeyResult.self)
        return r.key
    }

    /// `GET /api/cli-agents/dirs`: the sub-folders of an absolute folder on the computer; "" lists its drives and home folder.
    public func cliDirs(deviceId: String, path: String) async throws -> CliDirListing {
        try await get(Self.cliBase + "/dirs", query: [("deviceId", deviceId), ("path", path)], timeout: 90)
    }

    /// `POST /api/cli-agents/probe`: the computer looks for its CLIs again (one installed since it connected shows up).
    /// Returns its new row, nil when it went offline meanwhile; every client also gets the row pushed.
    public func cliProbe(deviceId: String) async throws -> CliDevice? {
        struct Body: Encodable { let deviceId: String }
        struct Response: Decodable, Sendable { let device: CliDevice? }
        let res: Response = try await post(Self.cliBase + "/probe", body: Body(deviceId: deviceId), timeout: 30)
        return res.device
    }

    /// `GET /api/cli-agents/branches`: local Git branches and dirty state of an absolute folder on the computer.
    public func cliBranches(deviceId: String, cwd: String) async throws -> CliGitBranches {
        try await get(Self.cliBase + "/branches", query: [("deviceId", deviceId), ("cwd", cwd)])
    }

    /// `POST /api/cli-agents/worktrees`: bind or update a user-named favorite worktree alias.
    public func cliSaveWorktree(deviceId: String, repoRoot: String, path: String, name: String) async throws -> CliNamedWorktree {
        struct Body: Encodable { let deviceId: String; let repoRoot: String; let path: String; let name: String }
        struct Response: Decodable, Sendable { let worktree: CliNamedWorktree }
        let res: Response = try await post(Self.cliBase + "/worktrees", body: Body(deviceId: deviceId, repoRoot: repoRoot, path: path, name: name))
        return res.worktree
    }

    /// `POST /api/cli-agents/worktrees/rename`: rename an existing worktree alias.
    public func cliRenameWorktree(id: String, name: String) async throws -> CliNamedWorktree {
        struct Body: Encodable { let id: String; let name: String }
        struct Response: Decodable, Sendable { let worktree: CliNamedWorktree }
        let res: Response = try await post(Self.cliBase + "/worktrees/rename", body: Body(id: id, name: name))
        return res.worktree
    }

    /// `POST /api/cli-agents/worktrees/delete`: remove a worktree alias mapping (does not touch disk).
    public func cliDeleteWorktree(id: String) async throws {
        struct Body: Encodable { let id: String }
        struct Response: Decodable, Sendable { let ok: Bool }
        let _: Response = try await post(Self.cliBase + "/worktrees/delete", body: Body(id: id))
    }

    /// `GET /api/cli-agents/models`: the rows of that CLI's own `/model` picker on the computer.
    public func cliModels(deviceId: String, engine: CliEngine, accountId: String? = nil) async throws -> CliModelCatalog {
        var query = [("deviceId", deviceId), ("engine", engine.rawValue)]
        if let accountId, !accountId.isEmpty { query.append(("accountId", accountId)) }
        return try await get(Self.cliBase + "/models", query: query, timeout: 45)
    }

    public func cliAccounts(deviceId: String) async throws -> [CliAccountView] {
        struct Response: Decodable, Sendable { let accounts: LossyList<CliAccountView>? }
        let r: Response = try await get(Self.cliBase + "/accounts", query: [("deviceId", deviceId)])
        return r.accounts?.values ?? []
    }

    /// What this computer's NexBot can do besides sign-ins; an older one can do none.
    public func cliAccountSupport(deviceId: String) async throws -> (api: Bool, shell: Bool, pool: Bool) {
        struct Response: Decodable, Sendable { let api: Bool?; let shell: Bool?; let pool: Bool? }
        let r: Response = try await get(Self.cliBase + "/accounts", query: [("deviceId", deviceId)])
        return (r.api == true, r.shell == true, r.pool == true)
    }

    /// Detects an existing local `agy-rotate-client` registration on the computer (read-only, never returns tokens).
    /// Timeout: 30 s (Core deadline 10 s; aligns with web `cliRequestTimeoutMs` default 30 s and `cliScanShellAccounts`).
    public func cliScanAgyPool(deviceId: String) async throws -> CliAgyPoolLocalImport {
        struct Body: Encodable { let deviceId: String }
        let raw: CliAgyPoolLocalImport = try await post(Self.cliBase + "/accounts/pool-scan", body: Body(deviceId: deviceId), timeout: 30)
        guard raw.available else { return CliAgyPoolLocalImport(available: false) }
        guard let url = raw.gatewayUrl, let normalized = CliAgyPool.normalizedGatewayUrl(url) else {
            throw CoreError(kind: .decoding, message: "账号池检测结果格式不对")
        }
        return CliAgyPoolLocalImport(available: true, gatewayUrl: normalized, added: raw.added)
    }

    /// Endpoint and key pairs in the computer's shell aliases, without the keys.
    public func cliScanShellAccounts(deviceId: String) async throws -> [CliShellImport] {
        struct Body: Encodable { let deviceId: String }
        struct Response: Decodable, Sendable { let imports: LossyList<CliShellImport>? }
        let r: Response = try await post(Self.cliBase + "/accounts/shell-scan", body: Body(deviceId: deviceId), timeout: 30)
        return r.imports?.values ?? []
    }

    public func cliImportShellAccounts(deviceId: String, ids: [String]) async throws -> [CliAccountView] {
        struct Body: Encodable { let deviceId: String; let ids: [String] }
        struct Response: Decodable, Sendable { let accounts: LossyList<CliAccountView>? }
        let r: Response = try await post(Self.cliBase + "/accounts/shell-import", body: Body(deviceId: deviceId, ids: ids), timeout: 45)
        return r.accounts?.values ?? []
    }

    /// Timeout: 30 s. Pool access-code registration on the device can take up to 15 s (`CONTROL_TIMEOUT_MS`)
    /// plus local verification; Core enforces a 20 s deadline and web `cliRequestTimeoutMs` uses 30 s.
    /// The previous 15 s default was shorter than Core's deadline and left no headroom over registration.
    public func cliUpsertAccount(deviceId: String, input: CliAccountUpsertInput) async throws -> CliAccountView {
        struct Body: Encodable {
            let deviceId: String; let id: String?; let engine: String; let name: String
            let sharedHome: Bool?; let configDir: String?; let mainDir: String?
            let api: CliAccountApiInput?; let agyPool: CliAgyPoolInput?; let team: Bool?
        }
        struct Response: Decodable, Sendable { let account: CliAccountView }
        let body = Body(deviceId: deviceId, id: input.id, engine: input.engine.rawValue, name: input.name,
                        sharedHome: input.sharedHome, configDir: input.configDir, mainDir: input.mainDir,
                        api: input.api, agyPool: input.agyPool, team: input.team)
        let r: Response = try await post(Self.cliBase + "/accounts/upsert", body: body, timeout: 30)
        return r.account
    }

    public func cliRemoveAccount(deviceId: String, id: String) async throws {
        struct Body: Encodable { let deviceId: String; let id: String }
        struct Response: Decodable, Sendable { let ok: Bool }
        let _: Response = try await post(Self.cliBase + "/accounts/remove", body: Body(deviceId: deviceId, id: id))
    }

    public func cliSetDefaultAccount(deviceId: String, id: String) async throws {
        struct Body: Encodable { let deviceId: String; let id: String }
        struct Response: Decodable, Sendable { let ok: Bool }
        let _: Response = try await post(Self.cliBase + "/accounts/default", body: Body(deviceId: deviceId, id: id))
    }

    public func cliProbeAccounts(deviceId: String, id: String? = nil, includeQuota: Bool = true) async throws -> [CliAccountView] {
        struct Body: Encodable { let deviceId: String; let id: String?; let includeQuota: Bool }
        struct Response: Decodable, Sendable { let accounts: LossyList<CliAccountView>? }
        let r: Response = try await post(Self.cliBase + "/accounts/probe", body: Body(deviceId: deviceId, id: id, includeQuota: includeQuota), timeout: 45)
        return r.accounts?.values ?? []
    }

    public func cliHarnessStatus(deviceId: String, refresh: Bool = false) async throws -> [CliHarnessStatus] {
        struct Body: Encodable { let deviceId: String; let refresh: Bool }
        struct Response: Decodable, Sendable { let harnesses: [CliHarnessStatus] }
        let r: Response = try await post(Self.cliBase + "/harnesses/status", body: Body(deviceId: deviceId, refresh: refresh), timeout: 25)
        return r.harnesses
    }

    public func cliInstallHarness(deviceId: String, engine: CliEngine) async throws -> CliHarnessStatus {
        struct Body: Encodable { let deviceId: String; let engine: String }
        let item: CliHarnessStatus = try await post(Self.cliBase + "/harnesses/install", body: Body(deviceId: deviceId, engine: engine.rawValue), timeout: 330)
        guard item.installed, item.engine == engine else { throw CoreError(kind: .decoding, message: "安装结果格式不对") }
        return item
    }

    public func cliUpgradeHarness(deviceId: String, engine: CliEngine) async throws -> CliHarnessUpgradeResult {
        struct Body: Encodable { let deviceId: String; let engine: String }
        return try await post(Self.cliBase + "/harnesses/upgrade", body: Body(deviceId: deviceId, engine: engine.rawValue), timeout: 330)
    }

    public func cliAuthStart(deviceId: String, flowId: String, accountId: String, method: CliAuthMethod, claudeType: String? = nil) async throws -> CliAuthFlowView {
        struct Body: Encodable { let deviceId: String; let flowId: String; let accountId: String; let method: String; let claudeType: String? }
        struct Response: Decodable, Sendable { let flow: CliAuthFlowView }
        let r: Response = try await post(Self.cliBase + "/auth/start", body: Body(deviceId: deviceId, flowId: flowId, accountId: accountId, method: method.rawValue, claudeType: claudeType), timeout: 25)
        return r.flow
    }

    @discardableResult
    public func cliAuthSubmit(deviceId: String, flowId: String, value: String) async throws -> CliAuthFlowView {
        struct Body: Encodable { let deviceId: String; let flowId: String; let value: String }
        struct Response: Decodable, Sendable { let flow: CliAuthFlowView }
        let r: Response = try await post(Self.cliBase + "/auth/submit", body: Body(deviceId: deviceId, flowId: flowId, value: value), timeout: 30)
        return r.flow
    }

    public func cliAuthFlow(deviceId: String, flowId: String) async throws -> CliAuthFlowView? {
        struct Response: Decodable, Sendable { let flow: CliAuthFlowView? }
        let r: Response = try await get(Self.cliBase + "/auth/flow", query: [("deviceId", deviceId), ("flowId", flowId)])
        return r.flow
    }

    public func cliMaterializeHandoff(key: CliSessionKey, effort: String? = nil, model: String? = nil, permissions: CliPermissionMode? = nil) async throws -> CliMaterializeResult {
        try await post(Self.cliBase + "/sessions/materialize-handoff", body: CliContinueBody(key: key, effort: effort, model: model, permissions: permissions?.rawValue), timeout: 90)
    }

    public func cliAuthCancel(deviceId: String, flowId: String) async throws {
        struct Body: Encodable { let deviceId: String; let flowId: String }
        struct Response: Decodable, Sendable { let ok: Bool }
        let _: Response = try await post(Self.cliBase + "/auth/cancel", body: Body(deviceId: deviceId, flowId: flowId))
    }

    public func cliSwitchAccount(key: CliSessionKey, accountId: String, forceStop: Bool = false, expectedStartOpId: String? = nil) async throws -> CliSwitchAccountResult {
        struct Body: Encodable { let key: String; let accountId: String; let forceStop: Bool; let expectedStartOpId: String? }
        return try await post(Self.cliBase + "/sessions/switch-account", body: Body(key: key, accountId: accountId, forceStop: forceStop, expectedStartOpId: expectedStartOpId), timeout: 180)
    }

    /// `GET /api/cli-agents/search?q=`: sessions whose conversation matches all words of `query`, newest activity first.
    public func cliSearch(query: String) async throws -> [CliSearchHit] {
        struct Body: Decodable, Sendable { let hits: LossyList<CliSearchHit>? }
        let body: Body = try await get(Self.cliBase + "/search", query: [("q", query)], timeout: 30)
        return body.hits?.values ?? []
    }

    /// Resumes a stopped session in a nex_bot terminal. The resumed session may have a new key.
    public func cliContinue(key: CliSessionKey, effort: String? = nil, model: String? = nil, permissions: CliPermissionMode? = nil, accountId: String? = nil) async throws -> CliSessionKey {
        try await cliContinueDetailed(key: key, effort: effort, model: model, permissions: permissions, accountId: accountId).key
    }

    public func cliContinueDetailed(key: CliSessionKey, effort: String? = nil, model: String? = nil, permissions: CliPermissionMode? = nil, accountId: String? = nil) async throws -> CliContinueResult {
        try await post(Self.cliBase + "/continue", body: CliContinueBody(key: key, effort: effort, model: model, permissions: permissions?.rawValue, accountId: accountId), timeout: 90)
    }

    /// A handoff can start a new process before sending. Recover a lost acknowledgement
    /// with a read only, leaving any retry to the caller with its original IDs.
    private func postCliMessage(_ route: String, body: CliSendBody) async throws -> CliSendResult {
        do {
            return try await post(Self.cliBase + route, body: body, timeout: route == "/send" ? 150 : 90)
        } catch let failure as CoreError {
            guard !Task.isCancelled, failure.code == nil,
                  failure.kind == .network || [408, 502, 504].contains(failure.status ?? 0) else { throw failure }
            if let requestId = body.requestId, let clientId = body.clientMessageId {
                let query = [("key", body.key), ("requestId", requestId), ("clientMessageId", clientId)]
                if let receipt: CliSendResult = try? await get(Self.cliBase + "/send-receipt", query: query, timeout: 5),
                   receipt.messageId != nil, receipt.status != nil { return receipt }
            }
            try Task.checkCancellation()
            // A transport timeout (including HTTP 408) is not a definitive 4xx rejection.
            throw CoreError(kind: .network, message: "发送失败，请重试", code: "unknown", urlErrorCode: failure.urlErrorCode)
        }
    }

    @discardableResult public func cliEnqueue(key: CliSessionKey, text: String, clientMessageId: String? = nil, requestId: String? = nil, claudeSettings: CliClaudeSettings? = nil, pasteRanges: [CliPasteRange]? = nil) async throws -> CliSendResult {
        let body = CliSendBody(
            key: key,
            text: text,
            delivery: "queue",
            clientMessageId: clientMessageId?.isEmpty == false ? clientMessageId : UUID().uuidString,
            requestId: requestId?.isEmpty == false ? requestId : UUID().uuidString,
            claudeSettings: claudeSettings, pasteRanges: pasteRanges
        )
        return try await postCliMessage("/send", body: body)
    }

    @discardableResult public func cliEnqueue(key: CliSessionKey, text: String, clientMessageId: UUID, requestId: String? = nil) async throws -> CliSendResult {
        try await cliEnqueue(key: key, text: text, clientMessageId: clientMessageId.uuidString, requestId: requestId)
    }

    public func cliCompact(key: CliSessionKey, requestId: UUID, instructions: String, retry: CliQueuedEntry?) async throws -> CliSessionQueue {
        struct Body: Encodable {
            let key: CliSessionKey
            let requestId: String
            let instructions: String?
            let retryEntryId: String?
            let expectedVersion: Int?
        }
        struct Response: Decodable, Sendable { let queue: CliSessionQueue }
        let body = Body(key: key, requestId: requestId.uuidString, instructions: retry == nil && !instructions.isEmpty ? instructions : nil,
                        retryEntryId: retry?.id, expectedVersion: retry?.version)
        let result: Response = try await post(Self.cliBase + "/compact", body: body)
        return result.queue
    }

    func cliQueue(key: CliSessionKey) async throws -> CliSessionQueue {
        struct Response: Decodable, Sendable { let queue: CliSessionQueue }
        let result: Response = try await get(Self.cliBase + "/queue", query: [("key", key)], timeout: 10)
        return result.queue
    }

    public func cliEditQueued(_ entry: CliQueuedEntry, text: String) async throws {
        struct Body: Encodable { let entryId: String; let expectedVersion: Int; let text: String }
        try await post(Self.cliBase + "/queue/edit", body: Body(entryId: entry.id, expectedVersion: entry.version, text: text))
    }

    public func cliWithdrawQueued(_ entry: CliQueuedEntry) async throws {
        struct Body: Encodable { let entryId: String; let expectedVersion: Int }
        try await post(Self.cliBase + "/queue/withdraw", body: Body(entryId: entry.id, expectedVersion: entry.version))
    }

    public func cliSteerQueued(_ entry: CliQueuedEntry, questionId: String?, interruptWaiting: Bool) async throws -> CliQueuedEntry {
        struct Body: Encodable { let entryId: String; let expectedVersion: Int; let questionId: String?; let interruptWaiting: Bool? }
        struct Response: Decodable, Sendable { let entry: CliQueuedEntry }
        let result: Response = try await post(Self.cliBase + (questionId != nil || interruptWaiting ? "/steer-waiting" : "/queue/steer"), body: Body(entryId: entry.id, expectedVersion: entry.version, questionId: questionId, interruptWaiting: interruptWaiting ? true : nil), timeout: 90)
        return result.entry
    }

    public func cliResumeQueue(key: CliSessionKey) async throws {
        try await post(Self.cliBase + "/queue/resume", body: CliKeyBody(key: key))
    }

    @discardableResult public func cliSend(key: CliSessionKey, text: String, revisesMessageId: String? = nil, clientMessageId: String? = nil, requestId: String? = nil, claudeSettings: CliClaudeSettings? = nil, pasteRanges: [CliPasteRange]? = nil) async throws -> CliSendResult {
        if let revisesMessageId, !revisesMessageId.isEmpty {
            // Never fall back to /send: an older Core would append a second prompt.
            let id = requestId ?? UUID().uuidString
            let body = CliSendBody(key: key, text: text, delivery: "send", clientMessageId: id, requestId: id, revisesMessageId: revisesMessageId, pasteRanges: pasteRanges)
            let result: CliSendResult = try await postCliMessage("/regenerate", body: body)
            if result.status == "withdrawn" { throw CoreError(kind: .http, message: "本轮已结束", code: "turn_changed") }
            if result.status == "failed" { throw CoreError(kind: .http, message: "重新生成失败") }
            guard result.status == "sent" || result.status == "confirmed", result.held != true, result.delivery != "unconfirmed" else {
                throw CoreError(kind: .http, message: result.held == true ? CliSendResult.heldNote : "发送失败", code: "unknown")
            }
            return result
        }
        let hasClientId = clientMessageId?.isEmpty == false
        let hasRequestId = requestId?.isEmpty == false
        if hasClientId || hasRequestId || claudeSettings != nil {
            let body = CliSendBody(
                key: key,
                text: text,
                delivery: "send",
                clientMessageId: hasClientId ? clientMessageId : UUID().uuidString,
                requestId: hasRequestId ? requestId : UUID().uuidString,
                claudeSettings: claudeSettings, pasteRanges: pasteRanges
            )
            return try await postCliMessage("/send", body: body)
        }
        return try await postCliMessage("/send", body: CliSendBody(key: key, text: text, pasteRanges: pasteRanges))
    }

    /// Idempotent workbench send using stable `clientMessageId` and `requestId` so retries never duplicate delivery.
    @discardableResult public func cliSendIdempotent(key: CliSessionKey, text: String, clientMessageId: String, requestId: String, queued: Bool = false) async throws -> CliSendResult {
        guard text.utf8.count <= Self.cliMaxSendBytes else { throw CoreError(kind: .http, message: "内容太长", status: 400, code: "too_large") }
        let body = CliSendBody(key: key, text: text, delivery: queued ? "queue" : "send", clientMessageId: clientMessageId, requestId: requestId)
        return try await postCliMessage("/send", body: body)
    }

    /// The first message uses the same outbox request even if its HTTP acknowledgement was lost.
    func cliSendFirst(key: CliSessionKey, text: String, launchID: String, pasteRanges: [CliPasteRange]? = nil) async throws -> CliSendResult {
        guard text.utf8.count <= Self.cliMaxSendBytes else { throw CoreError(kind: .http, message: "内容太长", status: 400, code: "too_large") }
        let body = CliSendBody(key: key, text: text, delivery: "send", clientMessageId: launchID, requestId: launchID, pasteRanges: pasteRanges)
        return try await postCliMessage("/send", body: body)
    }

    /// Keep the receipt and error code for in-chat steering. Only an explicit turn
    /// refusal may cause a second send. A timeout might have already delivered it.
    public func cliInterject(key: CliSessionKey, text: String, working: Bool, id: String) async throws -> String? {
        guard text.utf8.count <= Self.cliMaxSendBytes else { throw CoreError(kind: .http, message: "内容太长") }
        let refused = ["busy", "turn_changed", "conflict"]
        var queued = false
        let result: CliSendResult
        do {
            let body = CliSendBody(key: key, text: text, delivery: working ? "steer" : "send", clientMessageId: id, requestId: id)
            let receipt = try await postCliMessage("/send", body: body)
            if let code = receipt.errorCode, refused.contains(code) {
                throw CoreError(kind: .http, message: "无法插话", code: code)
            }
            result = receipt
        } catch let error as CoreError where refused.contains(error.code ?? "") {
            queued = true
            let queuedID = id + "-queue"
            result = try await cliEnqueue(key: key, text: text, clientMessageId: queuedID, requestId: queuedID)
        }
        guard result.errorCode == nil, result.dispatched || result.enqueued else {
            throw CoreError(kind: .http, message: result.failureMessage ?? (result.status == "uncertain" ? "送达状态未知" : "没有发出去"))
        }
        if result.held == true { return CliSendResult.heldNote }
        return queued || result.delivery == "queue" || result.enqueued || result.nativeQueued == true ? "这一轮结束后送达" : nil
    }

    /// Returns a notice when the message did not join the running turn.
    public func cliSteer(key: CliSessionKey, text: String, questionId: String? = nil, interruptWaiting: Bool = false) async throws -> String? {
        let body = CliSendBody(key: key, text: text, delivery: "steer", clientMessageId: UUID().uuidString, requestId: UUID().uuidString, questionId: questionId, interruptWaiting: interruptWaiting ? true : nil)
        let route = questionId != nil || interruptWaiting ? "/steer-waiting" : "/send"
        let result: CliSendResult = try await postCliMessage(route, body: body)
        switch result.status {
        case "failed": return "引导失败，消息已保留"
        case "uncertain": return "引导失败"
        case "pending": return "已排队"
        default: return nil
        }
    }

    /// A single-use OSS form has no Core bearer or read credentials. The ciphertext
    /// has two records (4 KiB header, remainder), each with its own nonce and tag.
    private func cliUploadPayload(key: String, kind: String, name: String, data: Data) async throws -> CliImageResult {
        struct Prepare: Encodable { let key: String; let kind: String; let name: String; let size: Int }
        struct Plan: Decodable, Sendable {
            let mode: String
            let objectUrl: String?
            let fields: [String: String]?
            let fileKey: String?
            let ticket: String?
        }
        struct Complete: Encodable { let key: String; let ticket: String; let objectUrl: String }

        func inline() async throws -> CliImageResult {
            var upload = try request(Self.cliBase + "/" + kind, query: [("key", key), ("name", name)], body: data, timeout: 120)
            upload.setValue("application/octet-stream", forHTTPHeaderField: "Content-Type")
            return try await send(upload, as: CliImageResult.self)
        }

        guard data.count > 1024 * 1024 else { return try await inline() }
        let plan: Plan
        do {
            plan = try await post(Self.cliBase + "/uploads/prepare",
                                  body: Prepare(key: key, kind: kind, name: name, size: data.count), timeout: 30)
        } catch let failure as CoreError where failure.status == 404 && failure.code == nil {
            return try await inline()
        }
        if plan.mode == "core" { return try await inline() }
        guard plan.mode == "oss", let address = plan.objectUrl,
              address.range(of: #"^https://[a-z0-9-]+\.oss-[a-z0-9-]+\.aliyuncs\.com/nexbot/attachments/v1/[a-f0-9]{64}/[a-f0-9-]+\.enc$"#, options: .regularExpression) != nil,
              let url = URL(string: address), let host = url.host, let endpoint = URL(string: "https://" + host + "/"),
              let ticket = plan.ticket, let fields = plan.fields, fields["key"] == String(url.path.dropFirst()),
              let secret = plan.fileKey, let material = Data(base64Encoded: secret), material.count == 32 else {
            throw CoreError(kind: .http, message: "附件上传凭证无效")
        }
        let boundary = "NexBot-" + UUID().uuidString
        var multipart = Data()
        multipart.reserveCapacity(data.count + 4096)
        for (field, value) in fields {
            guard field.range(of: "^[a-z0-9_-]+$", options: .regularExpression) != nil,
                  field != "file", !value.contains("\r"), !value.contains("\n") else {
                throw CoreError(kind: .http, message: "附件上传凭证无效")
            }
            multipart.append(Data("--\(boundary)\r\nContent-Disposition: form-data; name=\"\(field)\"\r\n\r\n\(value)\r\n".utf8))
        }
        multipart.append(Data("--\(boundary)\r\nContent-Disposition: form-data; name=\"file\"; filename=\"upload.enc\"\r\nContent-Type: application/octet-stream\r\n\r\n".utf8))
        let fileKey = SymmetricKey(data: material)
        for part in [data.prefix(4096), data.dropFirst(4096)] {
            guard let sealed = try AES.GCM.seal(part, using: fileKey).combined else {
                throw CoreError(kind: .http, message: "附件加密失败")
            }
            multipart.append(sealed)
        }
        multipart.append(Data("\r\n--\(boundary)--\r\n".utf8))
        var upload = URLRequest(url: endpoint, timeoutInterval: 120)
        upload.httpMethod = "POST"
        upload.httpShouldHandleCookies = false
        upload.setValue("multipart/form-data; boundary=\(boundary)", forHTTPHeaderField: "Content-Type")
        upload.httpBody = multipart
        try Task.checkCancellation()
        let (_, response) = try await session.data(for: upload, delegate: Self.refuser)
        guard let http = response as? HTTPURLResponse, (200..<300).contains(http.statusCode) else {
            throw CoreError(kind: .http, message: "附件上传失败，请重试")
        }
        try Task.checkCancellation()
        return try await post(Self.cliBase + "/uploads/complete",
                              body: Complete(key: key, ticket: ticket, objectUrl: address), timeout: 210)
    }

    /// Uploads a file directly to the session's computer and returns its local path for pasting into the terminal.
    public func cliAttachFile(key: CliSessionKey, name: String, data: Data) async throws -> String {
        guard !data.isEmpty else { throw CoreError(kind: .http, message: "空文件无法上传", status: 400) }
        guard data.count <= Self.cliMaxAttachBytes else {
            throw CoreError(kind: .http, message: "附件不能超过 8 MB", status: 413, code: "too_large")
        }
        let safeName = String((name.isEmpty ? "file" : name).suffix(200))
        let result = try await cliUploadPayload(key: key, kind: "attach", name: safeName, data: data)
        guard !result.path.isEmpty else { throw CoreError(kind: .http, message: "附件上传结果格式不对") }
        return result.path
    }

    public func cliUploadImage(key: CliSessionKey, image: CliImageUpload) async throws -> String {
        try await cliUploadMedia(key: key, image: image).reference
    }

    func cliUploadMedia(key: CliSessionKey, image: CliImageUpload) async throws -> (path: String, reference: String) {
        let maxBytes = image.isVideo ? ChatAttachment.maxVideoBytes : ChatAttachment.maxBytes
        guard !image.data.isEmpty, image.data.count <= maxBytes else {
            throw CoreError(kind: .http, message: image.isVideo ? ChatAttachment.videoTooLargeMessage : "图片不能超过 5 MB", status: 413)
        }
        let nameForUpload = String((image.name.isEmpty ? "file" : image.name).suffix(200))
        let result = try await cliUploadPayload(key: key, kind: "images", name: nameForUpload, data: image.data)
        guard Self.cliImageID(result.path) != nil else {
            throw CoreError(kind: .unsupported, message: image.isVideo ? "Core 版本过旧，升级后可发送视频" : "Core 版本过旧，升级后可发送图片")
        }
        let name = String(image.name.map { "[]\\\r\n".contains($0) ? "_" : $0 })
        return (result.path, "![\(name)](\(result.path))")
    }

    public func cliDownloadImage(_ path: String, workspaceID: String? = nil) async throws -> Data {
        guard Self.cliImageID(path) != nil else { throw CoreError(kind: .http, message: "图片不存在", status: 404) }
        return try await cachedImagePreview(path + "?preview=1", workspaceID: workspaceID)
    }

    /// Downloads a NexAgent video into a scoped local file URL ready for AVPlayer playback and saving.
    public func cliDownloadVideo(_ path: String, name: String, workspaceID: String? = nil) async throws -> (url: URL, contentType: String?) {
        guard Self.cliImageID(path) != nil else { throw CoreError(kind: .http, message: "视频不存在", status: 404) }
        return try await cachedVideoFile(path + "?preview=1", workspaceID: workspaceID, suggestedName: name)
    }

    /// Downloads the original full-resolution image (without `?preview=1`) along with its Content-Type for saving.
    public func cliDownloadOriginalImage(_ path: String) async throws -> (data: Data, contentType: String?) {
        guard Self.cliImageID(path) != nil else { throw CoreError(kind: .http, message: "图片不存在", status: 404) }
        let (bytes, headers) = try await getData(path, timeout: 120)
        let contentType = headers["content-type"]
        guard contentType?.hasPrefix("image/") == true, CGImageSourceCreateWithData(bytes as CFData, nil) != nil else {
            throw CoreError(kind: .http, message: "图片加载失败")
        }
        return (bytes, contentType)
    }

    func cachedImagePreview(_ path: String, workspaceID: String?) async throws -> Data {
        let directory = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first
        let file = workspaceID.flatMap { scope -> URL? in
            guard !scope.isEmpty, token != nil else { return nil }
            let key = SHA256.hash(data: Data("\(origin.string)\n\(scope)\n\(path)".utf8)).map { String(format: "%02x", $0) }.joined()
            return directory?.appendingPathComponent("message-images", isDirectory: true).appendingPathComponent(key)
        }
        if let file, let bytes = try? Data(contentsOf: file), CGImageSourceCreateWithData(bytes as CFData, nil) != nil { return bytes }
        let (bytes, headers) = try await getData(path, timeout: 120)
        guard headers["content-type"]?.hasPrefix("image/") == true, CGImageSourceCreateWithData(bytes as CFData, nil) != nil else {
            throw CoreError(kind: .http, message: "图片加载失败")
        }
        if let file, bytes.count <= 2 * 1024 * 1024 {
            let folder = file.deletingLastPathComponent()
            try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            try? bytes.write(to: file, options: .atomic)
            Self.trimImageCache(folder)
        }
        return bytes
    }

    func cachedVideoFile(_ path: String, workspaceID: String?, suggestedName: String) async throws -> (url: URL, contentType: String?) {
        let caches = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first
        let cacheDir = caches?.appendingPathComponent("message-videos", isDirectory: true)
        let key: String? = workspaceID.flatMap { scope in
            guard !scope.isEmpty, token != nil else { return nil }
            return SHA256.hash(data: Data("\(origin.string)\n\(scope)\n\(path)".utf8)).map { String(format: "%02x", $0) }.joined()
        }
        if let cacheDir, let key {
            for ext in ["mp4", "mov", "webm", "m4v"] {
                let candidate = cacheDir.appendingPathComponent("\(key).\(ext)")
                if FileManager.default.fileExists(atPath: candidate.path),
                   let size = (try? candidate.resourceValues(forKeys: [.fileSizeKey]).fileSize), size > 0 {
                    let mime = ext == "webm" ? "video/webm" : ext == "mov" ? "video/quicktime" : "video/mp4"
                    return (candidate, mime)
                }
            }
        }
        let req = try request(path, query: [], body: nil, timeout: 120)
        let tempURL: URL, response: URLResponse
        do { (tempURL, response) = try await session.download(for: req, delegate: Self.refuser) } catch { throw CoreError.wrap(error) }
        defer { try? FileManager.default.removeItem(at: tempURL) }
        let http = response as? HTTPURLResponse
        let status = http?.statusCode ?? 0
        guard (200..<300).contains(status) else {
            let errData = (try? Data(contentsOf: tempURL, options: .mappedIfSafe)).map { Data($0.prefix(4096)) } ?? Data()
            let err = Self.httpError(status: status, data: errData, requestID: Self.requestID(from: http))
            Self.logFailure(method: "GET", path: path, error: err)
            throw err
        }
        var headers: [String: String] = [:]
        for (k, v) in http?.allHeaderFields ?? [:] { if let k = k as? String, let v = v as? String { headers[k.lowercased()] = v } }
        let contentType = headers["content-type"]?.split(separator: ";", maxSplits: 1).first.map { String($0).trimmingCharacters(in: .whitespaces).lowercased() }
        guard contentType?.hasPrefix("video/") == true else {
            throw CoreError(kind: .http, message: "视频加载失败")
        }
        let ext: String
        switch contentType {
        case "video/quicktime": ext = "mov"
        case "video/webm": ext = "webm"
        default:
            let nameExt = (suggestedName as NSString).pathExtension.lowercased()
            ext = ChatAttachment.videoExtensions.contains(nameExt) ? nameExt : "mp4"
        }
        let destination: URL
        if let cacheDir, let key {
            try? FileManager.default.createDirectory(at: cacheDir, withIntermediateDirectories: true)
            destination = cacheDir.appendingPathComponent("\(key).\(ext)")
        } else {
            let dir = FileManager.default.temporaryDirectory.appendingPathComponent("NexBotVideos", isDirectory: true)
            try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            destination = dir.appendingPathComponent("\(UUID().uuidString).\(ext)")
        }
        if FileManager.default.fileExists(atPath: destination.path) { try? FileManager.default.removeItem(at: destination) }
        try FileManager.default.moveItem(at: tempURL, to: destination)
        if let cacheDir, key != nil { Self.trimVideoCache(cacheDir) }
        return (destination, contentType)
    }

    private static func trimVideoCache(_ folder: URL) {
        let fm = FileManager.default
        let keys: Set<URLResourceKey> = [.contentModificationDateKey, .fileSizeKey]
        guard let files = try? fm.contentsOfDirectory(at: folder, includingPropertiesForKeys: Array(keys)) else { return }
        let maxBytes = 150 * 1024 * 1024
        guard files.count > 20 || files.reduce(0, { $0 + ((try? $1.resourceValues(forKeys: keys).fileSize) ?? 0) }) > maxBytes else { return }
        let entries = files.compactMap { url -> (URL, Date, Int)? in
            guard let values = try? url.resourceValues(forKeys: keys), let size = values.fileSize else { return nil }
            return (url, values.contentModificationDate ?? .distantPast, size)
        }.sorted { $0.1 > $1.1 }
        var total = 0
        for (index, entry) in entries.enumerated() {
            total += entry.2
            if index >= 20 || total > maxBytes { try? fm.removeItem(at: entry.0) }
        }
    }

    private static func trimImageCache(_ folder: URL) {
        let fm = FileManager.default
        let keys: Set<URLResourceKey> = [.contentModificationDateKey, .fileSizeKey]
        guard let files = try? fm.contentsOfDirectory(at: folder, includingPropertiesForKeys: Array(keys)) else { return }
        guard files.count > 160 || files.reduce(0, { $0 + ((try? $1.resourceValues(forKeys: keys).fileSize) ?? 0) }) > 32 * 1024 * 1024 else { return }
        let entries = files.compactMap { url -> (URL, Date, Int)? in
            guard let values = try? url.resourceValues(forKeys: keys), let size = values.fileSize else { return nil }
            return (url, values.contentModificationDate ?? .distantPast, size)
        }.sorted { $0.1 > $1.1 }
        var total = 0
        for (index, entry) in entries.enumerated() {
            total += entry.2
            if index >= 160 || total > 32 * 1024 * 1024 { try? fm.removeItem(at: entry.0) }
        }
    }

    private static func cliImageID(_ path: String) -> UUID? {
        let prefix = cliBase + "/images/"
        guard path.hasPrefix(prefix) else { return nil }
        return UUID(uuidString: String(path.dropFirst(prefix.count)))
    }

    public func cliInterrupt(key: CliSessionKey, requestId: String? = nil) async throws {
        if let requestId {
            struct Body: Encodable { let key: String; let requestId: String }
            let r: CliOutcomeResult = try await post(Self.cliBase + "/interrupt", body: Body(key: key, requestId: requestId))
            _ = r
        } else {
            let r: CliOutcomeResult = try await post(Self.cliBase + "/interrupt", body: CliKeyBody(key: key))
            _ = r
        }
    }

    public func cliHide(key: CliSessionKey, hidden: Bool) async throws { try await post(Self.cliBase + "/hide", body: CliHideBody(key: key, hidden: hidden)) }

    public func cliReorderSessions(_ orders: [CliSessionSortUpdate]) async throws {
        struct Req: Encodable { let orders: [CliSessionSortUpdate] }
        try await post(Self.cliBase + "/sessions/reorder", body: Req(orders: orders))
    }

    public func cliHide(keys: [CliSessionKey], hidden: Bool) async throws {
        var seen: Set<CliSessionKey> = []
        let unique = keys.filter { seen.insert($0).inserted }
        guard !unique.isEmpty else { return }
        if unique.count == 1 {
            try await cliHide(key: unique[0], hidden: hidden)
            return
        }
        try await post(Self.cliBase + "/hide", body: CliHideManyBody(keys: unique, hidden: hidden))
    }

    /// Natively archives or restores a session on its computer via Core.
    public func cliArchiveSession(key: CliSessionKey, archived: Bool) async throws {
        try await post(Self.cliBase + (archived ? "/sessions/archive" : "/sessions/restore"), body: CliKeyBody(key: key))
    }

    /// Permanently deletes a native session on its computer via Core.
    public func cliDeleteSession(key: CliSessionKey) async throws {
        try await cliDeleteWorkbenchSession(key: key)
    }

    // MARK: Workbench sessions, Git & Notes

    public func cliBranchSession(parentKey: CliSessionKey, title: String, requestId: String = UUID().uuidString, kind: CliWorkbenchKind = .fork) async throws -> CliBranchResult {
        struct Body: Encodable { let parentKey: String; let requestId: String; let title: String?; let kind: String? }
        return try await post(Self.cliBase + "/sessions/branch", body: Body(parentKey: parentKey, requestId: requestId, title: title.isEmpty ? nil : title, kind: kind == .side ? "side" : nil))
    }

    public func cliRenameWorkbenchSession(id: String? = nil, expectedVersion: Int? = nil, key: CliSessionKey? = nil, title: String) async throws {
        struct Body: Encodable { let id: String?; let expectedVersion: Int?; let key: String?; let title: String }
        try await post(Self.cliBase + "/sessions/rename", body: Body(id: id, expectedVersion: expectedVersion, key: id == nil ? key : nil, title: title))
    }

    public func cliArchiveWorkbenchSession(id: String? = nil, expectedVersion: Int? = nil, key: CliSessionKey? = nil, archived: Bool) async throws {
        struct Body: Encodable { let id: String?; let expectedVersion: Int?; let key: String? }
        try await post(Self.cliBase + (archived ? "/sessions/archive" : "/sessions/restore"), body: Body(id: id, expectedVersion: expectedVersion, key: id == nil ? key : nil))
    }

    @discardableResult
    public func cliDeleteWorkbenchSession(id: String? = nil, expectedVersion: Int? = nil, key: CliSessionKey? = nil) async throws -> [CliSessionKey] {
        struct Body: Encodable { let id: String?; let expectedVersion: Int?; let key: String? }
        struct Reply: Decodable, Sendable { let deletedKeys: [CliSessionKey]? }
        let result: Reply = try await post(Self.cliBase + "/sessions/delete", body: Body(id: id, expectedVersion: expectedVersion, key: id == nil ? key : nil), timeout: 120)
        return result.deletedKeys ?? []
    }

    // MARK: Historical worker sessions

    public func cliPreviewWorkerHistory() async throws -> [CliWorkerHistoryItem] {
        struct Body: Encodable { let action: String }
        struct Response: Decodable, Sendable { let items: LossyList<CliWorkerHistoryItem> }
        let res: Response = try await post(Self.cliBase + "/sessions/worker-history", body: Body(action: "preview"), timeout: 60)
        return CliWorkerHistory.normalizePreview(res.items.values)
    }

    public func cliMutateWorkerHistory(action: CliWorkerHistoryAction, items: [CliWorkerHistoryTarget]) async throws -> CliWorkerHistoryBatchResult {
        guard !items.isEmpty else { return CliWorkerHistoryBatchResult(succeeded: [], failed: []) }
        guard items.count <= CliWorkerHistory.maxBatchSize else {
            throw CoreError(kind: .http, message: "参数不合法", status: 400, code: "invalid")
        }
        struct Body: Encodable {
            let action: CliWorkerHistoryAction
            let items: [CliWorkerHistoryTarget]
        }
        let timeout = TimeInterval(min(330, max(120, items.count * 10)))
        let res: CliWorkerHistoryBatchResult = try await post(
            Self.cliBase + "/sessions/worker-history",
            body: Body(action: action, items: items),
            timeout: timeout
        )
        return CliWorkerHistory.normalizeBatchResult(res, requestedKeys: items.map(\.key))
    }

    public func cliApplyWorkerHistory(
        action: CliWorkerHistoryAction,
        items: [CliWorkerHistoryTarget],
        formatError: @Sendable (any Error) -> String = { CliErrorText.text(for: $0, fallback: "操作失败") },
        onProgress: (@Sendable (Int, Int) -> Void)? = nil
    ) async throws -> CliWorkerHistoryBatchOutcome {
        try await CliWorkerHistory.applyInBatches(
            action: action,
            items: items,
            formatError: formatError,
            onProgress: onProgress
        ) { batchAction, chunk in
            try await self.cliMutateWorkerHistory(action: batchAction, items: chunk)
        }
    }

    public func cliGit(key: CliSessionKey) async throws -> CliGitInfo {
        try await get(Self.cliBase + "/sessions/git", query: [("key", key)], timeout: 30)
    }

    /// `GET /api/cli-agents/file?key=&path=`: a file on the session's computer for the file viewer.
    public func cliFile(key: CliSessionKey, path: String) async throws -> CliFileView {
        try await get(Self.cliBase + "/file", query: [("key", key), ("path", path)], timeout: 45)
    }

    /// `POST /api/cli-agents/file/site`: an address under Core's origin that runs an HTML file with its folder's
    /// assets. The token in the path is the only credential; the page runs as an opaque origin.
    public func cliFilePage(key: CliSessionKey, path: String) async throws -> URL {
        struct Body: Encodable { let key: String; let path: String }
        struct Response: Decodable, Sendable { let url: String }
        let response: Response = try await post(Self.cliBase + "/file/site", body: Body(key: key, path: path), timeout: 45)
        guard response.url.hasPrefix(Self.cliBase + "/site/"), let url = URL(string: origin.string + response.url) else {
            throw CoreError(kind: .http, message: "无法预览这个页面")
        }
        return url
    }

    /// `GET /api/cli-agents/file/raw?key=&path=`: the bytes of an image or video (Core refuses files over 8 MB).
    public func cliFileRaw(key: CliSessionKey, path: String) async throws -> Data {
        let r = try request(Self.cliBase + "/file/raw", query: [("key", key), ("path", path)], body: nil, timeout: 120)
        let data: Data, response: URLResponse
        do { (data, response) = try await session.data(for: r, delegate: Self.refuser) } catch { throw CoreError.wrap(error) }
        let http = response as? HTTPURLResponse
        let status = http?.statusCode ?? 0
        guard (200..<300).contains(status) else {
            let reqID = Self.requestID(from: http)
            // a refused read answers in plain text ("文件不存在"), other failures in JSON
            let text = data.count <= 4096 ? (String(data: data, encoding: .utf8) ?? "").trimmingCharacters(in: .whitespacesAndNewlines) : ""
            let err: CoreError
            if !text.isEmpty, !text.hasPrefix("{"), !text.hasPrefix("<") {
                err = CoreError(kind: .http, message: text, status: status, requestID: reqID)
            } else {
                err = Self.httpError(status: status, data: data, requestID: reqID)
            }
            Self.logFailure(method: "GET", path: Self.cliBase + "/file/raw", error: err)
            throw err
        }
        return data
    }

    public func cliNotes(key: CliSessionKey) async throws -> [CliNote] {
        struct Body: Decodable, Sendable { let notes: LossyList<CliNote>? }
        let body: Body = try await get(Self.cliBase + "/notes", query: [("key", key)], timeout: 30)
        return body.notes?.values ?? []
    }

    public func cliCreateNote(key: CliSessionKey, id: String = UUID().uuidString, message: String, quote: String, body: String, num: Int, start: Int? = nil, end: Int? = nil) async throws -> CliNote {
        struct Req: Encodable {
            let key: String; let id: String; let message: String; let quote: String; let body: String; let num: Int
            let start: Int?; let end: Int?
        }
        struct Res: Decodable, Sendable { let note: CliNote }
        let validRange: (Int, Int)? = {
            guard let s = start, let e = end, s >= 0, e > s else { return nil }
            return (s, e)
        }()
        let res: Res = try await post(Self.cliBase + "/notes", body: Req(key: key, id: id, message: message, quote: quote, body: body, num: num, start: validRange?.0, end: validRange?.1))
        return res.note
    }

    public func cliUpdateNote(id: String, expectedVersion: Int, body: String) async throws -> CliNote {
        struct Req: Encodable { let id: String; let expectedVersion: Int; let body: String }
        struct Res: Decodable, Sendable { let note: CliNote }
        let res: Res = try await post(Self.cliBase + "/notes/update", body: Req(id: id, expectedVersion: expectedVersion, body: body))
        return res.note
    }

    public func cliDeleteNote(id: String, expectedVersion: Int) async throws {
        struct Req: Encodable { let id: String; let expectedVersion: Int }
        try await post(Self.cliBase + "/notes/delete", body: Req(id: id, expectedVersion: expectedVersion))
    }

    /// Discuss and skip decline without sending any partial answers. Core may also have to send a message.
    /// A question answer maps the question text to the chosen labels joined by ", ".
    /// A request that was answered elsewhere or expired fails with code `not_found`.
    /// `always` (with allow) also allows such calls for the rest of the session, for a request that offers it.
    @discardableResult public func cliAnswer(id: String, decision: CliDecision, answers: [String: String]? = nil, always: Bool = false) async throws -> String? {
        let body = CliAnswerBody(id: id, decision: decision, answers: decision == .allow ? answers : nil,
                                 always: always && decision == .allow ? true : nil)
        let timeout: TimeInterval = decision == .discuss || decision == .skip ? 90 : 15
        let receipt: CliOutcomeResult = try await post(Self.cliBase + "/answer", body: body, timeout: timeout)
        return receipt.outcome
    }

    /// Hands the session's record over to an assistant. Returns where it landed.
    public func cliFork(key: CliSessionKey, botId: String, itemId: String? = nil) async throws -> CliForkResult {
        let route = itemId == nil ? "/fork" : "/fork-message"
        return try await post(Self.cliBase + route, body: CliForkBody(key: key, botId: botId, itemId: itemId))
    }

    public func cliSupervision() async throws -> CliSupervision { try await get(Self.cliBase + "/supervision") }

    /// Changes the given switches for every folder; the answer is the new state.
    public func cliSaveSupervision(transientRetry: Bool? = nil, usageLimit: Bool? = nil, wakeup: Bool? = nil,
                                   triage: Bool? = nil, decide: Bool? = nil, wake: Bool? = nil) async throws -> CliSupervision {
        let body = try JSONEncoder().encode(CliSupervisionBody(settings: .init(transientRetry: transientRetry, usageLimit: usageLimit, wakeup: wakeup, triage: triage, decide: decide, wake: wake)))
        var put = try request(Self.cliBase + "/supervision", query: [], body: body)
        put.httpMethod = "PUT"
        return try await send(put, as: CliSupervision.self)
    }

    public func cliPauseState() async throws -> Bool {
        struct Res: Decodable, Sendable { let paused: Bool }
        let res: Res = try await get(Self.cliBase + "/pause")
        return res.paused
    }

    public func cliSetPaused(_ paused: Bool) async throws -> Bool {
        struct Req: Encodable { let paused: Bool }
        struct Res: Decodable, Sendable { let paused: Bool }
        let body = try JSONEncoder().encode(Req(paused: paused))
        var put = try request(Self.cliBase + "/pause", query: [], body: body)
        put.httpMethod = "PUT"
        let res: Res = try await send(put, as: Res.self)
        return res.paused
    }

    // MARK: Multi-agent collaboration ("协作")

    private static func teamPathComponent(_ raw: String) -> String {
        raw.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed)?.replacingOccurrences(of: "/", with: "%2F") ?? raw
    }

    /// `GET /api/cli-agents/board`: Bot dispatches and collaboration runs for the task overview.
    public func board() async throws -> CliBoard {
        try await get(Self.cliBase + "/board", timeout: 30)
    }

    public func cliTeams(lead: CliSessionKey? = nil) async throws -> [CliTeamRunView] {
        struct Body: Decodable, Sendable { let runs: LossyList<CliTeamRunView>? }
        let query: [(String, String)] = lead.map { [("lead", $0)] } ?? []
        let body: Body = try await get(Self.cliBase + "/teams", query: query, timeout: 30)
        return body.runs?.values ?? []
    }

    public func cliPauseTeam(runId: String) async throws -> CliTeamRunView? {
        struct Body: Decodable, Sendable { let run: CliTeamRunView? }
        struct Empty: Encodable {}
        let res: Body = try await post(Self.cliBase + "/teams/\(Self.teamPathComponent(runId))/pause", body: Empty())
        return res.run
    }

    public func cliResumeTeam(runId: String) async throws -> CliTeamRunView? {
        struct Body: Decodable, Sendable { let run: CliTeamRunView? }
        struct Empty: Encodable {}
        let res: Body = try await post(Self.cliBase + "/teams/\(Self.teamPathComponent(runId))/resume", body: Empty())
        return res.run
    }

    public func cliCancelTeam(runId: String) async throws -> CliTeamRunView? {
        struct Body: Decodable, Sendable { let run: CliTeamRunView? }
        struct Empty: Encodable {}
        let res: Body = try await post(Self.cliBase + "/teams/\(Self.teamPathComponent(runId))/cancel", body: Empty())
        return res.run
    }

    public func cliStopTeamWorker(runId: String, workerName: String) async throws -> CliTeamRunView? {
        struct Body: Decodable, Sendable { let run: CliTeamRunView? }
        struct Empty: Encodable {}
        let res: Body = try await post(Self.cliBase + "/teams/\(Self.teamPathComponent(runId))/workers/\(Self.teamPathComponent(workerName))/stop", body: Empty())
        return res.run
    }

    public func cliRetryTeamWorker(runId: String, workerName: String, requestId: String = UUID().uuidString,
                                   engine: CliEngine? = nil, model: String? = nil, effort: String? = nil) async throws -> CliTeamRunView? {
        struct Req: Encodable {
            let requestId: String
            let engine: CliEngine?
            let model: String?
            let effort: String?
        }
        struct Body: Decodable, Sendable { let run: CliTeamRunView? }
        let body = Req(requestId: requestId, engine: engine, model: model, effort: effort)
        let res: Body = try await post(Self.cliBase + "/teams/\(Self.teamPathComponent(runId))/workers/\(Self.teamPathComponent(workerName))/retry", body: body)
        return res.run
    }

    public func cliTeamSettings() async throws -> CliTeamSettings {
        struct Wrapper: Decodable, Sendable { let settings: CliTeamSettings? }
        let raw: JSONValue = try await get(Self.cliBase + "/team-settings", timeout: 30)
        let data = try JSONEncoder().encode(raw)
        if let wrapped = try? JSONDecoder().decode(Wrapper.self, from: data), let settings = wrapped.settings {
            return settings
        }
        return (try? JSONDecoder().decode(CliTeamSettings.self, from: data)) ?? .defaults
    }

    public func cliSaveTeamSettings(_ patch: CliTeamSettingsPatch) async throws -> CliTeamSettings {
        struct Req: Encodable { let settings: CliTeamSettingsPatch }
        struct Wrapper: Decodable, Sendable { let settings: CliTeamSettings? }
        let encoded = try JSONEncoder().encode(Req(settings: patch))
        var put = try request(Self.cliBase + "/team-settings", query: [], body: encoded)
        put.httpMethod = "PUT"
        let raw: JSONValue = try await send(put, as: JSONValue.self)
        let data = try JSONEncoder().encode(raw)
        if let wrapped = try? JSONDecoder().decode(Wrapper.self, from: data), let settings = wrapped.settings {
            return settings
        }
        return (try? JSONDecoder().decode(CliTeamSettings.self, from: data)) ?? .defaults
    }

    /// `POST /api/cli-agents/draft` with `{ key, active }`: tells Core whether the user has an active draft in `key`.
    public func reportDraft(key: CliSessionKey, active: Bool) async throws {
        struct Body: Encodable { let key: String; let active: Bool }
        try await post(Self.cliBase + "/draft", body: Body(key: key, active: active))
    }

    /// `ws(s)://host/api/cli-agents/stream` with the bearer in the `Authorization` header.
    public func cliStreamRequest() -> URLRequest? {
        authorizedWebSocketRequest(Self.cliBase + "/stream")
    }
}

public struct CliHarnessStatus: Codable, Sendable, Equatable, Identifiable {
    public var id: CliEngine { engine }
    public let engine: CliEngine
    public let installed: Bool
    public let version: String?
    public let canInstall: Bool?
    public let canUpgrade: Bool
    public let updateAvailable: Bool?
    public let running: Int

    public init(engine: CliEngine, installed: Bool, version: String? = nil, canInstall: Bool? = nil, canUpgrade: Bool, updateAvailable: Bool? = nil, running: Int) {
        self.engine = engine
        self.installed = installed
        self.version = version
        self.canInstall = canInstall
        self.canUpgrade = canUpgrade
        self.updateAvailable = updateAvailable
        self.running = running
    }
}

public struct CliHarnessUpgradeResult: Codable, Sendable, Equatable {
    public let engine: CliEngine
    public let ok: Bool
    public let upgraded: Bool
    public let current: Bool?
    public let previousVersion: String?
    public let version: String?
    public let error: String?
    public let output: String?

    public init(
        engine: CliEngine,
        ok: Bool,
        upgraded: Bool,
        current: Bool? = nil,
        previousVersion: String? = nil,
        version: String? = nil,
        error: String? = nil,
        output: String? = nil
    ) {
        self.engine = engine
        self.ok = ok
        self.upgraded = upgraded
        self.current = current
        self.previousVersion = previousVersion
        self.version = version
        self.error = error
        self.output = output
    }
}
