import SwiftUI
import NexClientKit
#if os(macOS)
import AppKit
#else
import UIKit
#endif

/// The latest screen returned by a `device.computer` / `device.phone` step, framed above the reply
/// (docs/plans/2026-12-16-tone-ui-redesign.md §11.8). Computer screens load automatically and follow
/// newer steps while live; phone screens load only after tapping "查看手机画面". Hidden when no image is kept.
struct AgentScreenView: View {
    let workspace: WorkspaceStore
    let step: ToolStep
    let live: Bool
    /// Invoked with raw image bytes and accessibility/caption label when the user taps to inspect fullscreen.
    var onOpenFullscreen: ((Data, String) -> Void)? = nil

    private struct LoadedShot {
        let id: String
        let data: Data
        let image: Image
        let summary: String
    }

    @State private var asked: Bool
    @State private var shot: LoadedShot?
    @State private var missingID = ""
    @State private var hovering = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var isPhone: Bool { step.toolName == "device.phone" }
    private var label: String { isPhone ? "手机画面" : "电脑画面" }

    init(
        workspace: WorkspaceStore,
        step: ToolStep,
        live: Bool,
        onOpenFullscreen: ((Data, String) -> Void)? = nil
    ) {
        self.workspace = workspace
        self.step = step
        self.live = live
        self.onOpenFullscreen = onOpenFullscreen
        _asked = State(initialValue: step.toolName != "device.phone")
    }

    var body: some View {
        if shot == nil && missingID == step.id {
            EmptyView()
        } else {
            screenBody
                .task(id: "\(step.id)|\(asked)") { await loadIfNeeded() }
                .onChange(of: step.toolName) { _, nextTool in
                    if nextTool != "device.phone" { asked = true }
                }
        }
    }

    private var screenBody: some View {
        let waiting = !isPhone || asked
        let activeSummary = shot?.summary ?? step.summary
        let captionLabel = activeSummary.isEmpty ? label : "\(label)：\(activeSummary)"

        return VStack(alignment: .leading, spacing: 7) {
            Button {
                if let shot {
                    onOpenFullscreen?(shot.data, captionLabel)
                } else if isPhone {
                    asked = true
                }
            } label: {
                ZStack {
                    if let shot {
                        shot.image
                            .resizable()
                            .scaledToFit()
                            .frame(maxWidth: .infinity, maxHeight: 360)
                    } else {
                        Color.clear
                            .aspectRatio(isPhone ? (9.0 / 19.5) : (16.0 / 10.0), contentMode: .fit)
                            .overlay {
                                if waiting {
                                    ProgressView()
                                        .controlSize(.small)
                                } else {
                                    VStack(spacing: 6) {
                                        Image(systemName: "iphone")
                                            .font(.system(size: 16))
                                        Text("查看\(label)")
                                            .font(.system(size: 12.5))
                                    }
                                    .foregroundStyle(Theme.muted)
                                }
                            }
                    }

                    #if os(macOS)
                    if shot != nil && hovering {
                        Color.black.opacity(0.16)
                        HStack(spacing: 5) {
                            Image(systemName: "arrow.up.left.and.arrow.down.right")
                                .font(.system(size: 11, weight: .semibold))
                            Text("放大")
                                .font(.system(size: 12.5, weight: .medium))
                        }
                        .foregroundStyle(Self.onInk)
                        .padding(.horizontal, 11)
                        .frame(height: 28)
                        .background(Self.ink, in: Capsule())
                    }
                    #endif
                }
                .frame(maxWidth: .infinity)
                .background(Theme.secondary)
                .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .strokeBorder(Theme.foreground.opacity(hovering && shot != nil ? 0.22 : 0.14), lineWidth: 0.75)
                )
                .shadow(color: Theme.shadowInk.opacity(0.08), radius: 10, y: 4)
                .contentShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
            }
            .buttonStyle(.plain)
            .disabled(shot == nil && waiting)
            #if os(macOS)
            .onHover { hovering = $0 }
            #endif
            .accessibilityLabel(shot != nil ? "放大\(label)" : waiting ? "\(label)加载中" : "查看\(label)")

            HStack(spacing: 6) {
                if live {
                    LiveScreenDot(reduceMotion: reduceMotion)
                }
                Text(label)
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(Theme.foreground)
                if !activeSummary.isEmpty {
                    Text("·")
                        .font(.system(size: 12.5))
                        .foregroundStyle(Theme.muted)
                    Text(activeSummary)
                        .font(.system(size: 12.5))
                        .foregroundStyle(Theme.muted)
                        .lineLimit(1)
                        .truncationMode(.tail)
                }
            }
            .padding(.horizontal, 2)
        }
        .frame(maxWidth: isPhone ? 168 : 340, alignment: .leading)
        .padding(.vertical, 4)
    }

    private func loadIfNeeded() async {
        guard asked, shot?.id != step.id, missingID != step.id else { return }
        do {
            let item = try await workspace.previewTool(callID: step.id)
            guard !Task.isCancelled else { return }
            if let image = item.images.first(where: { !$0.mimeType.isEmpty && !$0.data.isEmpty }),
               let bytes = Data(base64Encoded: image.data, options: .ignoreUnknownCharacters),
               let rendered = Self.decodeImage(bytes) {
                shot = LoadedShot(id: step.id, data: bytes, image: rendered, summary: step.summary)
            } else {
                missingID = step.id
            }
        } catch {
            if !Task.isCancelled {
                missingID = step.id
            }
        }
    }

    private static let ink = Theme.dynamic(light: 0x1A1A17, dark: 0xF0F0EC)
    private static let onInk = Theme.dynamic(light: 0xFDFDFC, dark: 0x111110)

    private static func decodeImage(_ data: Data) -> Image? {
        #if os(macOS)
        guard let nsImage = NSImage(data: data) else { return nil }
        return Image(nsImage: nsImage)
        #else
        guard let uiImage = UIImage(data: data) else { return nil }
        return Image(uiImage: uiImage)
        #endif
    }
}

private struct LiveScreenDot: View {
    let reduceMotion: Bool
    private static let dotColor = Theme.dynamic(light: 0x1A1A17, dark: 0x3DD68C)

    var body: some View {
        if reduceMotion {
            Circle().fill(Self.dotColor).frame(width: 7, height: 7)
        } else {
            TimelineView(.animation(minimumInterval: 0.15)) { context in
                let phase = sin(context.date.timeIntervalSinceReferenceDate * (.pi / 0.7))
                Circle()
                    .fill(Self.dotColor)
                    .frame(width: 7, height: 7)
                    .opacity(0.68 + 0.32 * phase)
            }
        }
    }
}
