import SwiftUI
import NexClientKit

/// The account drawer of the web UI as a sheet: settings, appearance selector and logout.
struct AccountMenu: View {
    let model: AppModel
    @Bindable var nav: Navigation
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @AppStorage(AppAppearance.storageKey) private var appearanceRaw = AppAppearance.system.rawValue
    @State private var confirmLogout = false
    @State private var editingAvatar = false

    private var appearance: AppAppearance { AppAppearance(rawValue: appearanceRaw) ?? .system }
    private var appearanceBinding: Binding<AppAppearance> {
        Binding(get: { appearance }, set: { appearanceRaw = $0.rawValue })
    }
    private var appearanceIcon: String {
        switch appearance {
        case .system: "circle.lefthalf.filled"
        case .light: "sun.max"
        case .dark: "moon"
        }
    }

    var body: some View {
        VStack(spacing: 14) {
            VStack(spacing: 0) {
                item("gearshape", "设置") { nav.openSettings() }
                Divider().overlay(Theme.hairline).padding(.horizontal, 12)
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 12) {
                        Image(systemName: appearanceIcon).frame(width: 22).foregroundStyle(Theme.muted)
                        Text("外观").font(.subheadline.weight(.medium))
                        Spacer()
                    }
                    IOSToneSegmentedControl(items: AppAppearance.allCases, selection: appearanceBinding, label: \.label)
                        .accessibilityLabel("外观")
                }
                .padding(.horizontal, 12).padding(.vertical, 10)
                Divider().overlay(Theme.hairline).padding(.horizontal, 12).padding(.vertical, 4)
                item("rectangle.portrait.and.arrow.right", "退出当前账号", danger: true) { confirmLogout = true }
            }
            .padding(6)
            .cardStyle()
            AccountIdentityRow(
                workspace: model.workspace,
                onTapAvatar: model.workspace?.state?.userAvatar != nil ? { editingAvatar = true } : nil
            )
                .padding(12)
                .background(Theme.inset, in: RoundedRectangle(cornerRadius: IOSToneRadius.lg, style: .continuous))
        }
        .padding(.horizontal, 16).padding(.top, 20).padding(.bottom, 8)
        .frame(maxHeight: .infinity, alignment: .top)
        .foregroundStyle(Theme.foreground)
        .presentationDetents([.height(430), .large])
        .presentationDragIndicator(.visible)
        .presentationCornerRadius(IOSToneRadius.xl)
        .presentationBackground {
            if reduceTransparency {
                Theme.canvas
            } else {
                ZStack {
                    Rectangle().fill(.ultraThinMaterial)
                    Theme.canvas.opacity(0.82)
                }
            }
        }
        .sheet(isPresented: $editingAvatar) {
            if let workspace = model.workspace { UserAvatarPicker(workspace: workspace) }
        }
        .sheet(isPresented: $confirmLogout) { LogoutConfirmationSheet(model: model, isPresented: $confirmLogout) }
        .onDebugUI { cmd, _ in if cmd == "menulogout" { confirmLogout = true } }
    }

    private func item(_ icon: String, _ title: String, danger: Bool = false, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 12) {
                Image(systemName: icon).frame(width: 22).foregroundStyle(danger ? Theme.danger : Theme.muted)
                Text(title).font(.subheadline.weight(.medium)).foregroundStyle(danger ? Theme.danger : Theme.foreground)
                Spacer()
            }
            .padding(.horizontal, 12).padding(.vertical, 12)
            .contentShape(Rectangle())
        }
        .iosTonePress(.row)
    }
}

struct AccountIdentityRow: View {
    let workspace: WorkspaceStore?
    var onTapAvatar: (() -> Void)? = nil

    var body: some View {
        HStack(spacing: 10) {
            if let onTapAvatar {
                Button(action: onTapAvatar) {
                    UserAvatar(workspace: workspace, size: 36, connected: workspace?.connection == .connected)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("更换头像")
            } else {
                UserAvatar(workspace: workspace, size: 36, connected: workspace?.connection == .connected)
            }
            Text(workspace.map(accountName) ?? "NexorAI 账号")
                .font(.subheadline.weight(.semibold)).foregroundStyle(Theme.foreground).lineLimit(1)
            Spacer()
            Image(systemName: "chevron.up").font(.caption.weight(.semibold)).foregroundStyle(Theme.muted)
        }
    }
}

struct AgentDirectoryAccountButton: View {
    let workspace: WorkspaceStore
    @Environment(Navigation.self) private var nav

    var body: some View {
        Button { nav.showMenu = true } label: {
            AccountIdentityRow(workspace: workspace)
                .padding(.horizontal, 16).padding(.vertical, 8)
                .contentShape(Rectangle())
        }
        .iosTonePress(.row)
        .accessibilityLabel("\(accountName(workspace))，账号菜单")
        .accessibilityValue(workspace.connection == .connected ? "在线" : "正在连接")
    }
}
