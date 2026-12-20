import SwiftUI
import NexClientKit

struct ChatSkillPicker: View {
    let load: () async throws -> [ChatSkill]
    var initialQuery: String = ""
    var slash = false
    var commands: [ChatSkill] = []
    let select: (ChatSkill) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var skills: [ChatSkill]?
    @State private var query = ""
    @State private var error: String?
    @State private var attempt = 0
    @FocusState private var searching: Bool
    @FocusState private var focusedID: String?

    private func score(_ text: String, term: String) -> Int? {
        if text == term { return 0 }
        if text.hasPrefix(term) { return 1 }
        if text.contains(term) { return 2 }
        var rest = text[...]
        for char in term {
            guard let at = rest.firstIndex(of: char) else { return nil }
            rest = rest[rest.index(after: at)...]
        }
        return 4
    }

    private var searchTerms: [String] {
        query.precomposedStringWithCompatibilityMapping.lowercased()
            .trimmingCharacters(in: CharacterSet(charactersIn: "/$ ")).split(whereSeparator: \.isWhitespace).map(String.init)
    }

    private var matches: [ChatSkill] {
        let terms = searchTerms
        var options: [String: ChatSkill] = [:]
        for row in skills ?? [] { options[row.name] = row }
        if slash { for row in commands { options[row.name] = row } }
        return options.values.compactMap { skill -> (ChatSkill, Int)? in
            var total = 0
            let skillName = skill.name.precomposedStringWithCompatibilityMapping.lowercased()
            let skillDescription = skill.description.precomposedStringWithCompatibilityMapping.lowercased()
            for term in terms {
                let name = score(skillName, term: term)
                let description = score(skillDescription, term: term).map { $0 + 3 }
                guard let best = [name, description].compactMap({ $0 }).min() else { return nil }
                total += best
            }
            return (skill, total)
        }.sorted { lhs, rhs in
            lhs.1 == rhs.1 ? lhs.0.name.localizedStandardCompare(rhs.0.name) == .orderedAscending : lhs.1 < rhs.1
        }.map { $0.0 }
    }

    private func choose(_ skill: ChatSkill) { select(skill); dismiss() }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text(slash ? "命令和技能" : "技能").font(.headline)
                Spacer()
                Button("关闭") { dismiss() }
            }
            TextField(slash ? "搜索命令和技能" : "搜索技能", text: $query)
                .textFieldStyle(.roundedBorder).focused($searching)
                .onSubmit { if let first = matches.first { choose(first) } }
            let rows = matches
            if !rows.isEmpty {
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 4) {
                        ForEach(rows) { skill in
                            Button { choose(skill) } label: {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(skill.name).font(.subheadline.weight(.semibold)).lineLimit(1)
                                    if !skill.description.isEmpty {
                                        Text(skill.description).font(.caption).foregroundStyle(Theme.muted).lineLimit(1)
                                    }
                                }
                                .padding(.horizontal, 12).padding(.vertical, 7)
                                .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading).contentShape(Rectangle())
                            }
                            .buttonStyle(PickerRowStyle(selected: focusedID == skill.id))
                            .focused($focusedID, equals: skill.id).focusEffectDisabled()
                            .toneGlideItem(id: skill.id, suppressed: focusedID == skill.id)
                        }
                    }
                    .toneGlideContainer(fill: Theme.wash, cornerRadius: 8)
                }
                .scrollBounceBehavior(.basedOnSize)
            } else if let error {
                Text(error).font(.caption).foregroundStyle(Theme.danger)
                Button("重试") { attempt += 1 }
            } else if let skills {
                Text(slash ? "没有匹配的命令或技能" : skills.isEmpty ? "暂无可用技能" : "没有匹配的技能")
                    .font(.subheadline).foregroundStyle(Theme.muted)
            } else { ProgressView(slash ? "正在读取命令和技能…" : "正在读取技能…") }
            Spacer(minLength: 0)
        }
        .padding(16)
        #if os(macOS)
        .frame(width: 380, height: 360)
        #else
        .presentationDetents([.medium, .large])
        #endif
        .onAppear {
            if !initialQuery.isEmpty && query.isEmpty { query = initialQuery }
            searching = true
        }
        .task(id: attempt) {
            error = nil
            do { let rows = try await load(); if !Task.isCancelled { skills = rows } }
            catch let failure { if !Task.isCancelled { error = failure.localizedDescription } }
        }
    }
}

private struct PickerRowStyle: ButtonStyle {
    let selected: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    func makeBody(configuration: Configuration) -> some View {
        let active = selected || configuration.isPressed
        configuration.label
            .background(Color.accentColor.opacity(active ? 0.12 : 0), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            .overlay(alignment: .leading) {
                if active { Capsule().fill(Color.accentColor).frame(width: 3, height: 22).padding(.leading, 3) }
            }
            .scaleEffect(!reduceMotion && configuration.isPressed ? TonePressTarget.row.scale : 1)
            .animation(ToneAnimation.press(configuration.isPressed, reduceMotion: reduceMotion), value: configuration.isPressed)
    }
}
