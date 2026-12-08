import SwiftUI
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
}

struct NativeGroupDelivery: Decodable, Identifiable, Equatable, Sendable {
    let id, botId, messageId, status, stage, detail: String
    var label: String {
        ["queued": "排队中", "running": "处理中", "waiting": "等待汇总", "done": "已回复",
         "failed": "失败", "stopped": "已停止", "paused": "已暂停", "awaiting_approval": "等待批准", "needs_reconciliation": "待核对"][status] ?? status
    }
}

struct NativeGroupHistory: Decodable, Equatable, Sendable {
    let group: NativeGroup
    var messages: [NativeGroupMessage]
    let deliveries: [NativeGroupDelivery]
    let manualOnly, hasMore: Bool
}

struct NativeGroupTarget: Identifiable {
    let id: String
    var seq: Int?
    static let create = Self(id: "")
}

struct NativeGroupAck: Decodable, Sendable { let id: String }
private struct NativeGroupDefaults: Decodable, Sendable { let rules: NativeGroupRules; let version: Int }
private struct GroupListing: Decodable, Sendable { let groups: [NativeGroup] }
private struct GroupHit: Decodable, Identifiable, Sendable { let id, groupId, name, content: String; let seq: Int }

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
                            AgentAvatar(appearance: .of(bot, firstID: workspace.bots.first?.id), size: cell)
                        } else {
                            Text(id == nil ? workspace.account?.initial ?? "我" : "助")
                                .font(.system(size: max(6, cell * 0.55), weight: .medium))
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

struct NativeGroupRows: View {
    let workspace: WorkspaceStore
    var query = ""
    var collapsed = false
    var scrollSearch = false
    let select: (NativeGroupTarget) -> Void
    @State private var groups: [NativeGroup] = []
    @State private var hits: [GroupHit] = []

    private var visible: [NativeGroup] { groups.filter { query.isEmpty || $0.name.localizedCaseInsensitiveContains(query) } }

    private var rows: some View {
        VStack(alignment: collapsed ? .center : .leading, spacing: 4) {
            if !visible.isEmpty && !collapsed {
                Text("群组").font(.caption.weight(.semibold)).foregroundStyle(.secondary)
            }
            ForEach(visible) { group in
                Button { select(.init(id: group.id)) } label: {
                    HStack {
                        NativeGroupAvatar(workspace: workspace, members: group.memberIds)
                        if !collapsed {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(group.name).lineLimit(1)
                                Text(group.archived ? "已归档" : group.preview).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                            }
                            Spacer(minLength: 0)
                            if group.unread > 0 { Text("\(group.unread)").font(.caption).foregroundStyle(Theme.brand) }
                        }
                    }.padding(.vertical, 4).contentShape(Rectangle())
                }.buttonStyle(.plain).accessibilityLabel(group.name)
            }
            ForEach(hits) { hit in
                Button { select(.init(id: hit.groupId, seq: hit.seq)) } label: {
                    HStack {
                        if let group = groups.first(where: { $0.id == hit.groupId }) { NativeGroupAvatar(workspace: workspace, members: group.memberIds) }
                        VStack(alignment: .leading) {
                            Text(hit.name)
                            Text(hit.content).font(.caption).lineLimit(2).foregroundStyle(.secondary)
                        }
                    }
                }.buttonStyle(.plain)
            }
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if scrollSearch {
                if !visible.isEmpty || !hits.isEmpty { ScrollView { rows }.frame(maxHeight: 160) }
            } else { rows }
        }
        .task(id: "\(workspace.sync?.coreId ?? "")|\(query)") {
            groups = []; hits = []
            repeat {
                do {
                    let result = try await groupRequest(workspace, "list", [:], as: GroupListing.self)
                    let found = query.isEmpty ? [] : try await groupRequest(workspace, "search", ["query": .string(query)], as: [GroupHit].self)
                    try Task.checkCancellation()
                    groups = result.groups
                    hits = found
                } catch { if Task.isCancelled { return } }
                try? await Task.sleep(for: .seconds(5))
            } while !Task.isCancelled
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
    @State private var rules: NativeGroupRules
    @State private var inherit: Bool
    @State private var defaults: NativeGroupDefaults?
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
        _inherit = State(initialValue: group?.inheritsRules ?? true)
        _rules = State(initialValue: group?.rules ?? NativeGroupRules())
    }

    private func selection(_ id: String, on list: Binding<[String]>) -> Binding<Bool> {
        Binding(get: { list.wrappedValue.contains(id) }, set: { selected in
            list.wrappedValue.removeAll { $0 == id }
            if selected { list.wrappedValue.append(id) }
        })
    }

    var body: some View {
        Form {
            Section("群资料") {
                HStack { NativeGroupAvatar(workspace: workspace, members: members); TextField("群名", text: $name) }
            }
            Section("群成员") {
                ForEach(workspace.bots) { bot in Toggle(bot.name, isOn: selection(bot.id, on: $members)) }
            }
            if !members.isEmpty {
                Section("可管理群的助手") {
                    ForEach(workspace.bots.filter { members.contains($0.id) }) { bot in
                        Toggle(bot.name, isOn: selection(bot.id, on: $managers))
                    }
                }
            }
            Section("Jev 路由规则") {
                Toggle("使用工作区规则", isOn: $inherit).onChange(of: inherit) { _, enabled in
                    if !enabled, let defaults { rules = defaults.rules }
                }
                if inherit {
                    if let instructions = defaults?.rules.instructions, !instructions.isEmpty { Text(instructions).font(.caption) }
                } else { ruleFields }
            }
            if !error.isEmpty { Text(error).foregroundStyle(.red) }
            Button(group == nil ? "创建群组" : "保存") {
                change(group == nil ? "create" : "update",
                       ["name": .string(name), "memberIds": .array(members.map(JSONValue.string)),
                        "managerIds": .array(managers.filter(members.contains).map(JSONValue.string)), "rules": inherit ? .null : rules.json])
            }.disabled(name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            groupActions
        }
        .formStyle(.grouped).disabled(busy)
        .task { do { defaults = try await groupRequest(workspace, "defaults", [:], as: NativeGroupDefaults.self) } catch { self.error = error.localizedDescription } }
    }

    @ViewBuilder private var ruleFields: some View {
        TextField("成员分工和应答条件", text: $rules.instructions, axis: .vertical)
        Stepper("最低概率 \(rules.minimum.formatted(.percent))", value: $rules.minimum, in: 0.5...1, step: 0.05)
        Stepper("候选分差 \(rules.margin.formatted(.percent))", value: $rules.margin, in: 0...1, step: 0.05)
        Stepper("近期消息 \(rules.history) 条", value: $rules.history, in: 1...30)
        if let defaults {
            Button("设为工作区默认规则") { change("update-defaults", ["version": .number(Double(defaults.version)), "rules": rules.json]) }
        }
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
        if op != "update-defaults", let group { body["groupId"] = .string(group.id); body["version"] = .number(Double(group.version)) }
        let request = mutation.body(op, body)
        Task {
            defer { busy = false }
            do {
                if op == "update-defaults" {
                    defaults = try await groupRequest(workspace, op, request, as: NativeGroupDefaults.self)
                    return
                }
                let ack = try await groupRequest(workspace, op, request, as: NativeGroupAck.self)
                done(op == "delete" ? nil : ack.id)
            } catch { self.error = error.localizedDescription }
        }
    }
}
