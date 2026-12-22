import SwiftUI
import NexClientKit

enum PortraitTheme {
    static let card = Theme.dynamic(light: 0xFFFFFF, dark: 0x191918)
    static let subtle = Theme.dynamic(light: 0xF2F2EF, dark: 0x141413)
    static let ink = Theme.dynamic(light: 0x1A1A17, dark: 0xF0F0EC)
    static let line = Theme.dynamic(light: 0xE6E6E1, dark: 0x252522)
    static let accent = Theme.dynamic(light: 0x1A1A17, dark: 0xEEEEEC)
    static let onAccent = Theme.dynamic(light: 0xFFFFFF, dark: 0x111110)
}

/// The web and Apple clients share transparent cels, registered to the uncropped portrait.
private struct PortraitMotion: View {
    let preset: UserAvatarPreset
    let size: CGFloat
    #if os(iOS)
    var body: some View {
        if let loop = PhonePortraitLoop(preset: preset, size: size) { loop.frame(width: size, height: size) }
    }
    #else
    @State private var frame = 0

    var body: some View {
        if let sheet = PlushArtwork.image("motion-" + preset.rawValue, small: size <= 48) {
            Image(decorative: sheet, scale: 1).resizable()
                .frame(width: size * 8, height: size * 6)
                .offset(x: -CGFloat(frame % 8) * size, y: -CGFloat(frame / 8) * size)
                .frame(width: size, height: size, alignment: .topLeading)
                .clipped()
                .transaction { $0.animation = nil }
                .task {
                    let clock = ContinuousClock()
                    do {
                        while !Task.isCancelled {
                            let start = clock.now
                            for index in 0..<48 {
                                frame = index
                                try await clock.sleep(until: start.advanced(by: .milliseconds((index + 1) * 50)))
                            }
                            frame = 0
                            try await Task.sleep(for: .seconds(4))
                        }
                    } catch { /* Playback ended on dismissal, replay or reduced motion. */ }
                }
        }
    }
    #endif
}

private struct PresetPortrait: View {
    let preset: UserAvatarPreset
    let size: CGFloat
    let animated: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.scenePhase) private var scenePhase
    private var moving: Bool { animated && !reduceMotion && scenePhase == .active }

    var body: some View {
        Group {
            if let image = PlushArtwork.image("user-" + preset.rawValue, small: size <= 48) {
                Image(decorative: image, scale: 1).resizable().scaledToFit()
                    .overlay { if moving { PortraitMotion(preset: preset, size: size) } }
                    .scaleEffect(1.045)
                    .clipShape(Circle())
            } else {
                Image("NexBotMark").resizable().scaledToFit()
            }
        }
        .frame(width: size, height: size)
    }
}

struct UserAvatar: View {
    let workspace: WorkspaceStore?
    let size: CGFloat
    var choice: UserAvatarChoice?
    var animated = true
    var connected: Bool?
    @Environment(ContactPreferences.self) private var preferences: ContactPreferences?

    var body: some View {
        let saved = workspace?.state?.userAvatar
        let moving = (preferences?.motionEnabled ?? true) && animated
        ZStack(alignment: .bottomTrailing) {
            switch choice ?? saved?.appearance ?? .preset(.shades) {
            case .preset(let preset):
                PresetPortrait(preset: preset, size: size, animated: moving).id(preset)
            case .custom(let id):
                CustomAvatarBody(id: id, state: .idle, size: size, workspace: workspace, animated: moving)
                    .id(id)
            }
            if let connected {
                Circle().fill(connected ? Theme.success : Theme.approval)
                    .frame(width: size * 0.28, height: size * 0.28)
                    .overlay(Circle().stroke(Theme.background, lineWidth: 2))
            }
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}

struct EditUserAvatarButton: View {
    let workspace: WorkspaceStore
    var size: CGFloat = 52
    var connected: Bool?
    @State private var editing = false

    var body: some View {
        Button { editing = true } label: {
            UserAvatar(workspace: workspace, size: size, connected: connected)
        }
        .buttonStyle(.plain)
        .accessibilityLabel("更换我的头像")
        .disabled(workspace.state?.userAvatar == nil)
        .sheet(isPresented: $editing) { UserAvatarPicker(workspace: workspace) }
    }
}

struct UserAvatarPicker: View {
    let workspace: WorkspaceStore

    var body: some View {
        if let avatar = workspace.state?.userAvatar {
            UserAvatarEditor(draft: avatar).environment(workspace)
        }
    }
}

private struct UserAvatarEditor: View {
    @State private var draft: UserAvatarPreference
    @State private var replay = 0
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(ContactPreferences.self) private var preferences: ContactPreferences?
    @Environment(WorkspaceStore.self) private var workspace
    @Environment(\.dismiss) private var dismiss
    @State private var saving = false
    @State private var uploading = false
    @State private var error: String?
    private var busy: Bool { saving || uploading }

    init(draft: UserAvatarPreference) {
        _draft = State(initialValue: draft)
    }

    private var customID: String? {
        if case .custom(let id) = draft.appearance { return id }
        return nil
    }

    #if os(macOS)
    private let portraitSize: CGFloat = 158
    #else
    private let portraitSize: CGFloat = 116
    #endif

    @ViewBuilder private var preview: some View {
        let avatar = UserAvatar(workspace: workspace, size: portraitSize, choice: draft.appearance)
        if case .preset = draft.appearance, !reduceMotion, preferences?.motionEnabled != false {
            Button { replay += 1 } label: {
                avatar.id(replay).contentShape(Circle())
            }
            .buttonStyle(.plain).accessibilityLabel("重播头像动效")
        } else {
            avatar
        }
    }

    private var options: some View {
        VStack(spacing: 16) {
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 10), count: 3), spacing: 10) {
                ForEach(UserAvatarPreset.allCases, id: \.self) { preset in
                    let value = UserAvatarChoice.preset(preset)
                    let selected = draft.appearance == value
                    Button {
                        draft.appearance = value
                        error = nil
                    } label: {
                        UserAvatar(workspace: workspace, size: 60, choice: value, animated: false)
                            .modifier(PortraitSelection(selected: selected))
                            .frame(maxWidth: .infinity).padding(.vertical, 8)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(preset.name)
                    .accessibilityAddTraits(selected ? .isSelected : [])
                }
            }
            Divider().overlay(PortraitTheme.line)
            AvatarUpload(account: true, selectedID: customID, onUploadingChange: { uploading = $0 }) {
                error = nil
                draft.appearance = .custom($0)
            }
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text("我的头像").font(.system(size: 17, weight: .semibold))
                Spacer()
                Button { dismiss() } label: {
                    Image(systemName: "xmark").frame(width: 32, height: 32).contentShape(Circle())
                }
                .buttonStyle(.plain).accessibilityLabel("关闭头像选择")
            }
            .padding(.horizontal, 20).padding(.top, 14)
            ScrollView {
                #if os(macOS)
                HStack(spacing: 24) {
                    preview
                        .frame(width: 232).frame(maxHeight: .infinity)
                        .background(PortraitTheme.subtle, in: RoundedRectangle(cornerRadius: 16))
                    options
                }
                .padding(22)
                #else
                VStack(spacing: 18) {
                    preview
                    options
                }
                .padding(.horizontal, 18).padding(.vertical, 14)
                #endif
            }
            if let error { Text(error).font(.subheadline).foregroundStyle(Theme.danger).padding(.bottom, 8) }
            Divider().overlay(PortraitTheme.line)
            HStack(spacing: 12) {
                Spacer()
                Button("取消") { dismiss() }.keyboardShortcut(.cancelAction)
                Button {
                    saving = true
                    error = nil
                    Task {
                        defer { saving = false }
                        do { try await workspace.updateUserAvatar(draft); dismiss() }
                        catch { self.error = CoreError.wrap(error).message }
                    }
                } label: {
                    Text(saving ? "保存中…" : "保存头像")
                        .font(.system(size: 14, weight: .medium)).foregroundStyle(PortraitTheme.onAccent)
                        .padding(.horizontal, 15).frame(minHeight: 36)
                        .background(PortraitTheme.accent, in: RoundedRectangle(cornerRadius: 12))
                }
                .keyboardShortcut(.defaultAction)
            }
            .buttonStyle(.plain)
            .padding(.vertical, 14).padding(.horizontal, 20)
        }
        .foregroundStyle(PortraitTheme.ink)
        .background(PortraitTheme.card)
        .disabled(busy)
        .interactiveDismissDisabled(busy)
        #if os(macOS)
        .frame(width: 664, height: 442)
        #else
        .presentationDetents([.large])
        #endif
    }
}

struct PortraitSelection: ViewModifier {
    let selected: Bool
    func body(content: Content) -> some View {
        content
            .overlay { if selected { Circle().stroke(PortraitTheme.accent, lineWidth: 2).padding(-4) } }
            .overlay(alignment: .bottomTrailing) {
                if selected {
                    Image(systemName: "checkmark.circle.fill")
                        .font(.system(size: 18, weight: .medium))
                        .foregroundStyle(PortraitTheme.onAccent, PortraitTheme.accent)
                        .background(PortraitTheme.card, in: Circle())
                        .accessibilityHidden(true)
                }
            }
    }
}
