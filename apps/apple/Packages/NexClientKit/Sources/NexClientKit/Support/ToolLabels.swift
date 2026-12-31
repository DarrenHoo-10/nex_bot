import Foundation

/// Chinese labels and phrases, copied from `src/personal/api.ts`.
public enum ToolLabels {
    static let statuses: [String: String] = [
        "queued": "排队中",
        "skipped": "已跳过",
        "running": "执行中",
        "retrying": "等待重试",
        "awaiting_approval": "等你批准",
        "paused": "已暂停",
        "needs_reconciliation": "需核对结果",
        "cancelling": "取消中",
        "succeeded": "已完成",
        "failed": "失败",
        "cancelled": "已取消",
        "rejected": "已拒绝",
        "bound": "已配对",
        "revoked": "已撤销",
        "pending": "待执行",
    ]
    static let labels: [String: String] = [
        "html.render": "展示交互内容",
        "web.fetch": "读取网页",
        "image.models": "查看生图模型",
        "image.generate": "生成图片",
        "attachment.read": "读取附件",
        "connector.list": "查看连接器",
        "connector.tools": "读取工具目录",
        "connector.call": "调用连接器工具",
        "agent.delegate": "联系同伴",
        "agent.directory": "查看同伴目录",
        "agent.create": "招募新同伴",
        "agent.update": "更新同伴资料",
        "user.avatar": "修改用户头像",
        "memory.search": "检索记忆",
        "memory.read": "读取记忆",
        "memory.reflect": "综合记忆",
        "memory.write": "写入长期记忆",
        "memory.core.update": "更新核心记忆",
        "memory.delete": "撤回记忆",
        "memory.forget": "清理记忆",
        "secret.list": "查看密钥列表",
        "secret.request": "发起密钥填写卡",
        "secret.reveal": "发起密钥查看卡",
        "secret.rename": "修改密钥场景名",
        "secret.delete": "删除密钥",
        "tool.search": "查询工具",
        "todo.list": "查看待办",
        "todo.save": "保存待办",
        "todo.delete": "删除待办",
        "routine.list": "查看计划",
        "routine.save": "保存例行任务",
        "routine.toggle": "切换计划状态",
        "routine.run": "立即运行计划",
        "routine.delete": "删除定时任务",
        "device.list": "查看设备目录",
        "device.read": "读取设备文件",
        "device.exec": "执行终端命令",
        "device.inventory": "检查设备目录",
        "device.info": "读取设备信息",
        "device.computer": "操作电脑界面",
        "device.phone": "操作安卓手机",
        "skill.list": "查看技能目录",
        "skill.read": "阅读技能说明",
        "skill.create": "创建自定义技能",
        "skill.update": "修改自定义技能",
        "skill.delete": "删除自定义技能",
        "job.start": "交给后台任务",
        "job.split": "拆开同时做",
        "job.keep": "留下帮手",
        "job.list": "查看后台任务",
        "job.message": "转交给后台任务",
        "job.stop": "停止后台任务",
        "job.report": "提交回报",
        "job.progress": "记录进度",
        "cli.list": "查看 Agent 会话",
        "cli.read": "读取 Agent 会话",
        "cli.start": "启动 Agent 会话",
        "cli.send": "发给 Agent 会话",
        "cli.interrupt": "中断 Agent 会话",
        "cli.review": "更新派活状态",
        "cli.status": "查看派活进度",
        "cli.approve": "审批 Agent 权限",
        "plan.propose": "提出任务计划",
    ]
    static let phrases: [String: String] = [
        "html.render": "正在准备展示内容",
        "web.fetch": "正在读取网页",
        "image.models": "正在查看生图模型",
        "image.generate": "正在生成图片",
        "attachment.read": "正在读取附件",
        "connector.list": "正在查看连接器",
        "connector.tools": "正在读取工具目录",
        "connector.call": "正在调用连接器工具",
        "agent.delegate": "正在联系同伴",
        "agent.directory": "正在查看同伴目录",
        "agent.create": "正在创建新同伴",
        "agent.update": "正在更新同伴资料",
        "user.avatar": "正在修改你的头像",
        "memory.search": "正在检索记忆",
        "memory.read": "正在读取记忆",
        "memory.reflect": "正在综合记忆",
        "memory.write": "正在记录长期记忆",
        "memory.core.update": "正在更新核心记忆",
        "memory.delete": "正在整理记忆",
        "memory.forget": "正在清理记忆",
        "secret.list": "正在查看密钥列表",
        "secret.request": "正在发起密钥填写卡",
        "secret.reveal": "正在发起密钥查看卡",
        "secret.rename": "正在修改密钥场景名",
        "secret.delete": "正在删除密钥",
        "tool.search": "查询工具",
        "todo.list": "查看待办",
        "todo.save": "保存待办",
        "todo.delete": "删除待办",
        "routine.list": "正在查看计划",
        "routine.save": "正在安排例行任务",
        "routine.toggle": "正在调整计划",
        "routine.run": "正在执行例行任务",
        "routine.delete": "正在删除定时任务",
        "device.list": "正在查看设备目录",
        "device.read": "正在读取设备文件",
        "device.exec": "正在执行终端命令",
        "device.inventory": "正在检查设备状态",
        "device.info": "正在读取设备信息",
        "device.computer": "正在操作电脑界面",
        "device.phone": "正在操作安卓手机",
        "skill.list": "正在查看技能目录",
        "skill.read": "正在阅读技能说明",
        "skill.create": "正在创建自定义技能",
        "skill.update": "正在修改自定义技能",
        "skill.delete": "正在删除自定义技能",
        "job.start": "正在交给后台任务",
        "job.split": "正在拆开",
        "job.keep": "正在留下帮手",
        "job.list": "正在查看后台任务",
        "job.message": "正在转交给后台任务",
        "job.stop": "正在停止后台任务",
        "job.report": "正在提交回报",
        "job.progress": "正在记录进度",
        "cli.list": "正在查看 Agent 会话",
        "cli.read": "正在读取 Agent 会话",
        "cli.start": "正在启动 Agent 会话",
        "cli.send": "正在发给 Agent 会话",
        "cli.interrupt": "正在中断 Agent 会话",
        "cli.review": "正在更新派活状态",
        "cli.status": "正在查看派活进度",
        "cli.approve": "正在审批 Agent 权限",
    ]
    static let approvalTitles: [String: String] = [
        "agent.delegate": "联系其他助手", "agent.create": "创建新的助手", "agent.update": "修改助手的名字和身份说明",
        "user.avatar": "修改你的账号头像",
        "memory.write": "写入长期记忆", "memory.forget": "彻底遗忘原文与相关副本（相关工作会停止）", "secret.delete": "删除密钥", "device.read": "读取设备文件",
        "device.list": "查看设备目录", "device.exec": "执行终端命令", "device.computer": "操作电脑界面", "device.phone": "操作安卓手机", "connector.call": "调用连接器工具", "plan.propose": "提出任务计划",
    ]

    /// Collapsed tool-step label; unknown tools show their name.
    public static func label(for tool: String) -> String {
        if let known = labels[tool] { return known }
        if tool.hasPrefix("pi.") { return "Pi 插件 · \(tool.dropFirst(3))" }
        return tool
    }
    /// Present-tense phrase while a tool runs.
    public static func phrase(for tool: String) -> String? {
        if let known = phrases[tool] { return known }
        if tool.hasPrefix("pi.") { return "正在运行插件 \(tool.dropFirst(3))" }
        return nil
    }
    /// Task/call status text; unknown statuses return the raw value.
    public static func statusText(_ status: String) -> String { statuses[status] ?? status }
    /// Approval card title for a tool.
    public static func approvalTitle(_ tool: String) -> String { approvalTitles[tool] ?? tool }
    /// Port of `taskPhrase`: 正在停止… / 等你批准 / tool phrase / status / 执行中. Empty for no task.
    public static func taskPhrase(_ task: AgentTask?) -> String {
        guard let task else { return "" }
        switch task.status {
        case "needs_reconciliation": return "等待核对执行结果"
        case "cancelling": return "正在停止…"
        case "awaiting_approval": return "等你批准"
        default:
            if let tool = task.activeTool, !tool.isEmpty, let p = phrase(for: tool) { return p }
            return statuses[task.status] ?? "执行中"
        }
    }
}
