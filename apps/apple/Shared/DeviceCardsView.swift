import Foundation
import SwiftUI
import NexClientKit

enum DevicePresentation {
    static func symbol(for platform: String) -> String {
        switch platform {
        case "linux": "terminal"
        case "windows": "display"
        case "macos": "laptopcomputer"
        case "mobile": "iphone"
        case "web": "globe"
        default: "laptopcomputer"
        }
    }

    static func platformTag(for platform: String) -> String {
        switch platform {
        case "linux": "Linux"
        case "windows": "Windows"
        case "macos": "macOS"
        case "mobile": "移动端"
        case "web": "网页"
        default: "设备"
        }
    }

    static func engineLabel(_ raw: String) -> String {
        switch raw {
        case "claude": "Claude Code"
        case "codex": "Codex"
        case "pi": "Pi"
        case "zcode": "ZCode"
        case "agy": "Antigravity"
        default: raw
        }
    }

    private static func trimDecimal(_ value: Double) -> String {
        if value >= 100 {
            return String(Int(value.rounded()))
        }
        let rounded = (value * 10).rounded() / 10
        if rounded.truncatingRemainder(dividingBy: 1) == 0 {
            return String(Int(rounded))
        }
        return String(format: "%.1f", rounded)
    }

    static func formatBytesCompact(_ bytes: Double) -> String {
        guard bytes.isFinite && bytes > 0 else { return "0G" }
        let gib = 1024.0 * 1024.0 * 1024.0
        let tib = gib * 1024.0
        if bytes >= tib { return "\(trimDecimal(bytes / tib))T" }
        if bytes >= gib { return "\(trimDecimal(bytes / gib))G" }
        return "\(max(1, Int((bytes / (1024.0 * 1024.0)).rounded())))M"
    }

    static func formatMemPair(used: Double, total: Double) -> String {
        let gib = 1024.0 * 1024.0 * 1024.0
        let tib = gib * 1024.0
        if total >= tib {
            return "\(trimDecimal(used / tib))/\(trimDecimal(total / tib))T"
        }
        if total >= gib {
            return "\(trimDecimal(used / gib))/\(trimDecimal(total / gib))G"
        }
        let mib = 1024.0 * 1024.0
        return "\(Int((used / mib).rounded()))/\(max(1, Int((total / mib).rounded())))M"
    }

    static func formatUptime(_ sec: Int) -> String {
        let safe = max(0, sec)
        let days = safe / 86_400
        let hours = (safe % 86_400) / 3600
        let mins = (safe % 3600) / 60
        if days > 0 {
            return hours > 0 ? "已运行 \(days)天 \(hours)小时" : "已运行 \(days)天"
        }
        if hours > 0 {
            return "已运行 \(hours)小时 \(mins)分"
        }
        return "已运行 \(max(1, mins))分钟"
    }

    static func hardwareSubtitle(_ device: ManagedDevice) -> String {
        var parts: [String] = []
        if let host = device.hostname, !host.isEmpty, host != device.name {
            parts.append(host)
        }
        let os = (device.osLabel?.isEmpty == false ? device.osLabel! : platformTag(for: device.platform))
        parts.append(os)
        // A sleeping machine's last samples are stale.
        let telemetry = device.online ? device.telemetry : nil
        if let model = telemetry?.cpuModel, !model.isEmpty {
            parts.append(model)
        }
        if let cores = telemetry?.cpuCores, cores > 0 {
            parts.append("\(cores) 核")
        }
        if let uptime = telemetry?.uptimeSec {
            parts.append(formatUptime(uptime))
        }
        return parts.joined(separator: " · ")
    }

    static func toneColor(percent: Int) -> Color {
        if percent >= 88 { return Theme.danger }
        if percent >= 72 { return Theme.approval }
        return Theme.brand
    }

    static func deletePrompt(for device: ManagedDevice) -> (title: String, detail: String) {
        guard device.isComputer else { return ("删除设备？", "删除后「\(device.name)」需要重新登录。") }
        if device.online {
            return ("断开并删除设备？", "「\(device.name)」当前在线，删除后将断开连接并撤销其登录与设备凭据。")
        }
        return ("删除设备？", "「\(device.name)」正在休眠，删除后将撤销其设备凭据，需要重新配对。")
    }

    static func nexBotUpgradePhaseText(_ info: DeviceNexBotInfo?) -> String? {
        guard let up = info?.upgrade else { return nil }
        switch up.phase {
        case "checking": return "检查中…"
        case "downloading":
            if let p = up.progress { return "下载中 \(Int((max(0, min(1, p)) * 100).rounded()))%" }
            return "下载中…"
        case "installing": return "安装中…"
        case "restarting": return "重启中…"
        default: return nil
        }
    }

    static func formatNexBotVersion(_ version: String?) -> String {
        guard let version, !version.isEmpty else { return "未上报" }
        return version.lowercased().hasPrefix("v") ? version : "v\(version)"
    }

    /// Keeps online devices, sleeping wakeable ones, and restarting-for-upgrade devices, preserving the order of
    /// already-visible devices across polls so cards never jump; newcomers list computers, then online, then the current device first.
    static func stabilizeOnlineDevices(
        _ incoming: [ManagedDevice],
        previousIDs: [String],
        localDeviceID: String? = nil
    ) -> [ManagedDevice] {
        let online = incoming.filter { $0.online || $0.wakeable || $0.nexbot?.isUpgrading == true }
        let byID = Dictionary(online.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        var ordered: [ManagedDevice] = []
        var seen = Set<String>()

        for id in previousIDs {
            if let device = byID[id] {
                ordered.append(device)
                seen.insert(id)
            }
        }

        let isEffectiveCurrent: (ManagedDevice) -> Bool = { device in
            device.isCurrent || (localDeviceID?.isEmpty == false && device.deviceId == localDeviceID)
        }
        let newcomers = online.filter { !seen.contains($0.id) }
        let sortedNewcomers = newcomers.enumerated().sorted { lhs, rhs in
            let a = lhs.element
            let b = rhs.element
            if a.isComputer != b.isComputer { return a.isComputer }
            if a.online != b.online { return a.online }
            let aCur = isEffectiveCurrent(a)
            let bCur = isEffectiveCurrent(b)
            if aCur != bCur { return aCur }
            return lhs.offset < rhs.offset
        }.map(\.element)

        ordered.append(contentsOf: sortedNewcomers)
        return ordered.filter(\.online) + ordered.filter { !$0.online }
    }
}

struct DeviceSummaryBar: View {
    let onlineCount: Int
    var sleepingCount: Int = 0
    let activeAgentCount: Int

    var body: some View {
        HStack(alignment: .center, spacing: 10) {
            if onlineCount > 0 || sleepingCount > 0 {
                HStack(spacing: 6) {
                    if onlineCount > 0 {
                        Circle()
                            .fill(Theme.deviceOnline)
                            .frame(width: 7, height: 7)
                        summaryText("\(onlineCount) 台在线")
                    }
                    if sleepingCount > 0 {
                        if onlineCount > 0 { summaryText("·") }
                        summaryText("\(sleepingCount) 台休眠")
                    }
                    if activeAgentCount > 0 {
                        summaryText("·")
                        summaryText("运行中 Agent \(activeAgentCount)")
                    }
                }
            }
            Spacer(minLength: 0)
        }
    }

    private func summaryText(_ text: String) -> some View {
        Text(text)
            .font(Theme.font(12))
            .foregroundStyle(Theme.muted)
            .monospacedDigit()
    }
}

struct DeviceCpuSparkline: View {
    let values: [Int]
    let color: Color
    var width: CGFloat = 84

    private let height: CGFloat = 18

    var body: some View {
        if values.count >= 2 {
            ZStack {
                areaPath.fill(color.opacity(0.15))
                linePath.stroke(color, style: StrokeStyle(lineWidth: 1.75, lineCap: .round, lineJoin: .round))
                if let last = points.last {
                    Circle()
                        .fill(color)
                        .frame(width: 4.5, height: 4.5)
                        .position(last)
                }
            }
            .frame(width: width, height: height)
            .accessibilityHidden(true)
        }
    }

    private var points: [CGPoint] {
        guard values.count >= 2 else { return [] }
        let pad: CGFloat = 2
        let step = (width - pad * 2) / CGFloat(values.count - 1)
        return values.enumerated().map { index, raw in
            let clamped = CGFloat(min(100, max(0, raw)))
            let x = pad + CGFloat(index) * step
            let y = height - pad - (clamped / 100.0) * (height - pad * 2)
            return CGPoint(x: x, y: y)
        }
    }

    private var linePath: Path {
        Path { path in
            let pts = points
            guard let first = pts.first else { return }
            path.move(to: first)
            for pt in pts.dropFirst() {
                path.addLine(to: pt)
            }
        }
    }

    private var areaPath: Path {
        Path { path in
            let pts = points
            guard let first = pts.first, let last = pts.last else { return }
            path.move(to: first)
            for pt in pts.dropFirst() {
                path.addLine(to: pt)
            }
            path.addLine(to: CGPoint(x: last.x, y: height))
            path.addLine(to: CGPoint(x: first.x, y: height))
            path.closeSubpath()
        }
    }
}

struct DeviceMetricBar: View {
    let percent: Int
    let color: Color

    var body: some View {
        let fraction = CGFloat(min(100, max(0, percent))) / 100.0
        GeometryReader { proxy in
            ZStack(alignment: .leading) {
                Capsule()
                    .fill(Theme.foreground.opacity(0.09))
                Capsule()
                    .fill(color)
                    .frame(width: max(fraction > 0 ? 4 : 0, proxy.size.width * fraction))
                    .animation(.easeOut(duration: 0.35), value: percent)
            }
        }
        .frame(height: 6)
    }
}

struct DeviceComputerCard: View {
    let device: ManagedDevice
    let isCurrent: Bool
    let isHost: Bool
    let busy: Bool
    var waking: Bool = false
    let onDelete: () -> Void
    var onManageNexBot: (() -> Void)? = nil
    var onManageHarnesses: (() -> Void)? = nil
    var onManageAccounts: (() -> Void)? = nil
    var onRename: (() -> Void)? = nil
    var onWake: (() -> Void)? = nil
    var onSleep: (() -> Void)? = nil
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var sizeClass
    #endif

    private var isCompact: Bool {
        #if os(iOS)
        sizeClass == .compact
        #else
        false
        #endif
    }
    private var canDelete: Bool { !isCurrent && !isHost }
    private var subtitle: String { DevicePresentation.hardwareSubtitle(device) }
    private var isWaking: Bool { waking || device.wakeState == "waking" }
    /// A running task keeps the machine awake.
    private var canSleep: Bool { device.online && device.wakeable && device.activeSessions == 0 }

    private var statusBadge: (label: String, dot: Color, ink: Color, background: Color) {
        if device.online {
            return ("在线", Theme.deviceOnline, Theme.success, Theme.deviceOnline.opacity(0.14))
        }
        if device.nexbot?.isUpgrading == true {
            let label = DevicePresentation.nexBotUpgradePhaseText(device.nexbot) ?? "升级中…"
            return (label, Theme.brand, Theme.brandInk, Theme.brandSoft)
        }
        if isWaking {
            return ("唤醒中…", Theme.approval, Theme.approval, Theme.approvalSoft)
        }
        if device.wakeState == "failed" {
            return ("唤醒失效", Theme.danger, Theme.danger, Theme.danger.opacity(0.12))
        }
        return (device.wakeable ? "休眠" : "离线", Theme.offline, Theme.muted, Theme.wash)
    }

    private var offlineLabel: String {
        if device.nexbot?.isUpgrading == true {
            if let v = device.nexbot?.upgrade?.targetVersion, !v.isEmpty {
                return "正在升级并重启至 \(DevicePresentation.formatNexBotVersion(v))…"
            }
            return "正在升级并重启…"
        }
        if device.wakeState == "failed" {
            return device.wakeError?.isEmpty == false ? device.wakeError! : "唤醒失效"
        }
        if isWaking { return "唤醒中…" }
        return device.wakeable ? "休眠" : "离线"
    }

    var body: some View {
        // Only an online machine reports load: no stale bars, uptime or 高负载 while it sleeps.
        let telemetry = device.online ? device.telemetry : nil
        let cpuPct = telemetry?.cpuPercent ?? 0
        let memPct = telemetry?.memPercent ?? 0
        let highLoad = telemetry != nil && (cpuPct >= 85 || memPct >= 88)
        let badge = statusBadge

        return VStack(alignment: .leading, spacing: isCompact ? 11 : 13) {
            HStack(alignment: .center, spacing: isCompact ? 10 : 12) {
                Image(systemName: DevicePresentation.symbol(for: device.platform))
                    .font(.system(size: isCompact ? 15 : 16, weight: .medium))
                    .foregroundStyle(Theme.brand)
                    .frame(width: isCompact ? 34 : 36, height: isCompact ? 34 : 36)
                    .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: isCompact ? 9 : 10, style: .continuous))

                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 6) {
                        Text(device.name)
                            .font(Theme.font(14, weight: .semibold))
                            .foregroundStyle(Theme.foreground)
                            .lineLimit(1)
                            .truncationMode(.tail)
                        if let onRename, device.deviceId?.isEmpty == false || device.sessionId?.isEmpty == false {
                            Button(action: onRename) {
                                Image(systemName: "pencil")
                                    .font(.system(size: 11, weight: .medium))
                                    .foregroundStyle(Theme.muted)
                                    .frame(width: 22, height: 22).hitSlop()
                            }
                            .buttonStyle(.plain)
                            .help("重命名设备")
                            .accessibilityLabel("重命名 \(device.name)")
                        }
                        if isCurrent {
                            brandTag("本机")
                        }
                        if let botName = device.externalBotName, !botName.isEmpty {
                            brandTag(botName)
                        }
                        if highLoad {
                            Text("高负载")
                                .font(Theme.font(10.5, weight: .semibold))
                                .foregroundStyle(Theme.danger)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2)
                                .background(Theme.danger.opacity(0.12), in: RoundedRectangle(cornerRadius: 5, style: .continuous))
                                .fixedSize()
                                .layoutPriority(1)
                        }
                    }
                    if !subtitle.isEmpty {
                        Text(subtitle)
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.muted)
                            .lineLimit(1)
                            .truncationMode(.tail)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)

                HStack(spacing: 6) {
                    if canSleep, let onSleep {
                        pillButton("休眠", ink: Theme.muted, background: Theme.wash, disabled: busy || waking, action: onSleep)
                    } else if !device.online && device.wakeable, let onWake {
                        pillButton("唤醒", ink: Theme.brandInk, background: Theme.brandSoft, disabled: busy || isWaking, action: onWake)
                    }

                    HStack(spacing: 5) {
                        Circle()
                            .fill(badge.dot)
                            .frame(width: 6, height: 6)
                        Text(badge.label)
                            .font(Theme.font(isCompact ? 11 : 11.5, weight: .medium))
                            .lineLimit(1)
                    }
                    .foregroundStyle(badge.ink)
                    .padding(.horizontal, 8)
                    .padding(.vertical, isCompact ? 3.5 : 4)
                    .background(badge.background, in: Capsule())
                    .fixedSize(horizontal: true, vertical: false)

                    if canDelete {
                        Button(action: onDelete) {
                            Image(systemName: "trash")
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(Theme.muted)
                                .frame(width: 28, height: 28).hitSlop()
                                .background(Theme.wash, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                        .buttonStyle(.plain)
                        .disabled(busy)
                        .opacity(busy ? 0.5 : 1)
                        .help(device.online ? "断开并删除设备" : "删除设备")
                        .accessibilityLabel("删除 \(device.name)")
                    }
                }
                .layoutPriority(1)
            }

            if !device.online {
                Text(offlineLabel)
                    .font(Theme.font(12))
                    .foregroundStyle(device.wakeState == "failed" ? Theme.danger : Theme.muted)
                    .multilineTextAlignment(.center)
                    .lineLimit(3)
                    .padding(.horizontal, 12)
                    .frame(maxWidth: .infinity, minHeight: 58)
                    .background(Theme.wash, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            } else if let t = telemetry {
                telemetryBlock(t)
            } else {
                Text("等待负载上报…")
                    .font(Theme.font(12))
                    .foregroundStyle(Theme.muted)
                    .frame(maxWidth: .infinity, minHeight: 58)
                    .background(Theme.wash, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            }

            HStack(spacing: 8) {
                HStack(spacing: 6) {
                    if device.activeSessions > 0 {
                        Text("\(device.activeSessions) 个运行中")
                            .font(Theme.font(11, weight: .medium))
                            .foregroundStyle(Theme.brandInk)
                            .lineLimit(1)
                            .padding(.horizontal, 7)
                            .padding(.vertical, 2.5)
                            .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                            .fixedSize(horizontal: true, vertical: false)
                    } else if device.online {
                        Text("空闲")
                            .font(Theme.font(11.5))
                            .foregroundStyle(Theme.muted)
                            .lineLimit(1)
                            .fixedSize(horizontal: true, vertical: false)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                if let onManageNexBot, device.deviceId?.isEmpty == false {
                    let nb = device.nexbot
                    let phaseText = DevicePresentation.nexBotUpgradePhaseText(nb)
                    let isUpgrading = phaseText != nil
                    let hasUpdate = nb?.updateAvailable == true && !isUpgrading
                    let labelText: String = {
                        if let phaseText { return phaseText }
                        if let v = nb?.version, !v.isEmpty {
                            let ver = DevicePresentation.formatNexBotVersion(v)
                            return isCompact ? ver : "NexBot \(ver)"
                        }
                        return "NexBot"
                    }()
                    Button(action: onManageNexBot) {
                        HStack(spacing: 4) {
                            if isUpgrading {
                                ProgressView().controlSize(.mini)
                            } else {
                                Image(systemName: hasUpdate ? "arrow.up.circle" : "shippingbox")
                                    .font(.system(size: 10.5))
                            }
                            Text(labelText)
                                .font(.system(size: 11.5, weight: .medium))
                                .monospacedDigit()
                            if hasUpdate {
                                Circle()
                                    .fill(Theme.brand)
                                    .frame(width: 5.5, height: 5.5)
                            }
                        }
                        .foregroundStyle(hasUpdate ? Theme.brandInk : Theme.foreground)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 4.5)
                        .background(hasUpdate ? Theme.brandSoft : Theme.wash, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }
                    .buttonStyle(.plain)
                    .fixedSize(horizontal: true, vertical: false)
                }
                if let onManageHarnesses, device.deviceId?.isEmpty == false {
                    Button(action: onManageHarnesses) {
                        HStack(spacing: 4) {
                            Image(systemName: "slider.horizontal.3").font(.system(size: 10.5))
                            Text("Harness 管理").font(.system(size: 12, weight: .medium))
                        }
                        .foregroundStyle(Theme.foreground)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 4.5)
                        .background(Theme.wash, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }
                    .buttonStyle(.plain)
                    .fixedSize(horizontal: true, vertical: false)
                }
                if let onManageAccounts, device.deviceId?.isEmpty == false {
                    Button(action: onManageAccounts) {
                        HStack(spacing: 4) {
                            Image(systemName: "key").font(.system(size: 10.5))
                            Text("账号管理").font(.system(size: 12, weight: .medium))
                        }
                        .foregroundStyle(Theme.foreground)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 4.5)
                        .background(Theme.wash, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }
                    .buttonStyle(.plain)
                    .fixedSize(horizontal: true, vertical: false)
                }
            }
        }
        .padding(.horizontal, isCompact ? 14 : 18)
        .padding(.vertical, isCompact ? 14 : 16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .strokeBorder(highLoad ? Theme.danger.opacity(0.45) : Theme.borderStrong, lineWidth: 1)
        )
    }

    private func brandTag(_ text: String) -> some View {
        Text(text)
            .font(Theme.font(10.5, weight: .medium))
            .foregroundStyle(Theme.brandInk)
            .lineLimit(1)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
            .fixedSize()
            .layoutPriority(1)
    }

    private func pillButton(_ title: String, ink: Color, background: Color, disabled: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(Theme.font(isCompact ? 11 : 11.5, weight: .medium))
                .foregroundStyle(ink)
                .padding(.horizontal, 9)
                .padding(.vertical, isCompact ? 3.5 : 4)
                .background(background, in: Capsule())
        }
        .buttonStyle(.plain)
        .disabled(disabled)
        .opacity(disabled ? 0.5 : 1)
        .fixedSize(horizontal: true, vertical: false)
    }

    private func telemetryBlock(_ t: DeviceTelemetry) -> some View {
        let cpuTone = DevicePresentation.toneColor(percent: t.cpuPercent)
        let memPct = t.memPercent
        let memTone = DevicePresentation.toneColor(percent: memPct)
        let diskPct = t.diskPercent
        let diskFree = t.diskFreeBytes

        return VStack(alignment: .leading, spacing: isCompact ? 10 : 11) {
            VStack(alignment: .leading, spacing: 5) {
                HStack(spacing: 8) {
                    HStack(alignment: .firstTextBaseline, spacing: isCompact ? 5 : 6) {
                        Text("CPU")
                            .font(Theme.font(11.5, weight: .semibold))
                            .foregroundStyle(Theme.foreground.opacity(0.82))
                            .lineLimit(1)
                            .fixedSize(horizontal: true, vertical: false)
                            .layoutPriority(2)
                        Text("\(t.cpuPercent)%")
                            .font(.system(size: 11.5, weight: .semibold, design: .monospaced))
                            .foregroundStyle(cpuTone)
                            .monospacedDigit()
                            .lineLimit(1)
                            .fixedSize(horizontal: true, vertical: false)
                            .layoutPriority(2)
                        if let avg = t.loadAvg, avg.count == 3 {
                            let formatted = avg.map { String(format: "%.2f", $0) }.joined(separator: " ")
                            Text("Load \(formatted)")
                                .font(.system(size: 11, design: .monospaced))
                                .foregroundStyle(Theme.muted)
                                .lineLimit(1)
                                .truncationMode(.tail)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    if t.cpuHistory.count >= 2 {
                        DeviceCpuSparkline(values: t.cpuHistory, color: cpuTone, width: isCompact ? 64 : 84)
                    }
                }
                DeviceMetricBar(percent: t.cpuPercent, color: cpuTone)
            }

            if isCompact {
                VStack(alignment: .leading, spacing: 10) {
                    memoryMetric(t, memPct: memPct, memTone: memTone)
                    if let diskPct, let diskFree {
                        diskMetric(t, diskPct: diskPct, diskFree: diskFree)
                    }
                }
            } else {
                HStack(spacing: 16) {
                    memoryMetric(t, memPct: memPct, memTone: memTone)
                    if let diskPct, let diskFree {
                        diskMetric(t, diskPct: diskPct, diskFree: diskFree)
                    }
                }
            }
        }
        .padding(.horizontal, isCompact ? 12 : 14)
        .padding(.vertical, isCompact ? 10 : 12)
        .background(Theme.wash, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    private func memoryMetric(_ t: DeviceTelemetry, memPct: Int, memTone: Color) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 6) {
                Text("内存")
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.muted)
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
                Spacer(minLength: 4)
                Text(DevicePresentation.formatMemPair(used: t.memUsedBytes, total: t.memTotalBytes))
                    .font(.system(size: 11.5, weight: .medium, design: .monospaced))
                    .foregroundStyle(Theme.foreground)
                    .monospacedDigit()
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
            }
            DeviceMetricBar(percent: memPct, color: memTone)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func diskMetric(_ t: DeviceTelemetry, diskPct: Int, diskFree: Double) -> some View {
        let diskTone = DevicePresentation.toneColor(percent: diskPct)
        let diskLabel = t.diskMount.flatMap { $0.isEmpty ? nil : "磁盘 \($0)" } ?? "磁盘"
        return VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 6) {
                Text(diskLabel)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.muted)
                    .lineLimit(1)
                    .truncationMode(.tail)
                Spacer(minLength: 4)
                Text("余 \(DevicePresentation.formatBytesCompact(diskFree))")
                    .font(.system(size: 11.5, weight: .medium, design: .monospaced))
                    .foregroundStyle(Theme.foreground)
                    .monospacedDigit()
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
            }
            DeviceMetricBar(percent: diskPct, color: diskTone)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

struct DeviceClientRow: View {
    let device: ManagedDevice
    let deleting: Bool
    let busy: Bool
    let onDelete: () -> Void
    var onRename: (() -> Void)? = nil
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var sizeClass
    #endif

    private var isCompact: Bool {
        #if os(iOS)
        sizeClass == .compact
        #else
        false
        #endif
    }

    var body: some View {
        HStack(spacing: isCompact ? 10 : 12) {
            Image(systemName: DevicePresentation.symbol(for: device.platform))
                .font(.system(size: 15, weight: .medium))
                .foregroundStyle(Theme.brand)
                .frame(width: 32, height: 32)
                .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 9, style: .continuous))

            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(device.name)
                        .font(Theme.font(13.5, weight: .semibold))
                        .foregroundStyle(Theme.foreground)
                        .lineLimit(1)
                        .truncationMode(.tail)
                    if let onRename, device.deviceId?.isEmpty == false || device.sessionId?.isEmpty == false {
                        Button(action: onRename) {
                            Image(systemName: "pencil")
                                .font(.system(size: 11, weight: .medium))
                                .foregroundStyle(Theme.muted)
                                .frame(width: 22, height: 22).hitSlop()
                        }
                        .buttonStyle(.plain)
                        .help("重命名设备")
                        .accessibilityLabel("重命名 \(device.name)")
                    }
                    if device.isCurrent {
                        Text("当前设备")
                            .font(Theme.font(10.5, weight: .medium))
                            .foregroundStyle(Theme.brandInk)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
                            .fixedSize()
                            .layoutPriority(1)
                    }
                }
                HStack(spacing: 6) {
                    Circle()
                        .fill(Theme.deviceOnline)
                        .frame(width: 6, height: 6)
                    Text("在线")
                        .font(Theme.font(11.5))
                        .foregroundStyle(Theme.muted)
                        .lineLimit(1)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)

            if !device.isCurrent {
                Button(action: onDelete) {
                    HStack(spacing: 4) {
                        Image(systemName: "trash")
                            .font(.system(size: 11, weight: .medium))
                        Text(deleting ? "删除中…" : "删除")
                            .font(Theme.font(12, weight: .medium))
                            .lineLimit(1)
                    }
                    .foregroundStyle(Theme.danger)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(Theme.wash, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .fixedSize(horizontal: true, vertical: false)
                }
                .buttonStyle(.plain)
                .disabled(busy)
                .opacity(busy ? 0.5 : 1)
                .layoutPriority(1)
            }
        }
        .padding(.horizontal, isCompact ? 14 : 18)
        .padding(.vertical, isCompact ? 12 : 13)
    }
}

struct DevicesUnifiedList: View {
    let devices: [ManagedDevice]
    let localDeviceID: String?
    let hostDeviceID: String?
    let pendingDeleteID: String?
    var pendingWakeID: String? = nil
    let onDelete: (ManagedDevice) -> Void
    var onManageNexBot: ((ManagedDevice) -> Void)? = nil
    var onManageHarnesses: ((ManagedDevice) -> Void)? = nil
    var onManageAccounts: ((ManagedDevice) -> Void)? = nil
    var onRename: ((ManagedDevice) -> Void)? = nil
    var onWake: ((ManagedDevice) -> Void)? = nil
    var onSleep: ((ManagedDevice) -> Void)? = nil

    private var computers: [ManagedDevice] {
        devices.filter { ($0.online || $0.wakeable || $0.nexbot?.isUpgrading == true) && $0.isComputer }
    }

    private var clients: [ManagedDevice] {
        devices.filter { $0.online && !$0.isComputer }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            if !computers.isEmpty {
                VStack(alignment: .leading, spacing: 12) {
                    ForEach(computers) { device in
                        let isCurrent = device.isCurrent || (localDeviceID?.isEmpty == false && device.deviceId == localDeviceID)
                        let isHost = device.isHost || (hostDeviceID?.isEmpty == false && device.deviceId == hostDeviceID)
                        DeviceComputerCard(
                            device: device,
                            isCurrent: isCurrent,
                            isHost: isHost,
                            busy: pendingDeleteID != nil,
                            waking: pendingWakeID == device.id,
                            onDelete: { onDelete(device) },
                            onManageNexBot: onManageNexBot.map { cb in { cb(device) } },
                            onManageHarnesses: onManageHarnesses.map { cb in { cb(device) } },
                            onManageAccounts: onManageAccounts.map { cb in { cb(device) } },
                            onRename: onRename.map { cb in { cb(device) } },
                            onWake: onWake.map { cb in { cb(device) } },
                            onSleep: onSleep.map { cb in { cb(device) } }
                        )
                    }
                }
            }

            if !clients.isEmpty {
                VStack(spacing: 0) {
                    ForEach(Array(clients.enumerated()), id: \.element.id) { index, client in
                        DeviceClientRow(
                            device: client,
                            deleting: pendingDeleteID == client.id,
                            busy: pendingDeleteID != nil,
                            onDelete: { onDelete(client) },
                            onRename: onRename.map { cb in { cb(client) } }
                        )
                        if index < clients.count - 1 {
                            Divider().overlay(Theme.border).padding(.leading, 62)
                        }
                    }
                }
                .background(Theme.card, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 16, style: .continuous)
                        .strokeBorder(Theme.borderStrong, lineWidth: 1)
                )
            }
        }
    }
}
