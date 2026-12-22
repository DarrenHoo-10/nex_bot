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
        .init(id: "muse", name: "Muse", vendor: "Meta", subtitle: "Meta · 个人云端助手", assetName: "external-muse", isCircular: true),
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
                    guard selectedPlatform == "grok", next.linkedDeviceId == nil else { return }
                    if linkedDeadline == nil { linkedDeadline = Date().addingTimeInterval(60) }
                }
            }
        }
    }

    private var header: some View {
        HStack {
            if selectedPlatform != nil && initialPlatform == nil {
                Button {
                    selectedPlatform = nil
                    pairing = nil
                    status = nil
                    errorText = nil
                } label: {
                    Image(systemName: "chevron.left")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(Theme.foreground)
                        .frame(width: 30, height: 30)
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
                    .frame(width: 30, height: 30)
            }
            .buttonStyle(.plain)
            .accessibilityLabel("关闭")
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 14)
    }

    private var pickerBody: some View {
        HStack(spacing: 14) {
            ForEach(ExternalBotOption.all) { item in
                Button {
                    selectedPlatform = item.id
                } label: {
                    VStack(spacing: 12) {
                        avatarView(item, size: 74)
                        VStack(spacing: 4) {
                            Text(item.name)
                                .font(.system(size: 16, weight: .semibold))
                                .foregroundStyle(Theme.foreground)
                            Text(item.subtitle)
                                .font(.system(size: 12))
                                .foregroundStyle(Theme.muted)
                                .multilineTextAlignment(.center)
                        }
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 24)
                    .padding(.horizontal, 12)
                    .background(Theme.foreground.opacity(0.05), in: RoundedRectangle(cornerRadius: 20, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 20, style: .continuous).strokeBorder(Theme.foreground.opacity(0.09), lineWidth: 1))
                }
                .buttonStyle(.plain)
            }
        }
        .padding(20)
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
                    HStack(spacing: 8) {
                        Circle().fill(Color.green).frame(width: 8, height: 8)
                        Text(status?.linkedDeviceId != nil ? "已连接 · 已关联云电脑" : "已连接")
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

/// Quick wake/sleep sheet shown when tapping a linked external bot's avatar.
struct ExternalBotDeviceSheet: View {
    let workspace: WorkspaceStore
    let botID: String
    var onEditAvatar: (() -> Void)? = nil
    var onDismiss: () -> Void
    @State private var busy = false
    @State private var errorText: String?

    private var bot: Bot? { workspace.bot(botID) }
    private var deviceID: String? { bot?.externalLinkedDeviceID }
    private var online: Bool { deviceID.map { workspace.isDeviceOnline($0) } ?? false }
    private var deviceName: String { bot.map { workspace.linkedDeviceName(for: $0) } ?? "Grok 云电脑" }
    private var wakeFailed: Bool { bot?.externalWakeStatus == "failed" }
    private var connected: Bool { workspace.connection == .connected }

    private var statusText: String {
        if busy { return online ? "正在休眠…" : "唤醒中…" }
        if online { return "在线" }
        if wakeFailed { return "唤醒失效" }
        return "休眠中"
    }

    private var statusColor: Color {
        if busy { return Theme.brand }
        if online { return Theme.success }
        if wakeFailed { return Theme.danger }
        return Theme.muted
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 12) {
                if let bot {
                    AgentAvatar(appearance: .of(bot, in: workspace.bots), size: 42, showsBadge: false)
                }
                VStack(alignment: .leading, spacing: 3) {
                    Text(deviceName)
                        .font(Theme.font(15, weight: .semibold))
                        .foregroundStyle(Theme.foreground)
                        .lineLimit(1)
                    HStack(spacing: 6) {
                        Circle().fill(statusColor).frame(width: 7, height: 7)
                        Text(statusText)
                            .font(Theme.font(12.5))
                            .foregroundStyle(Theme.muted)
                    }
                }
                Spacer(minLength: 0)
            }

            if let message = errorText ?? bot?.externalWakeNotice {
                Text(message)
                    .font(Theme.font(12.5))
                    .foregroundStyle(Theme.danger)
                    .fixedSize(horizontal: false, vertical: true)
            }

            HStack(spacing: 8) {
                if let onEditAvatar {
                    Button("更换头像") {
                        onEditAvatar()
                    }
                    .buttonStyle(.plain)
                    .font(Theme.font(13, weight: .medium))
                    .foregroundStyle(Theme.foreground)
                    .padding(.horizontal, 12).padding(.vertical, 8)
                    .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .disabled(busy)
                }
                Spacer(minLength: 0)
                if let deviceID {
                    if online {
                        Button("休眠设备") {
                            Task { await performSleep(deviceID) }
                        }
                        .buttonStyle(.plain)
                        .font(Theme.font(13, weight: .medium))
                        .foregroundStyle(Theme.foreground)
                        .padding(.horizontal, 14).padding(.vertical, 8)
                        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .disabled(busy || !connected)
                    } else {
                        Button {
                            Task { await performWake(deviceID) }
                        } label: {
                            HStack(spacing: 6) {
                                if busy {
                                    ProgressView().controlSize(.small)
                                } else {
                                    Image(systemName: "power").font(.system(size: 12, weight: .semibold))
                                }
                                Text(busy ? "唤醒中…" : "唤醒设备")
                            }
                            .font(Theme.font(13, weight: .semibold))
                            .foregroundStyle(Theme.primaryForeground)
                            .padding(.horizontal, 14).padding(.vertical, 8)
                            .background(Theme.primary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        }
                        .buttonStyle(.plain)
                        .disabled(busy || !connected)
                    }
                }
                Button("关闭") { onDismiss() }
                    .buttonStyle(.plain)
                    .font(Theme.font(13, weight: .medium))
                    .foregroundStyle(Theme.muted)
                    .padding(.horizontal, 10).padding(.vertical, 8)
            }
        }
        .padding(18)
        .onChange(of: online) { _, isOnline in
            if isOnline { errorText = nil }
        }
        #if os(macOS)
        .frame(width: 280)
        #endif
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
