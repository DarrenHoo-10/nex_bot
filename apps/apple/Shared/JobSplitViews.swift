import SwiftUI
import WebKit
import NexClientKit
import NexMarkdown

/// A request the Bot split up: the parts side by side, each with its picture as soon as there is one
/// (mirrors `src/personal/components/JobSplitCard.tsx`).
struct JobSplitCard: View {
    let split: JobSplit
    let workspace: WorkspaceStore
    let appearance: AgentAppearance
    let actions: JobSplitActions
    @State private var focus: Part?
    @State private var stopping = false
    @State private var error: String?
    @ScaledMetric private var scale: CGFloat = 1

    struct Part: Identifiable { let id: String }
    private var phone: Bool { AgentSessionLayout.isPhone }

    var body: some View {
        let live = split.live { workspace.state?.job($0) }, state = live.state
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                Text(live.title).font(Theme.font(15 * scale, weight: .semibold)).foregroundStyle(Theme.foreground)
                    .fixedSize(horizontal: false, vertical: true).frame(maxWidth: .infinity, alignment: .leading)
                Text(state.label).font(Theme.font(13 * scale, weight: .medium)).foregroundStyle(ink(state.tone)).fixedSize()
            }
            HStack(alignment: .top, spacing: phone ? 9 : 14) {
                ForEach(live.parts) { part in
                    Button { focus = Part(id: part.id) } label: { tile(part) }.buttonStyle(.plain)
                        .accessibilityElement(children: .ignore)
                        .accessibilityLabel("\(part.title)，\(part.isBusy ? part.progress ?? "在做" : part.isFinished ? "做好了" : part.stageText)")
                        .accessibilityHint("点开看").accessibilityAddTraits(.isButton)
                }
            }
            .frame(maxWidth: live.parts.count == 2 && !phone ? 420 : .infinity, alignment: .leading)
            .padding(.top, 22)
            if let error { Text(error).font(Theme.font(13 * scale)).foregroundStyle(Theme.danger).padding(.top, 8) }
            if live.canStop {
                Button { stop(live) } label: {
                    Label(stopping ? "正在停止…" : "停止", systemImage: "stop.fill").labelStyle(StopLabel())
                        .font(Theme.font(13 * scale, weight: .medium)).foregroundStyle(Theme.muted)
                        .frame(minHeight: phone ? 44 : 32).contentShape(Rectangle())
                }
                .buttonStyle(.plain).disabled(stopping).frame(maxWidth: .infinity, alignment: .trailing)
            }
        }
        .padding(.horizontal, phone ? 13 : 16).padding(.top, 13).padding(.bottom, live.canStop ? 4 : 13)
        .frame(maxWidth: 600, alignment: .leading)
        .background(Theme.inset, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
        .frame(maxWidth: .infinity, alignment: .leading).padding(.vertical, 6)
        .sheet(item: $focus) { part in
            JobSplitSheet(split: split, workspace: workspace, selected: part.id, actions: actions)
        }
    }

    private func tile(_ part: Job) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            ZStack(alignment: .topLeading) {
                Theme.card
                if let id = part.visualID { JobPicture(id: id, workspace: workspace).id(id) } else {
                    Text(part.isBusy ? part.progress ?? (part.stage == "queued" ? "排队中" : "刚开始") : JobSplitText.body(part) ?? part.stageText)
                        .font(Theme.font(12.5 * scale)).foregroundStyle(part.isBusy ? Theme.muted : Theme.foreground)
                        .multilineTextAlignment(.leading).lineLimit(part.isBusy ? 4 : 7).padding(12)
                }
                if part.isBusy {
                    ProgressView().progressViewStyle(.linear).tint(Theme.brand)
                        .padding(.horizontal, 12).padding(.bottom, 14).frame(maxHeight: .infinity, alignment: .bottom)
                }
            }
            .aspectRatio(8 / 11, contentMode: .fit)
            .clipShape(RoundedRectangle(cornerRadius: phone ? 12 : 15, style: .continuous))
            .overlay(alignment: .topTrailing) {
                if part.isBusy {
                    AgentAvatar(appearance: appearance, state: .working, size: phone ? 26 : 30, animated: true, showsBadge: false)
                        .offset(x: phone ? -4 : -8, y: phone ? -14 : -16).transition(.scale(scale: 0.5).combined(with: .opacity))
                }
            }
            VStack(alignment: .leading, spacing: 1) {
                Text(part.title).font(Theme.font((phone ? 13 : 14) * scale, weight: .medium)).foregroundStyle(Theme.foreground).lineLimit(1)
                if !part.isBusy && !part.isFinished {
                    Text(part.stageText).font(Theme.font(12.5 * scale))
                        .foregroundStyle(part.stage == "question" ? Theme.approval : part.stage == "failed" ? Theme.danger : Theme.muted).lineLimit(1)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading).contentShape(Rectangle())
        .animation(.easeOut(duration: 0.3), value: part.stage)
    }

    private func ink(_ tone: JobSplit.Tone) -> Color {
        switch tone {
        case .running: Theme.brand
        case .waiting: Theme.approval
        case .done: Theme.success
        case .idle: Theme.muted
        }
    }

    private func stop(_ split: JobSplit) {
        stopping = true; error = nil
        Task {
            defer { stopping = false }
            do { try await workspace.stopSplit(split) } catch { self.error = CoreError.wrap(error).message }
        }
    }
}

/// What the chat does for a part: its execution details, a reply to its question, a quote, or another Bot.
struct JobSplitActions {
    let details: (String) -> Void
    let reply: (Job) -> Void
    let quote: (String) -> Void
    let openBot: (String) -> Void
}

private struct StopLabel: LabelStyle {
    func makeBody(configuration: Configuration) -> some View {
        HStack(spacing: 6) { configuration.icon.font(.system(size: 9)); configuration.title }
    }
}

enum JobSplitText {
    static func body(_ part: Job) -> String? {
        let text = part.stage == "question" ? part.latestReport?.question : part.latestReport?.summary
        return text.flatMap { $0.isEmpty ? nil : $0 }
    }
}

/// A finished picture never changes, so its content and thumbnail are read once.
@MainActor private enum JobPictures {
    static let visuals = NSCache<NSString, Box<JobVisual>>()
    static let thumbnails = NSCache<NSString, Box<Image>>()
    final class Box<Value> { let value: Value; init(_ value: Value) { self.value = value } }

    static func visual(_ id: String, workspace: WorkspaceStore) async throws -> JobVisual {
        if let known = visuals.object(forKey: id as NSString) { return known.value }
        let loaded = try await workspace.jobVisual(id: id)
        visuals.countLimit = 24
        visuals.setObject(Box(loaded), forKey: id as NSString)
        return loaded
    }
}

/// The first screen of a part's page, scaled down. The page runs only until it is drawn; the row then keeps a picture of it.
private struct JobPicture: View {
    let id: String
    let workspace: WorkspaceStore
    @State private var visual: JobVisual?
    @State private var image: Image?

    var body: some View {
        ZStack {
            Color.white
            if let image { image.resizable().scaledToFill() } else if let html = visual?.html { PageThumbnail(source: html) { keep($0) } }
        }
        .allowsHitTesting(false).accessibilityHidden(true)
        .task(id: id) {
            image = JobPictures.thumbnails.object(forKey: id as NSString)?.value
            guard image == nil, let loaded = try? await JobPictures.visual(id, workspace: workspace) else { return }
            if let picture = loaded.imageID {
                if let data = try? await workspace.attachmentImage(id: picture), let decoded = JobImage.decode(data) { keep(decoded) }
            } else { visual = loaded }
        }
    }

    private func keep(_ picture: Image) {
        JobPictures.thumbnails.countLimit = 60
        JobPictures.thumbnails.setObject(JobPictures.Box(picture), forKey: id as NSString)
        image = picture; visual = nil
    }
}

private enum JobImage {
    static func decode(_ data: Data) -> Image? {
        #if os(macOS)
        NSImage(data: data).map(Image.init(nsImage:))
        #else
        UIImage(data: data).map(Image.init(uiImage:))
        #endif
    }
}

private struct PageThumbnail: View {
    let source: String
    let drawn: (Image) -> Void
    @StateObject private var model = HTMLPreviewModel()
    private static let page = CGSize(width: 360, height: 495)

    var body: some View {
        GeometryReader { box in
            if model.running {
                HTMLPreviewWebView(model: model).frame(width: Self.page.width, height: Self.page.height)
                    .scaleEffect(box.size.width / Self.page.width, anchor: .topLeading)
                    .frame(width: box.size.width, height: box.size.height, alignment: .topLeading)
            }
        }
        .onAppear { model.configure(source: source, eligible: source.utf16.count <= HTMLPreview.sourceLimit) }
        .onDisappear { model.stop() }
        .task(id: model.status) {
            guard model.running, model.status.isEmpty else { return }
            // Give scripts and entrance animations a moment before the picture is taken.
            try? await Task.sleep(for: .milliseconds(900))
            guard !Task.isCancelled, let view = model.view, let shot = try? await view.takeSnapshot(configuration: nil) else { return }
            #if os(macOS)
            drawn(Image(nsImage: shot))
            #else
            drawn(Image(uiImage: shot))
            #endif
        }
    }
}

/// One part, large. Its page can be used here; a helper that did well can be kept.
private struct JobSplitSheet: View {
    let split: JobSplit
    let workspace: WorkspaceStore
    @State var selected: String
    let actions: JobSplitActions
    @State private var keeping: Job?
    @State private var error: String?
    @Environment(\.dismiss) private var dismiss
    @ScaledMetric private var scale: CGFloat = 1

    var body: some View {
        let live = split.live { workspace.state?.job($0) }
        VStack(spacing: 0) {
            tabs(live)
            if let part = live.parts.first(where: { $0.id == selected }) ?? live.parts.first {
                stage(part)
                if !part.isBusy { buttons(part) }
            }
        }
        .padding(16)
        .background(Theme.card.ignoresSafeArea())
        #if os(macOS)
        .frame(width: 440, height: 700)
        #else
        .presentationDetents([.large]).presentationDragIndicator(.visible)
        #endif
        .sheet(item: $keeping) { part in
            CreateHubSheet(workspace: workspace, initialMode: .bot, keep: KeepHelper(name: part.title, appearance: freeLook) { name, look in
                try await workspace.keepHelper(part, name: name, appearance: look)
            }, onBotCreated: { _ in }, onGroupCreated: { _ in })
        }
    }

    private func tabs(_ live: JobSplit) -> some View {
        HStack(spacing: 4) {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 3) {
                    ForEach(live.parts) { part in
                        Button { selected = part.id } label: {
                            Text(part.title).font(Theme.font(13 * scale, weight: .medium))
                                .foregroundStyle(part.id == selected ? Theme.foreground : Theme.muted)
                                .padding(.horizontal, 13).frame(minHeight: 36)
                                .background(part.id == selected ? Theme.secondary : .clear, in: Capsule())
                                .frame(minHeight: AgentSessionLayout.isPhone ? 44 : 36).contentShape(Rectangle())
                        }
                        .buttonStyle(.plain).accessibilityAddTraits(part.id == selected ? .isSelected : [])
                    }
                }
            }
            icon("list.bullet.indent", "看它是怎么做的") { let id = selected; dismiss(); actions.details(id) }
            icon("xmark", "关闭") { dismiss() }
        }
        .padding(.bottom, 8)
    }

    private func icon(_ name: String, _ label: String, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: name).font(.system(size: 14, weight: .medium)).foregroundStyle(Theme.muted)
                .frame(width: 44, height: 44).contentShape(Rectangle())
        }.buttonStyle(.plain).accessibilityLabel(label)
    }

    @ViewBuilder private func stage(_ part: Job) -> some View {
        if let id = part.visualID {
            JobStagePicture(id: id, workspace: workspace).id(id)
                .clipShape(RoundedRectangle(cornerRadius: 20, style: .continuous))
                .shadow(color: .black.opacity(0.12), radius: 14, y: 6)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            words(part).padding(.top, 14)
        } else {
            ScrollView { words(part).padding(.vertical, 8) }.frame(maxHeight: .infinity)
        }
    }

    @ViewBuilder private func words(_ part: Job) -> some View {
        if part.isBusy {
            HStack(spacing: 8) { ProgressView().controlSize(.small); Text(part.progress ?? (part.stage == "queued" ? "排队中，前面的做完就开始" : "刚开始")) }
                .font(Theme.font(14 * scale)).foregroundStyle(Theme.muted).frame(maxWidth: .infinity, alignment: .leading)
        } else if let text = JobSplitText.body(part) {
            if part.stage == "failed" { FailureNotice(text: text) } else { MarkdownText(source: text).frame(maxWidth: .infinity, alignment: .leading) }
        } else {
            Text(part.stageText).font(Theme.font(14 * scale)).foregroundStyle(Theme.muted)
        }
    }

    private func buttons(_ part: Job) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            if let error { Text(error).font(Theme.font(13 * scale)).foregroundStyle(Theme.danger) }
            HStack(spacing: 8) {
                switch part.stage {
                case "question": button("回答它", primary: true) { dismiss(); actions.reply(part) }
                case "failed": button("再试一次", primary: true) { retry(part) }
                default: button("说说这份") { dismiss(); actions.quote("\(split.title) · \(part.title)") }
                }
                if part.isFinished {
                    if let kept = part.keptBotID.flatMap({ workspace.bot($0) }) {
                        button("去找「\(kept.name)」") { dismiss(); actions.openBot(kept.id) }
                    } else {
                        button("留下它") { keeping = part }
                    }
                }
            }
        }
        .padding(.top, 14)
    }

    private func button(_ title: String, primary: Bool = false, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title).font(Theme.font(14 * scale, weight: .semibold)).lineLimit(1)
                .foregroundStyle(primary ? Theme.card : Theme.foreground)
                .frame(maxWidth: .infinity, minHeight: 46)
                .background(primary ? Theme.foreground : Theme.secondary, in: RoundedRectangle(cornerRadius: 13, style: .continuous))
                .contentShape(Rectangle())
        }.buttonStyle(.plain)
    }

    private func retry(_ part: Job) {
        error = nil
        Task { do { try await workspace.retryJob(part) } catch { self.error = CoreError.wrap(error).message } }
    }

    /// A look nobody wears yet, so a kept helper is easy to tell apart. Blue and green stand for Bot and Agent.
    private var freeLook: AgentAppearance {
        let worn = Set(workspace.bots.map { AgentAppearance.of($0, in: workspace.bots) })
        let choices = PlushAvatar.allCases.filter { $0 != .blue && $0 != .green }
        return .plush(choices.first { !worn.contains(.plush($0)) } ?? choices[workspace.bots.count % choices.count])
    }
}

/// The live page of one part, or its image.
private struct JobStagePicture: View {
    let id: String
    let workspace: WorkspaceStore
    @StateObject private var model = HTMLPreviewModel()
    @State private var image: Image?

    var body: some View {
        ZStack {
            Color.white
            if let image { image.resizable().scaledToFit() } else if model.running { HTMLPreviewWebView(model: model) } else { ProgressView().controlSize(.small) }
        }
        .task {
            guard let visual = try? await JobPictures.visual(id, workspace: workspace) else { return }
            if let html = visual.html { model.configure(source: html, eligible: html.utf16.count <= HTMLPreview.sourceLimit) }
            else if let picture = visual.imageID, let data = try? await workspace.attachmentFullImage(id: picture) { image = JobImage.decode(data) }
        }
        .onDisappear { model.stop() }
    }
}

/// 已留下：the helper steps out of the Bot's own look into the one it was given.
struct KeptBotCard: View {
    let kept: Bot
    let from: AgentAppearance
    let to: AgentAppearance
    let at: Date?
    let open: () -> Void
    @State private var arrived = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @ScaledMetric private var scale: CGFloat = 1

    /// Only the moment itself is animated, not every later visit to the chat.
    private var fresh: Bool { at.map { Date().timeIntervalSince($0) < 10 } ?? false }

    var body: some View {
        let settled = arrived || !fresh || reduceMotion
        HStack(spacing: 14) {
            ZStack {
                AgentAvatar(appearance: from, size: 68, showsBadge: false).scaleEffect(settled ? 0.4 : 1).opacity(settled ? 0 : 1)
                AgentAvatar(appearance: to, size: 68, showsBadge: false).scaleEffect(settled ? 1 : 0.4).opacity(settled ? 1 : 0)
            }
            .frame(width: 68, height: 68).accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text(kept.name).font(Theme.font(16 * scale, weight: .semibold)).foregroundStyle(Theme.foreground)
                Text("留下了，以后这类事直接找它").font(Theme.font(14 * scale)).foregroundStyle(Theme.muted)
            }
            .fixedSize(horizontal: false, vertical: true)
            Button(action: open) {
                Text("去找它").font(Theme.font(14 * scale, weight: .semibold)).foregroundStyle(Theme.foreground).fixedSize()
                    .padding(.horizontal, 16).frame(minHeight: 40).background(Theme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .frame(minHeight: 44).contentShape(Rectangle())
            }.buttonStyle(.plain)
        }
        .padding(.leading, 12).padding(.trailing, 14).padding(.vertical, 12)
        .background(Theme.inset, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
        .frame(maxWidth: .infinity, alignment: .leading).padding(.vertical, 6)
        .onAppear { if fresh { withAnimation(.spring(response: 0.5, dampingFraction: 0.62).delay(0.25)) { arrived = true } } }
    }
}
