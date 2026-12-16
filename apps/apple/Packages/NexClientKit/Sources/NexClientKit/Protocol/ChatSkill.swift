import Foundation

public struct ChatSkill: Decodable, Sendable, Identifiable, Hashable {
    public let name: String
    public let description: String
    public private(set) var isCommand = false
    public var id: String { isCommand ? "/" + name : name }
    private enum CodingKeys: String, CodingKey { case name, description }

    func asCommand() -> Self {
        var copy = self
        copy.isCommand = true
        return copy
    }

    public func adding(to draft: String, engine: CliEngine? = nil) -> String {
        if let engine { return (engine == .codex && !isCommand ? "$" : "/") + name + " " + draft }
        return "请用 skill.read 读取并使用「\(name)」技能。\n" + draft
    }
}

struct ChatSkillCatalog: Decodable, Sendable {
    let skills: [ChatSkill]
    let commands: [ChatSkill]?
}
