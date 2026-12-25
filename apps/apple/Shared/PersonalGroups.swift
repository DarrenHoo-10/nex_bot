import SwiftUI
import Observation
import NexClientKit

struct NativeGroupRules: Codable, Equatable, Sendable {
    var instructions = ""
    var minimum = 0.7
    var margin = 0.1
    var history = 8

    var json: JSONValue {
        .object(["instructions": .string(instructions), "minimum": .number(minimum),
                 "margin": .number(margin), "history": .number(Double(history))])
    }
}

struct NativeGroup: Decodable, Identifiable, Equatable, Sendable {
    let id, name, preview: String
    let memberIds, managerIds: [String]
    let rules: NativeGroupRules
    let version, readSeq, unread: Int
    let archived, inheritsRules: Bool
    /// The Bot that answers when nobody is mentioned. An older Core leaves it out.
    let leadId: String?
}

struct NativeGroupFile: Decodable, Identifiable, Equatable, Sendable {
    let id, name: String
    let size: Int
}

struct NativeGroupMessage: Decodable, Identifiable, Equatable, Sendable {
    let id, author, content, route, note: String
    let seq: Int
    let senderId, quoteId: String?
    let mentions: [String]
    let files: [NativeGroupFile]
    let createdAt: Double?

    /// The same message with only the words being answered, for the quote line.
    func quoting(_ text: String) -> Self {
        Self(id: id, author: author, content: text, route: route, note: note, seq: seq, senderId: senderId, quoteId: quoteId, mentions: mentions, files: files, createdAt: createdAt)
    }

    var date: Date? { createdAt.flatMap { $0 > 0 ? Date(timeIntervalSince1970: $0 / 1000) : nil } }
}

struct NativeGroupDelivery: Decodable, Identifiable, Equatable, Sendable {
    let id, rootId, botId, messageId, status, stage, detail: String
    var working: Bool { status == "queued" || status == "running" }
    var open: Bool { working || ["paused", "needs_reconciliation", "awaiting_approval", "waiting"].contains(status) }
}

/// The lead wants to put Agents to work here, and external Bots that read this group make it the owner's call.
struct NativeGroupConsent: Decodable, Equatable, Sendable { let botId: String; let externalIds: [String] }

struct NativeGroupHistory: Decodable, Equatable, Sendable {
    let group: NativeGroup
    var messages: [NativeGroupMessage]
    let deliveries: [NativeGroupDelivery]
    let manualOnly, hasMore: Bool
    let dispatchConsent: NativeGroupConsent?
}

struct NativeGroupTarget: Identifiable {
    let id: String
    var seq: Int?
    static let create = Self(id: "")
}

struct NativeGroupAck: Decodable, Sendable { let id: String }
private struct GroupListing: Decodable, Sendable { let groups: [NativeGroup] }
private struct GroupHit: Decodable, Identifiable, Equatable, Sendable { let id, groupId, name, content: String; let seq: Int }

typealias GroupFields = [String: JSONValue]

@MainActor
func groupRequest<T: Decodable & Sendable>(_ workspace: WorkspaceStore, _ op: String, _ fields: GroupFields,
                                           as: T.Type) async throws -> T {
    try await workspace.client.post("/api/groups/" + op, body: fields, as: T.self, timeout: op == "upload" ? 90 : 30)
}

struct NativeGroupMutation {
    private var operation = ""
    private var arguments: GroupFields = [:]
    private var key = ""
    mutating func body(_ op: String, _ fields: GroupFields) -> GroupFields {
        if op != operation || fields != arguments || key.isEmpty {
            operation = op
            arguments = fields
            key = UUID().uuidString
        }
        return fields.merging(["clientId": .string(key)]) { _, value in value }
    }
}

struct NativeGroupAvatar: View {
    let workspace: WorkspaceStore
    let members: [String]
    var size: CGFloat = 36

    var body: some View {
        let ids: [String?] = [nil] + members.prefix(8).map { Optional($0) }
        let columns = ids.count == 1 ? 1 : ids.count <= 4 ? 2 : 3
        let cell = floor((size - 4 - CGFloat(columns - 1)) / CGFloat(columns))
        let rows = ids.count == 3 ? [[ids[0]], Array(ids.suffix(2))] :
            stride(from: 0, to: ids.count, by: columns).map { Array(ids[$0..<min($0 + columns, ids.count)]) }
        VStack(spacing: 1) {
            ForEach(rows.indices, id: \.self) { index in
                HStack(spacing: 1) {
                    ForEach(rows[index], id: \.self) { id in
                        if let id, let bot = workspace.bots.first(where: { $0.id == id }) {
                            AgentAvatar(appearance: .of(bot, firstID: workspace.firstCreatedBotID), size: cell)
                        } else if id == nil {
                            UserAvatar(workspace: workspace, size: cell, animated: false)
                        } else {
                            Text("助")
                                .font(Theme.font(max(6, cell * 0.55), weight: .medium))
                                .foregroundStyle(Theme.brand).frame(width: cell, height: cell)
                                .background(Theme.brand.opacity(0.12), in: RoundedRectangle(cornerRadius: cell * 0.2))
                        }
                    }
                }
            }
        }
        .frame(width: size, height: size)
        .background(.secondary.opacity(0.1), in: RoundedRectangle(cornerRadius: size * 0.22))
        .accessibilityHidden(true)
    }
}

/// Group names, group messages and private messages share one search footer per directory.
@MainActor @Observable
final class GroupSearch {
    fileprivate struct Key: Equatable {
        let core: String?
        let boot: String?
        let epoch: Int?
        let query: String
        let retry: Int
    }

    fileprivate var listKey: Key?
    fileprivate var messageKey: Key?
    fileprivate var groups: [NativeGroup]?
    fileprivate var hits: [GroupHit]?
    fileprivate var listFailed = false
    fileprivate var messagesFailed = false
    private var retryCount = 0

    fileprivate func key(_ sync: SyncIdentity?, query: String = "") -> Key {
        Key(core: sync?.coreId, boot: sync?.bootId, epoch: sync?.privacyEpoch, query: query, retry: retryCount)
    }

    fileprivate func matchingGroups(_ query: String) -> [NativeGroup] {
        (groups ?? []).filter { query.isEmpty || $0.name.localizedCaseInsensitiveContains(query) }
    }

    struct Status {
        let isLoading: Bool
        let isEmpty: Bool
        let error: String?
    }

    func status(for search: ConversationSearch, sync: SyncIdentity?) -> Status {
        let current = listKey == key(sync) && messageKey == key(sync, query: search.query)
        let failed = current && (listFailed || messagesFailed)
        let ready = current && groups != nil && hits != nil
        let error = search.error ?? (failed ? "群聊搜索失败" : nil)
        return Status(
            isLoading: error == nil && (search.isLoading || !ready),
            isEmpty: search.isEmpty && ready && !failed && hits?.isEmpty == true && matchingGroups(search.query).isEmpty,
            error: error
        )
    }

    func retry(_ search: ConversationSearch) {
        if listFailed || messagesFailed { retryCount += 1 }
        if search.error != nil { Task { await search.retry() } }
    }
}

struct NativeGroupRows: View {
    let workspace: WorkspaceStore
    var query = ""
    var collapsed = false
    var scrollSearch = false
    let select: (NativeGroupTarget) -> Void
    @Environment(GroupSearch.self) private var search

    private var listKey: GroupSearch.Key { search.key(workspace.sync) }
    private var messageKey: GroupSearch.Key { search.key(workspace.sync, query: query) }
    private var visible: [NativeGroup] { search.listKey == listKey ? search.matchingGroups(query) : [] }
    private var hits: [GroupHit] { search.messageKey == messageKey ? search.hits ?? [] : [] }

    private var rows: some View {
        VStack(alignment: collapsed ? .center : .leading, spacing: 4) {
            if !visible.isEmpty && !collapsed {
                Text("群组").font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.muted)
            }
            ForEach(visible) { group in
                Button { select(.init(id: group.id)) } label: {
                    HStack {
                        NativeGroupAvatar(workspace: workspace, members: group.memberIds)
                        if !collapsed {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(group.name).lineLimit(1)
                                let work = group.archived ? nil : workspace.collaborationLine(.group(group.id))
                                Text(group.archived ? "已归档" : work ?? group.preview.replacing(/[*_`#>]+/, with: "")).font(Theme.font(12))
                                    .foregroundStyle(work != nil ? AnyShapeStyle(Theme.approval) : AnyShapeStyle(Theme.muted)).lineLimit(1)
                            }
                            Spacer(minLength: 0)
                            if group.unread > 0 { Text("\(group.unread)").font(Theme.font(12)).foregroundStyle(Theme.brand) }
                        }
                    }
                    .padding(.horizontal, collapsed ? 4 : 8)
                    .padding(.vertical, 5)
                    .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                }
                .buttonStyle(TonePressStyle(.row))
                .toneGlideItem(id: "group:\(group.id)")
                .accessibilityLabel(group.name)
                if !collapsed && !group.archived {
                    CollaborationJobs(workspace: workspace, scope: .group(group.id)) {
                        select(.init(id: group.id))
                    }
                }
            }
            ForEach(hits) { hit in
                Button { select(.init(id: hit.groupId, seq: hit.seq)) } label: {
                    HStack(spacing: 8) {
                        if let group = search.groups?.first(where: { $0.id == hit.groupId }) {
                            NativeGroupAvatar(workspace: workspace, members: group.memberIds)
                        }
                        VStack(alignment: .leading, spacing: 2) {
                            Text(hit.name).lineLimit(1)
                            Text(hit.content).font(Theme.font(12)).lineLimit(2).foregroundStyle(Theme.muted)
                        }
                        Spacer(minLength: 0)
                    }
                    .padding(.horizontal, 8)
                    .padding(.vertical, 6)
                    .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                }
                .buttonStyle(TonePressStyle(.row))
                .toneGlideItem(id: "group-hit:\(hit.id)")
            }
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if scrollSearch {
                if !visible.isEmpty || !hits.isEmpty {
                    ScrollView {
                        rows
                            .toneGlideContainer(fill: Theme.hoverLens, cornerRadius: ToneRadius.md, border: Theme.hoverLensEdge)
                    }
                    .frame(maxHeight: 160)
                }
            } else { rows }
        }
        .task(id: listKey) {
            if search.listKey != listKey {
                search.listKey = listKey
                search.groups = nil
                search.listFailed = false
            }
            guard listKey.core != nil else { return }
            repeat {
                do {
                    let next = try await groupRequest(workspace, "list", [:], as: GroupListing.self).groups
                    try Task.checkCancellation()
                    if search.groups != next { search.groups = next }
                    search.listFailed = false
                } catch {
                    if Task.isCancelled { return }
                    search.listFailed = true
                }
                try? await Task.sleep(for: .seconds(5))
            } while !Task.isCancelled
        }
        .task(id: messageKey) {
            search.messageKey = messageKey
            search.hits = nil
            search.messagesFailed = false
            guard !query.isEmpty, messageKey.core != nil else { return }
            try? await Task.sleep(for: ConversationSearch.debounce)
            while !Task.isCancelled {
                do {
                    let next = try await groupRequest(workspace, "search", ["query": .string(query)], as: [GroupHit].self)
                    try Task.checkCancellation()
                    if search.hits != next { search.hits = next }
                    search.messagesFailed = false
                } catch {
                    if Task.isCancelled { return }
                    search.messagesFailed = true
                }
                try? await Task.sleep(for: .seconds(5))
            }
        }
    }
}

struct NativeGroupEditor: View {
    let workspace: WorkspaceStore
    let group: NativeGroup?
    let done: (String?) -> Void
    @State private var name: String
    @State private var members: [String]
    @State private var managers: [String]
    @State private var chosenLead: String?
    @State private var mutation = NativeGroupMutation()
    @State private var busy = false
    @State private var confirming = false
    @State private var error = ""

    init(workspace: WorkspaceStore, group: NativeGroup?, done: @escaping (String?) -> Void) {
        self.workspace = workspace
        self.group = group
        self.done = done
        _name = State(initialValue: group?.name ?? "")
        _members = State(initialValue: group?.memberIds ?? [])
        _managers = State(initialValue: group?.managerIds ?? [])
        _chosenLead = State(initialValue: group?.leadId)
    }

    /// The choice, or the first local member.
    private var lead: String? {
        if let chosenLead, members.contains(chosenLead) { return chosenLead }
        return members.first { id in workspace.bots.first { $0.id == id }?.isExternalBot == false } ?? members.first
    }

    private func toggleMember(_ id: String) {
        if let idx = members.firstIndex(of: id) {
            members.remove(at: idx)
            managers.removeAll { $0 == id }
        } else {
            members.append(id)
        }
    }

    private func toggleManager(_ id: String) {
        if let idx = managers.firstIndex(of: id) {
            managers.remove(at: idx)
        } else {
            managers.append(id)
        }
    }

    var body: some View {
        Form {
            Section("群资料") {
                HStack {
                    NativeGroupAvatar(workspace: workspace, members: members)
                    TextField("群名", text: $name)
                }
            }
            Section("群成员") {
                ForEach(workspace.bots) { bot in
                    GroupMemberRosterRow(
                        bot: bot,
                        appearance: .of(bot, firstID: workspace.firstCreatedBotID),
                        selected: members.contains(bot.id),
                        isLead: lead == bot.id,
                        isManager: members.contains(bot.id) && managers.contains(bot.id),
                        disabled: busy,
                        onLead: { chosenLead = bot.id },
                        onToggleMember: { toggleMember(bot.id) },
                        onToggleManager: { toggleManager(bot.id) }
                    )
                    .listRowInsets(EdgeInsets(top: 4, leading: 8, bottom: 4, trailing: 8))
                    .listRowSeparator(.hidden)
                    .listRowBackground(Color.clear)
                }
            }
            if !error.isEmpty { Text(error).foregroundStyle(.red) }
            Button(group == nil ? "创建群组" : "保存") {
                var fields: GroupFields = [
                    "name": .string(name.trimmingCharacters(in: .whitespacesAndNewlines)),
                    "memberIds": .array(members.map(JSONValue.string)),
                    "managerIds": .array(managers.filter(members.contains).map(JSONValue.string)),
                ]
                if let lead { fields["leadId"] = .string(lead) }
                if group == nil { fields["rules"] = .null }
                change(group == nil ? "create" : "update", fields)
            }.disabled(name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            groupActions
        }
        .formStyle(.grouped).disabled(busy)
    }

    @ViewBuilder private var groupActions: some View {
        if let group {
            Button(group.archived ? "恢复群" : "归档群") { change("update", ["archived": .bool(!group.archived)]) }
            Button("解散群", role: .destructive) { confirming = true }
                .confirmationDialog("解散并删除群记录？", isPresented: $confirming) {
                    Button("解散群", role: .destructive) { change("delete", [:]) }
                }
        }
    }

    private func change(_ op: String, _ fields: GroupFields) {
        guard !busy else { return }
        busy = true
        var body = fields
        if let group { body["groupId"] = .string(group.id); body["version"] = .number(Double(group.version)) }
        let request = mutation.body(op, body)
        Task {
            defer { busy = false }
            do {
                let ack = try await groupRequest(workspace, op, request, as: NativeGroupAck.self)
                done(op == "delete" ? nil : ack.id)
            } catch { self.error = error.localizedDescription }
        }
    }
}
