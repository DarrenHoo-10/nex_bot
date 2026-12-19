import Observation
import SwiftUI
import NexClientKit

struct AboutSettingsView: View {
    let workspace: WorkspaceStore
    @Environment(\.openURL) private var openURL
    @Environment(IOSAppUpdater.self) private var updater

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            VStack(alignment: .leading, spacing: 16) {
                HStack(spacing: 14) {
                    BrandMark(size: 42)
                    VStack(alignment: .leading, spacing: 4) {
                        HStack(spacing: 8) {
                            Text("NexBot").font(.headline)
                            Text(updater.current.isEmpty ? "—" : "v\(updater.current)")
                                .font(.caption.monospaced().weight(.medium))
                                .foregroundStyle(Theme.brandInk)
                                .padding(.horizontal, 8).padding(.vertical, 2)
                                .background(Theme.brandSoft, in: Capsule())
                        }
                        Text("iOS 原生客户端").font(.footnote).foregroundStyle(Theme.muted)
                    }
                    Spacer()
                }
                Divider().overlay(Theme.hairline)
                if updater.isStoreDistribution {
                    if let storeURL = updater.appStoreURL {
                        Button("在 App Store 检查更新") { openURL(storeURL) }
                            .buttonStyle(PillButtonStyle())
                    } else {
                        Text("通过 TestFlight 或 App Store 获取更新").foregroundStyle(Theme.muted)
                    }
                } else {
                    if updater.checking {
                        HStack(spacing: 8) { ProgressView(); Text("正在检查更新…").foregroundStyle(Theme.muted) }
                    } else if let error = updater.error {
                        Text("检查更新失败：\(error)").foregroundStyle(Theme.danger)
                    } else if let offer = updater.offer {
                        Label("新版本 \(offer.version) 可用", systemImage: "arrow.down.circle.fill").foregroundStyle(Theme.brand)
                    } else if updater.checked {
                        Text("已是最新版").foregroundStyle(Theme.muted)
                    }
                    HStack(spacing: 10) {
                        Button("检查更新") { Task { await updater.check(workspace.client) } }
                            .buttonStyle(PillButtonStyle()).disabled(updater.checking)
                        if let offer = updater.offer, !updater.checking {
                            Button("下载更新") { openURL(offer.url) }.buttonStyle(PillButtonStyle(primary: true))
                        }
                    }
                }
            }
            .padding(16)
            .cardStyle(radius: IOSToneRadius.lg)

            VStack(alignment: .leading, spacing: 6) {
                Text("字体")
                    .font(.footnote.weight(.semibold))
                    .foregroundStyle(Theme.foreground)
                Text("本软件使用了 MiSans 字体（小米，依 MiSans 字体知识产权许可协议使用）与 Inter（SIL Open Font License 1.1）")
                    .font(.footnote)
                    .foregroundStyle(Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .padding(16)
            .frame(maxWidth: .infinity, alignment: .leading)
            .cardStyle(radius: IOSToneRadius.lg)

            Link(destination: privacyURL) {
                HStack {
                    Text("隐私政策").foregroundStyle(Theme.foreground)
                    Spacer()
                    Image(systemName: "arrow.up.right").font(.caption.weight(.medium)).foregroundStyle(Theme.muted)
                }
                .padding(16)
                .frame(maxWidth: .infinity, alignment: .leading)
                .cardStyle(radius: IOSToneRadius.lg)
            }
            .buttonStyle(.plain)
        }.font(.subheadline)
    }

    private var privacyURL: URL {
        URL(string: "\(workspace.client.origin.string)/privacy.html") ?? URL(string: "\(CoreOrigin.defaultString)/privacy.html")!
    }
}

@MainActor @Observable
final class IOSAppUpdater {
    /// True when packaged for TestFlight or App Store (must not prompt or link to external .ipa files or external signup).
    static var isStoreChannel: Bool {
        let raw = (Bundle.main.object(forInfoDictionaryKey: "NexBotDistributionChannel") as? String ?? "")
            .trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return raw == "appstore" || raw == "testflight"
    }
    let current = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? ""
    let isStoreDistribution = IOSAppUpdater.isStoreChannel
    let appStoreURL: URL? = {
        let raw = (Bundle.main.object(forInfoDictionaryKey: "NexBotAppStoreURL") as? String ?? "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        guard !raw.isEmpty, let url = URL(string: raw), url.scheme == "https" else { return nil }
        return url
    }()
    private(set) var checking = false
    private(set) var checked = false
    private(set) var offer: ClientUpdateOffer?
    private(set) var error: String?
    private var nextCheck = Date.distantPast

    func checkIfDue(_ client: CoreClient) async -> ClientUpdateOffer? {
        guard !isStoreDistribution, Date() >= nextCheck else { return nil }
        return await check(client)
    }

    @discardableResult
    func check(_ client: CoreClient) async -> ClientUpdateOffer? {
        guard !isStoreDistribution, !checking else { return nil }
        checking = true
        error = nil
        defer { checking = false }
        do {
            let latest = try await client.clientUpdate(platform: "ios", current: current)
            guard !Task.isCancelled else { return nil }
            offer = latest
            checked = true
            nextCheck = Date().addingTimeInterval(6 * 60 * 60)
            return latest
        } catch {
            if !Task.isCancelled { self.error = coreMessage(error) }
            return nil
        }
    }
}
