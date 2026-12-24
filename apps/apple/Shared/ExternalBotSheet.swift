import SwiftUI
import NexClientKit

#if os(macOS)
import AppKit
#else
import UIKit
#endif

private struct ExternalBotOption: Identifiable {
    let id: String
    let name: String
    let vendor: String
    let subtitle: String
    let assetName: String
    let isCircular: Bool

    static let all: [ExternalBotOption] = [
        .init(id: "grok", name: "Grok Bot", vendor: "xAI", subtitle: "xAI · 自动关联云电脑", assetName: "external-grok", isCircular: false),
        .init(id: "muse", name: "Muse", vendor: "Meta", subtitle: "Meta · 实时监听助手", assetName: "external-muse", isCircular: true),
        .init(id: "dot", name: "Dot", vendor: "OpenAI", subtitle: "OpenAI · 定时巡检助手", assetName: "external-dot", isCircular: true),
    ]
}

struct ExternalBotSheet: View {
    let workspace: WorkspaceStore
    var initialPlatform: String? = nil
    var rebindBotID: String? = nil
    let onConnected: (String) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var selectedPlatform: String?
    @State private var pairing: CoreClient.ExternalBotPairingStart?
    @State private var status: CoreClient.ExternalBotPairingStatus?
    @State private var loading = false
    @State private var copied = false
    @State private var generation = 0
    @State private var copyGeneration = 0
    @State private var errorText: String?

    private var selectedOption: ExternalBotOption? {
        ExternalBotOption.all.first { $0.id == selectedPlatform }
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider().opacity(0.35)
            if let option = selectedOption {
                setupBody(option)
            } else {
                pickerBody
            }
        }
        #if os(macOS)
        .frame(width: 440)
        #else
        .presentationDetents([.medium, .large])
        #endif
        .background(Theme.card)
        .onAppear {
            if let initialPlatform, selectedPlatform == nil {
                selectedPlatform = initialPlatform
            }
        }
        .task(id: "\(selectedPlatform ?? ""):\(generation)") {
            guard let platform = selectedPlatform else { return }
            await startPairing(platform)
        }
        .task(id: copyGeneration) {
            guard copied else { return }
            do { try await Task.sleep(for: .seconds(2)) } catch { return }
            if !Task.isCancelled { copied = false }
        }
        .task(id: pairing?.code) {
            guard let code = pairing?.code else { return }
            var linkedDeadline: Date?
            while !Task.isCancelled {
                do { try await Task.sleep(for: .milliseconds(2500)) } catch { return }
                if let linkedDeadline, Date() >= linkedDeadline { return }
                guard !Task.isCancelled, pairing?.code == code else { return }
                guard let next = try? await workspace.client.externalBotPairingStatus(code: code) else { continue }
                guard !Task.isCancelled, pairing?.code == code else { return }
                status = next
                if next.status == "expired" { return }
                if next.status == "paired" {
                    if linkedDeadline == nil { _ = await workspace.refresh() }
                    let waitingGrokDevice = selectedPlatform == "grok" && next.linkedDeviceId == nil
                    let signalLive = next.signalLastSeenAt.map { Date().timeIntervalSince1970 * 1000 - $0 < 120_000 } ?? false
                    let waitingMuseSignal = selectedPlatform == "muse" && !signalLive && next.checkinEveryMinutes == nil
                    let waitingDotCheckin = selectedPlatform == "dot" && next.checkinEveryMinutes == nil
                    guard waitingGrokDevice || waitingMuseSignal || waitingDotCheckin else { return }
                    if linkedDeadline == nil { linkedDeadline = Date().addingTimeInterval(60) }
                }
            }
        }
    }

    private var header: some View {
        HStack {
            if selectedPlatform != nil && rebindBotID == nil {
                Button {
                    selectedPlatform = nil
                    pairing = nil
                    status = nil
                    errorText = nil
                } label: {
                    Image(systemName: "chevron.left")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(Theme.foreground)
                        .frame(width: 30, height: 30).hitSlop()
                }
                .buttonStyle(.plain)
                .accessibilityLabel("返回")
            } else {
                Color.clear.frame(width: 30, height: 30)
            }
            Spacer()
            Text(selectedOption.map { "接入 \($0.name)" } ?? "外部 Bot")
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(Theme.foreground)
            Spacer()
            Button { dismiss() } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 14, weight: .medium))
                    .foregroundStyle(Theme.muted)
                    .frame(width: 30, height: 30).hitSlop()
            }
            .buttonStyle(.plain)
            .accessibilityLabel("关闭")
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 14)
    }

    private var pickerBody: some View {
        HStack(spacing: 10) {
            ForEach(ExternalBotOption.all) { item in
                Button {
                    selectedPlatform = item.id
                } label: {
                    VStack(spacing: 10) {
                        avatarView(item, size: 60)
                        VStack(spacing: 4) {
                            Text(item.name)
                                .font(.system(size: 15, weight: .semibold))
                                .foregroundStyle(Theme.foreground)
                            Text(item.subtitle)
                                .font(.system(size: 11.5))
                                .foregroundStyle(Theme.muted)
                                .multilineTextAlignment(.center)
                        }
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 20)
                    .padding(.horizontal, 8)
                    .background(Theme.foreground.opacity(0.05), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(Theme.foreground.opacity(0.09), lineWidth: 1))
                }
                .buttonStyle(.plain)
            }
        }
        .padding(16)
    }

    private func setupBody(_ option: ExternalBotOption) -> some View {
        let isPaired = status?.status == "paired" && status?.botId != nil
        let isExpired = status?.status == "expired"
        return VStack(spacing: 16) {
            VStack(spacing: 8) {
                avatarView(option, size: 68)
                Text(option.name)
                    .font(.system(size: 17, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
                Text(option.vendor)
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(Theme.muted)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 2)
                    .background(Theme.foreground.opacity(0.07), in: Capsule())
            }

            VStack(alignment: .leading, spacing: 10) {
                HStack {
                    Text("复制发送给 \(option.name)")
                        .font(.system(size: 13))
                        .foregroundStyle(Theme.muted)
                    Spacer()
                    Button {
                        if let text = pairing?.instruction {
                            copyToClipboard(text)
                            copied = true
                            copyGeneration += 1
                        }
                    } label: {
                        Text(copied ? "已复制" : "复制")
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 6)
                            .background(Theme.brand, in: Capsule())
                    }
                    .buttonStyle(.plain)
                    .disabled(pairing == nil || loading)
                }

                Text(loading ? "正在生成配对码…" : (pairing?.instruction ?? errorText ?? "加载失败"))
                    .font(.system(size: 12.5, design: .monospaced))
                    .foregroundStyle(Theme.foreground)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(12)
                    .background(Theme.background.opacity(0.75), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.foreground.opacity(0.08), lineWidth: 1))
            }
            .padding(14)
            .background(Theme.foreground.opacity(0.05), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(Theme.foreground.opacity(0.08), lineWidth: 1))

            HStack {
                if isPaired, let botID = status?.botId {
                    let signalLive = status?.signalLastSeenAt.map { Date().timeIntervalSince1970 * 1000 - $0 < 120_000 } ?? false
                    let pairedText: String = if status?.linkedDeviceId != nil {
                        "已连接 · 已关联云电脑"
                    } else if option.id == "muse" {
                        if signalLive {
                            "已连接 · 实时监听中"
                        } else if let mins = status?.checkinEveryMinutes {
                            "已连接 · 每 \(mins) 分钟巡检"
                        } else {
                            "已配对 · 等待监听就绪…"
                        }
                    } else if option.id == "grok" {
                        "已配对 · 等待关联云电脑…"
                    } else if let mins = status?.checkinEveryMinutes {
                        "已连接 · 每 \(mins) 分钟巡检"
                    } else if option.id == "dot" {
                        "已配对 · 等待巡检就绪…"
                    } else {
                        "已连接"
                    }
                    HStack(spacing: 8) {
                        Circle().fill(Color.green).frame(width: 8, height: 8)
                        Text(pairedText)
                            .font(.system(size: 13, weight: .medium))
                            .foregroundStyle(Theme.foreground)
                    }
                    Spacer()
                    Button {
                        dismiss()
                        onConnected(botID)
                    } label: {
                        Text("开始对话")
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 6)
                            .background(Theme.brand, in: Capsule())
                    }
                    .buttonStyle(.plain)
                } else {
                    HStack(spacing: 8) {
                        Circle().fill(isExpired ? Theme.danger : Theme.brand).frame(width: 8, height: 8)
                        Text(isExpired ? "配对码已过期" : "等待接入…")
                            .font(.system(size: 13, weight: .medium))
                            .foregroundStyle(Theme.foreground)
                    }
                    Spacer()
                    Button {
                        generation += 1
                    } label: {
                        Text("换码")
                            .font(.system(size: 12.5))
                            .foregroundStyle(Theme.muted)
                    }
                    .buttonStyle(.plain)
                    .disabled(loading)
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 12)
            .background(Theme.foreground.opacity(0.05), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.foreground.opacity(0.08), lineWidth: 1))
        }
        .padding(20)
    }

    @ViewBuilder
    private func avatarView(_ option: ExternalBotOption, size: CGFloat) -> some View {
        if option.isCircular {
            Image(option.assetName)
                .resizable()
                .scaledToFill()
                .frame(width: size, height: size)
                .clipShape(Circle())
                .overlay(Circle().strokeBorder(Theme.foreground.opacity(0.12), lineWidth: 1))
        } else {
            Image(option.assetName)
                .resizable()
                .scaledToFill()
                .frame(width: size, height: size)
                .clipShape(RoundedRectangle(cornerRadius: size * 0.25, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: size * 0.25, style: .continuous).strokeBorder(Theme.foreground.opacity(0.12), lineWidth: 1))
        }
    }

    private func startPairing(_ platform: String) async {
        guard !Task.isCancelled else { return }
        pairing = nil
        loading = true
        errorText = nil
        copied = false
        status = nil
        do {
            let result = try await workspace.client.startExternalBotPairing(platform: platform, botID: rebindBotID)
            guard !Task.isCancelled, platform == selectedPlatform else { return }
            pairing = result
        } catch is CancellationError {
            return
        } catch {
            guard !Task.isCancelled, platform == selectedPlatform else { return }
            pairing = nil
            errorText = error.localizedDescription
        }
        loading = false
    }

    private func copyToClipboard(_ value: String) {
        #if os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(value, forType: .string)
        #else
        UIPasteboard.general.string = value
        #endif
    }
}

/// Lightweight native menu shown when tapping an external bot's avatar.
/// Shows wake/sleep controls when linked to a cloud computer (Grok Bot), or live
/// signal/checkin status and one-tap rebind for signal-hook bots (Muse).
struct ExternalBotDeviceMenu<MenuLabel: View>: View {
    let workspace: WorkspaceStore
    let botID: String
    var onOpenDevices: (() -> Void)? = nil
    var onEditAvatar: (() -> Void)? = nil
    @ViewBuilder var label: () -> MenuLabel
    @State private var busy = false
    @State private var errorText: String?
    @State private var showRebind = false

    private var bot: Bot? { workspace.bot(botID) }
    private var deviceID: String? { bot?.externalLinkedDeviceID }
    private var online: Bool { deviceID.map { workspace.isDeviceOnline($0) } ?? false }
    private var deviceName: String { bot.map { workspace.linkedDeviceName(for: $0) } ?? "Grok 云电脑" }
    private var wakeFailed: Bool { bot?.externalWakeStatus == "failed" }
    private var connected: Bool { workspace.connection == .connected }

    private var deviceStatusText: String {
        if busy { return online ? "正在休眠…" : "唤醒中…" }
        if online { return "在线" }
        if wakeFailed { return "唤醒失效" }
        return "休眠"
    }

    private var signalStatusText: String {
        if bot?.isExternalSignalLive == true { return "实时监听" }
        if let mins = bot?.externalCheckinEveryMinutes { return "每 \(mins) 分钟巡检" }
        return "未在监听"
    }

    private var headerTitle: String {
        if deviceID != nil {
            return "\(deviceName) · \(deviceStatusText)"
        }
        return "\(bot?.name ?? "外部 Bot") · \(signalStatusText)"
    }

    @ViewBuilder private var menuItems: some View {
        Section(headerTitle) {
            if let deviceID {
                if online {
                    Button {
                        Task { await performSleep(deviceID) }
                    } label: {
                        Label(busy ? "正在休眠…" : "休眠设备", systemImage: "moon")
                    }
                    .disabled(busy || !connected)
                } else {
                    Button {
                        Task { await performWake(deviceID) }
                    } label: {
                        Label(busy ? "唤醒中…" : (wakeFailed ? "重新唤醒" : "唤醒设备"), systemImage: "power")
                    }
                    .disabled(busy || !connected)
                }
                if let onOpenDevices {
                    Button {
                        onOpenDevices()
                    } label: {
                        Label("查看设备", systemImage: "desktopcomputer")
                    }
                }
            } else if bot?.externalPlatform != nil {
                Button {
                    showRebind = true
                } label: {
                    Label("重新配对", systemImage: "arrow.clockwise")
                }
            }
        }
        if let onEditAvatar {
            Divider()
            Button {
                onEditAvatar()
            } label: {
                Label("更换头像", systemImage: "photo")
            }
            .disabled(busy)
        }
        if let message = errorText ?? bot?.externalWakeNotice {
            Divider()
            Text(message)
        }
    }

    var body: some View {
        // Render `label()` outside SwiftUI `Menu`: on macOS `.menuStyle(.borderlessButton)` bridges to
        // AppKit `NSPopUpButton`, which extracts raw raster `NSImage` assets from the label and drops
        // `.resizable()` / `.frame()` / `.clipShape()`, blowing up external bot avatars to their raw PNG size.
        label()
            .accessibilityHidden(true)
            .overlay {
                GeometryReader { geo in
                    Menu {
                        menuItems
                    } label: {
                        Color.clear
                            .frame(width: max(1, geo.size.width), height: max(1, geo.size.height))
                            .contentShape(Rectangle())
                    }
                    .menuStyle(.borderlessButton)
                    #if os(macOS)
                    .menuIndicator(.hidden)
                    #endif
                    .fixedSize()
                    .accessibilityLabel(deviceID != nil ? "\(bot?.name ?? "Grok Bot") 设备操作" : "\(bot?.name ?? "外部 Bot") 连接状态")
                }
            }
            .onChange(of: online) { _, isOnline in
                if isOnline { errorText = nil }
            }
        .sheet(isPresented: $showRebind) {
            ExternalBotSheet(workspace: workspace, initialPlatform: bot?.externalPlatform, rebindBotID: botID) { _ in }
        }
    }

    private func performWake(_ deviceID: String) async {
        busy = true
        errorText = nil
        do {
            try await workspace.wakeExternalDevice(deviceID: deviceID)
        } catch {
            errorText = error.localizedDescription
        }
        busy = false
    }

    private func performSleep(_ deviceID: String) async {
        busy = true
        errorText = nil
        do {
            try await workspace.sleepExternalDevice(deviceID: deviceID)
        } catch {
            errorText = error.localizedDescription
        }
        busy = false
    }
}
