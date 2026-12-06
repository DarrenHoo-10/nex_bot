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

    static func formatOfflineSince(_ date: Date?, now: Date) -> String {
        guard let date else { return "离线" }
        let diff = max(0, now.timeIntervalSince(date))
        if diff < 60 { return "离线 · 刚刚" }
        if diff < 3600 { return "离线 · \(Int(diff / 60)) 分钟前" }
        if diff < 86_400 { return "离线 · \(Int(diff / 3600)) 小时前" }
        return "离线 · \(Int(diff / 86_400)) 天前"
    }

    static func hardwareSubtitle(_ device: ManagedDevice) -> String {
        var parts: [String] = []
        let os = (device.osLabel?.isEmpty == false ? device.osLabel! : platformTag(for: device.platform))
        parts.append(os)
        if let model = device.telemetry?.cpuModel, !model.isEmpty {
            parts.append(model)
        }
        if let cores = device.telemetry?.cpuCores, cores > 0 {
            parts.append("\(cores) 核")
        }
        return parts.joined(separator: " · ")
    }

    static func toneColor(percent: Int) -> Color {
        if percent >= 88 { return Theme.danger }
        if percent >= 72 { return Theme.approval }
        return Theme.brand
    }

    static func deletePrompt(for device: ManagedDevice) -> (title: String, detail: String) {
        let title = (device.online && device.isComputer) ? "断开并删除设备？" : "删除设备？"
        let detail: String
        if !device.online {
            detail = "将移除离线设备「\(device.name)」的记录与凭据。"
        } else if device.isComputer {
            detail = "「\(device.name)」当前在线，删除后将断开连接并撤销其登录与设备凭据。"
        } else {
            detail = "删除后「\(device.name)」需要重新登录。"
        }
        return (title, detail)
    }
}

struct DeviceSummaryBar: View {
    let onlineCount: Int
    let totalCount: Int
    let activeAgentCount: Int
    let removableOfflineCount: Int
    let cleaning: Bool
    let disabled: Bool
    let onCleanOffline: () -> Void

    var body: some View {
        HStack(alignment: .center, spacing: 10) {
            if totalCount > 0 {
                HStack(spacing: 6) {
                    Circle()
                        .fill(Theme.success)
                        .frame(width: 7, height: 7)
                    Text("\(onlineCount)/\(totalCount) 在线")
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.muted)
                        .monospacedDigit()
                    if activeAgentCount > 0 {
                        Text("·")
                            .font(.system(size: 12))
                            .foregroundStyle(Theme.muted)
                        Text("运行中 Agent \(activeAgentCount)")
                            .font(.system(size: 12))
                            .foregroundStyle(Theme.muted)
                            .monospacedDigit()
                    }
                }
            }
            Spacer(minLength: 0)
            if removableOfflineCount > 0 {
                Button(action: onCleanOffline) {
                    HStack(spacing: 5) {
                        Image(systemName: "trash")
                            .font(.system(size: 11, weight: .medium))
                        Text(cleaning ? "清理中…" : "清理离线 (\(removableOfflineCount))")
                            .font(.system(size: 12, weight: .medium))
                            .monospacedDigit()
                    }
                    .foregroundStyle(Theme.danger)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(Theme.danger.opacity(0.11), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 9, style: .continuous)
                            .strokeBorder(Theme.danger.opacity(0.22), lineWidth: 1)
                    )
                }
                .buttonStyle(.plain)
                .disabled(disabled || cleaning)
                .opacity((disabled || cleaning) ? 0.55 : 1)
            }
        }
    }
}

struct DeviceCpuSparkline: View {
    let values: [Int]
    let color: Color

    private let width: CGFloat = 68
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
    let isPaused: Bool
    let now: Date
    let deleting: Bool
    let busy: Bool
    let onDelete: () -> Void
    var onResumePause: (() -> Void)? = nil

    private var canDelete: Bool { !isCurrent && !isHost }
    private var subtitle: String { DevicePresentation.hardwareSubtitle(device) }

    var body: some View {
        if device.online {
            onlineCard
        } else {
            offlineCard
        }
    }

    private var onlineCard: some View {
        let telemetry = device.telemetry
        let cpuPct = telemetry?.cpuPercent ?? 0
        let memPct = telemetry?.memPercent ?? 0
        let highLoad = telemetry != nil && (cpuPct >= 85 || memPct >= 88)
        let engines = device.engines.map(DevicePresentation.engineLabel)

        return VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: DevicePresentation.symbol(for: device.platform))
                    .font(.system(size: 16, weight: .medium))
                    .foregroundStyle(Theme.brand)
                    .frame(width: 36, height: 36)
                    .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 10, style: .continuous))

                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 6) {
                        Text(device.name)
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundStyle(Theme.foreground)
                            .lineLimit(1)
                        if isCurrent {
                            Text("本机")
                                .font(.system(size: 10.5, weight: .medium))
                                .foregroundStyle(Theme.brandInk)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2)
                                .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
                        }
                        if highLoad {
                            Text("高负载")
                                .font(.system(size: 10.5, weight: .semibold))
                                .foregroundStyle(Theme.danger)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2)
                                .background(Theme.danger.opacity(0.12), in: RoundedRectangle(cornerRadius: 5, style: .continuous))
                        }
                    }
                    if !subtitle.isEmpty {
                        Text(subtitle)
                            .font(.system(size: 11.5))
                            .foregroundStyle(Theme.muted)
                            .lineLimit(1)
                    }
                }

                Spacer(minLength: 4)

                HStack(spacing: 6) {
                    HStack(spacing: 5) {
                        Circle()
                            .fill(isPaused ? Theme.approval : Theme.success)
                            .frame(width: 6, height: 6)
                        Text(isPaused ? "已暂停" : "在线")
                            .font(.system(size: 11.5, weight: .medium))
                    }
                    .foregroundStyle(isPaused ? Theme.approval : Theme.success)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 4)
                    .background(isPaused ? Theme.approvalSoft : Theme.successSoft, in: Capsule())

                    if canDelete {
                        Button(action: onDelete) {
                            Image(systemName: "trash")
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(Theme.muted)
                                .frame(width: 28, height: 28)
                                .background(Theme.wash, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                        .buttonStyle(.plain)
                        .disabled(busy)
                        .opacity(busy ? 0.5 : 1)
                        .help("断开并删除设备")
                        .accessibilityLabel("删除 \(device.name)")
                    }
                }
            }

            if let t = telemetry {
                telemetryBlock(t)
            } else {
                Text("等待负载上报…")
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.muted)
                    .frame(maxWidth: .infinity, minHeight: 58)
                    .background(Theme.wash, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            }

            HStack(spacing: 8) {
                HStack(spacing: 6) {
                    if device.activeSessions > 0 {
                        Text("\(device.activeSessions) 个 Agent 运行中")
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(Theme.brandInk)
                            .padding(.horizontal, 7)
                            .padding(.vertical, 2.5)
                            .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                    } else {
                        Text("Agent 空闲")
                            .font(.system(size: 11.5))
                            .foregroundStyle(Theme.muted)
                    }
                    if !engines.isEmpty {
                        Text("· \(engines.prefix(3).joined(separator: " / "))")
                            .font(.system(size: 11.5))
                            .foregroundStyle(Theme.muted)
                            .lineLimit(1)
                    }
                }
                Spacer(minLength: 4)
                if let t = telemetry {
                    Text(DevicePresentation.formatUptime(t.uptimeSec))
                        .font(.system(size: 11.5))
                        .foregroundStyle(Theme.muted)
                        .monospacedDigit()
                }
            }

            if isCurrent && isPaused, let onResumePause {
                HStack {
                    Text("设备控制当前已暂停")
                        .font(.system(size: 11.5))
                        .foregroundStyle(Theme.approval)
                    Spacer()
                    Button("恢复控制", action: onResumePause)
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(Theme.brandInk)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 4)
                        .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                        .buttonStyle(.plain)
                }
                .padding(.top, 2)
            }
        }
        .padding(15)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .strokeBorder(highLoad ? Theme.danger.opacity(0.45) : Theme.borderStrong, lineWidth: 1)
        )
    }

    private func telemetryBlock(_ t: DeviceTelemetry) -> some View {
        let cpuTone = DevicePresentation.toneColor(percent: t.cpuPercent)
        let memPct = t.memPercent
        let memTone = DevicePresentation.toneColor(percent: memPct)
        let diskPct = t.diskPercent
        let diskFree = t.diskFreeBytes

        return VStack(alignment: .leading, spacing: 10) {
            VStack(alignment: .leading, spacing: 5) {
                HStack(spacing: 8) {
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Text("CPU")
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(Theme.foreground.opacity(0.82))
                        Text("\(t.cpuPercent)%")
                            .font(.system(size: 11.5, weight: .semibold, design: .monospaced))
                            .foregroundStyle(cpuTone)
                            .monospacedDigit()
                        if let avg = t.loadAvg, avg.count == 3 {
                            let formatted = avg.map { String(format: "%.2f", $0) }.joined(separator: " ")
                            Text("Load \(formatted)")
                                .font(.system(size: 11, design: .monospaced))
                                .foregroundStyle(Theme.muted)
                                .lineLimit(1)
                        }
                    }
                    Spacer(minLength: 4)
                    if t.cpuHistory.count >= 2 {
                        DeviceCpuSparkline(values: t.cpuHistory, color: cpuTone)
                    }
                }
                DeviceMetricBar(percent: t.cpuPercent, color: cpuTone)
            }

            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 5) {
                    HStack {
                        Text("内存")
                            .font(.system(size: 11.5))
                            .foregroundStyle(Theme.muted)
                        Spacer(minLength: 4)
                        Text(DevicePresentation.formatMemPair(used: t.memUsedBytes, total: t.memTotalBytes))
                            .font(.system(size: 11.5, weight: .medium, design: .monospaced))
                            .foregroundStyle(Theme.foreground)
                            .monospacedDigit()
                    }
                    DeviceMetricBar(percent: memPct, color: memTone)
                }

                if let diskPct, let diskFree {
                    let diskTone = DevicePresentation.toneColor(percent: diskPct)
                    let diskLabel = t.diskMount.flatMap { $0.isEmpty ? nil : "磁盘 \($0)" } ?? "磁盘"
                    VStack(alignment: .leading, spacing: 5) {
                        HStack {
                            Text(diskLabel)
                                .font(.system(size: 11.5))
                                .foregroundStyle(Theme.muted)
                                .lineLimit(1)
                            Spacer(minLength: 4)
                            Text("余 \(DevicePresentation.formatBytesCompact(diskFree))")
                                .font(.system(size: 11.5, weight: .medium, design: .monospaced))
                                .foregroundStyle(Theme.foreground)
                                .monospacedDigit()
                        }
                        DeviceMetricBar(percent: diskPct, color: diskTone)
                    }
                }
            }
        }
        .padding(11)
        .background(Theme.wash, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    private var offlineCard: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: DevicePresentation.symbol(for: device.platform))
                    .font(.system(size: 16, weight: .medium))
                    .foregroundStyle(Theme.muted)
                    .frame(width: 36, height: 36)
                    .background(Theme.wash, in: RoundedRectangle(cornerRadius: 10, style: .continuous))

                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 6) {
                        Text(device.name)
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundStyle(Theme.foreground.opacity(0.8))
                            .lineLimit(1)
                        Text(DevicePresentation.platformTag(for: device.platform))
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(Theme.muted)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(Theme.wash, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
                    }
                    if !subtitle.isEmpty {
                        Text(subtitle)
                            .font(.system(size: 11.5))
                            .foregroundStyle(Theme.muted)
                            .lineLimit(1)
                    }
                }

                Spacer(minLength: 4)

                if canDelete {
                    Button(action: onDelete) {
                        HStack(spacing: 4) {
                            Image(systemName: "trash")
                                .font(.system(size: 11, weight: .medium))
                            Text(deleting ? "删除中…" : "删除")
                                .font(.system(size: 12, weight: .medium))
                        }
                        .foregroundStyle(Theme.danger)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 6)
                        .background(Theme.danger.opacity(0.11), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                    .buttonStyle(.plain)
                    .disabled(busy)
                    .opacity(busy ? 0.5 : 1)
                }
            }

            Divider().overlay(Theme.border)

            HStack {
                HStack(spacing: 6) {
                    Circle()
                        .fill(Theme.muted.opacity(0.75))
                        .frame(width: 6, height: 6)
                    Text(DevicePresentation.formatOfflineSince(device.lastSeenDate, now: now))
                        .font(.system(size: 11.5))
                        .foregroundStyle(Theme.muted)
                }
                Spacer(minLength: 4)
                if let used = device.telemetry?.diskUsedBytes,
                   let total = device.telemetry?.diskTotalBytes,
                   total > 0 {
                    Text("磁盘上次 \(DevicePresentation.formatMemPair(used: used, total: total))")
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(Theme.muted)
                        .monospacedDigit()
                }
            }
        }
        .padding(15)
        .background(Theme.secondary.opacity(0.55), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .strokeBorder(Theme.borderStrong, style: StrokeStyle(lineWidth: 1, dash: [5, 4]))
        )
    }
}

struct DeviceClientRow: View {
    let device: ManagedDevice
    let now: Date
    let deleting: Bool
    let busy: Bool
    let onDelete: () -> Void

    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: DevicePresentation.symbol(for: device.platform))
                .font(.system(size: 15, weight: .medium))
                .foregroundStyle(device.online ? Theme.brand : Theme.muted)
                .frame(width: 32, height: 32)
                .background(device.online ? Theme.brandSoft : Theme.wash, in: RoundedRectangle(cornerRadius: 9, style: .continuous))

            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(device.name)
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(Theme.foreground)
                        .lineLimit(1)
                    if device.isCurrent {
                        Text("当前设备")
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(Theme.brandInk)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
                    }
                }
                HStack(spacing: 6) {
                    Circle()
                        .fill(device.online ? Theme.success : Theme.muted.opacity(0.75))
                        .frame(width: 6, height: 6)
                    Text(device.online ? "在线" : DevicePresentation.formatOfflineSince(device.lastSeenDate, now: now))
                        .font(.system(size: 11.5))
                        .foregroundStyle(Theme.muted)
                }
            }

            Spacer(minLength: 4)

            if !device.isCurrent {
                Button(action: onDelete) {
                    HStack(spacing: 4) {
                        Image(systemName: "trash")
                            .font(.system(size: 11, weight: .medium))
                        Text(deleting ? "删除中…" : "删除")
                            .font(.system(size: 12, weight: .medium))
                    }
                    .foregroundStyle(Theme.danger)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(Theme.wash, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                }
                .buttonStyle(.plain)
                .disabled(busy)
                .opacity(busy ? 0.5 : 1)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 12)
        .opacity(device.online ? 1 : 0.84)
    }
}

struct DevicesUnifiedList: View {
    let devices: [ManagedDevice]
    let localDeviceID: String?
    let hostDeviceID: String?
    let localPaused: Bool
    let now: Date
    let pendingDeleteID: String?
    let cleaning: Bool
    let onDelete: (ManagedDevice) -> Void
    var onResumePause: (() -> Void)? = nil

    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var sizeClass
    #endif

    private var computers: [ManagedDevice] {
        devices.filter(\.isComputer)
    }

    private var clients: [ManagedDevice] {
        devices.filter { !$0.isComputer }
    }

    private var gridColumns: [GridItem] {
        #if os(iOS)
        if sizeClass == .compact {
            return [GridItem(.flexible(), spacing: 12, alignment: .top)]
        }
        #endif
        return [GridItem(.adaptive(minimum: 310), spacing: 12, alignment: .top)]
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            if !computers.isEmpty {
                LazyVGrid(columns: gridColumns, spacing: 12) {
                    ForEach(computers) { device in
                        let isCurrent = device.isCurrent || (localDeviceID?.isEmpty == false && device.deviceId == localDeviceID)
                        let isHost = device.isHost || (hostDeviceID?.isEmpty == false && device.deviceId == hostDeviceID)
                        DeviceComputerCard(
                            device: device,
                            isCurrent: isCurrent,
                            isHost: isHost,
                            isPaused: isCurrent && localPaused,
                            now: now,
                            deleting: pendingDeleteID == device.id,
                            busy: cleaning || pendingDeleteID != nil,
                            onDelete: { onDelete(device) },
                            onResumePause: onResumePause
                        )
                    }
                }
            }

            if !clients.isEmpty {
                VStack(spacing: 0) {
                    ForEach(Array(clients.enumerated()), id: \.element.id) { index, client in
                        DeviceClientRow(
                            device: client,
                            now: now,
                            deleting: pendingDeleteID == client.id,
                            busy: cleaning || pendingDeleteID != nil,
                            onDelete: { onDelete(client) }
                        )
                        if index < clients.count - 1 {
                            Divider().overlay(Theme.border).padding(.leading, 58)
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
