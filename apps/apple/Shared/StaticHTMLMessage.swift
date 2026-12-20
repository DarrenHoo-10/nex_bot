import SwiftUI
import WebKit
import NexMarkdown
#if os(macOS)
import AppKit
#endif

/// HTML has already passed StaticHTML.sanitize. No account cookies, file base
/// URL, model scripts or network subresources. The isolated chart renderer has
/// only a bounded numeric height callback, with no application capabilities.
struct StaticHTMLMessage: View {
    let fragment: String
    let fontSize: CGFloat
    var pending: Bool = false
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.openURL) private var openURL
    @State private var height: CGFloat = 40

    var body: some View {
        GeometryReader { geometry in
            StaticHTMLWebView(
                html: StaticHTML.document(fragment: fragment, fontSize: Double(fontSize), dark: colorScheme == .dark),
                width: geometry.size.width,
                pending: pending,
                height: $height,
                openLink: { url in if StaticHTML.safeLink(url.absoluteString) { openURL(url) } }
            )
            .frame(width: geometry.size.width, height: height)
        }
        .frame(height: height)
        .frame(maxWidth: .infinity)
    }
}

#if os(macOS)
/// Inline message WKWebView that forwards vertical scrolling to the enclosing chat ScrollView
/// so tall static-HTML messages never show an internal scrollbar or trap trackpad/wheel gestures.
final class StaticHTMLWKWebView: WKWebView {
    private enum ScrollAxis { case undecided, vertical, horizontal }
    private var activeAxis: ScrollAxis = .undecided
    var hasHorizontalOverflow = false
    var onWidthChange: (@MainActor () -> Void)?

    override func setFrameSize(_ newSize: NSSize) {
        let previousWidth = frame.width
        super.setFrameSize(newSize)
        if abs(newSize.width - previousWidth) > 0.5, newSize.width > 0 {
            onWidthChange?()
        }
    }

    override func willOpenMenu(_ menu: NSMenu, with event: NSEvent) {
        super.willOpenMenu(menu, with: event)
        for item in menu.items where item.identifier?.rawValue == "WKMenuItemIdentifierCopyLink" {
            item.title = "复制链接"
        }
    }

    override func scrollWheel(with event: NSEvent) {
        let isGestureEvent = !event.phase.isEmpty || !event.momentumPhase.isEmpty
        if !isGestureEvent {
            if hasHorizontalOverflow && abs(event.scrollingDeltaX) > abs(event.scrollingDeltaY) * 1.25 && event.scrollingDeltaX != 0 {
                super.scrollWheel(with: event)
            } else {
                nextResponder?.scrollWheel(with: event)
            }
            return
        }

        if event.phase == .mayBegin || event.phase == .began {
            activeAxis = .undecided
        }

        if activeAxis == .undecided {
            if !hasHorizontalOverflow {
                activeAxis = .vertical
            } else {
                let dx = abs(event.scrollingDeltaX)
                let dy = abs(event.scrollingDeltaY)
                if dx > 0 || dy > 0 {
                    activeAxis = dx > dy * 1.25 ? .horizontal : .vertical
                }
            }
        }

        switch activeAxis {
        case .horizontal:
            super.scrollWheel(with: event)
        case .vertical, .undecided:
            nextResponder?.scrollWheel(with: event)
        }

        if event.momentumPhase == .ended || event.momentumPhase == .cancelled {
            activeAxis = .undecided
        }
    }
}
#endif

@MainActor struct StaticHTMLWebView {
    let html: String
    let width: CGFloat
    var pending: Bool = false
    @Binding var height: CGFloat
    let openLink: (URL) -> Void

    func makeCoordinator() -> StaticHTMLCoordinator { StaticHTMLCoordinator(height: $height, openLink: openLink) }

    func makeWebView(_ coordinator: StaticHTMLCoordinator) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        configuration.defaultWebpagePreferences.allowsContentJavaScript = false
        configuration.preferences.javaScriptCanOpenWindowsAutomatically = false
        configuration.userContentController.add(coordinator, contentWorld: .defaultClient, name: "nexChartHeight")
        #if os(macOS)
        let view = StaticHTMLWKWebView(frame: .zero, configuration: configuration)
        view.navigationDelegate = coordinator
        view.setValue(false, forKey: "drawsBackground")
        view.onWidthChange = { [weak coordinator, weak view] in
            guard let coordinator, let view else { return }
            coordinator.scheduleMeasure(view)
        }
        #else
        let view = WKWebView(frame: .zero, configuration: configuration)
        view.navigationDelegate = coordinator
        view.isOpaque = false
        view.backgroundColor = .clear
        view.scrollView.isScrollEnabled = false
        view.scrollView.bounces = false
        view.scrollView.showsVerticalScrollIndicator = false
        view.scrollView.showsHorizontalScrollIndicator = false
        #endif
        coordinator.webView = view
        return view
    }

    func update(_ view: WKWebView, coordinator: StaticHTMLCoordinator) {
        coordinator.height = $height
        coordinator.openLink = openLink
        coordinator.webView = view
        if coordinator.html != html {
            coordinator.scheduleLoad(html, width: width, pending: pending, into: view)
        } else if abs(coordinator.lastMeasuredWidth - width) > 0.5 {
            coordinator.lastMeasuredWidth = width
            coordinator.scheduleMeasure(view)
        }
    }
}

#if os(macOS)
extension StaticHTMLWebView: NSViewRepresentable {
    func makeNSView(context: Context) -> WKWebView { makeWebView(context.coordinator) }
    func updateNSView(_ view: WKWebView, context: Context) { update(view, coordinator: context.coordinator) }
    static func dismantleNSView(_ view: WKWebView, coordinator: StaticHTMLCoordinator) {
        (view as? StaticHTMLWKWebView)?.onWidthChange = nil
        coordinator.cancelPendingLoad()
        coordinator.webView = nil
        view.stopLoading()
        view.navigationDelegate = nil
        view.configuration.userContentController.removeScriptMessageHandler(forName: "nexChartHeight", contentWorld: .defaultClient)
    }
}
#else
extension StaticHTMLWebView: UIViewRepresentable {
    func makeUIView(context: Context) -> WKWebView { makeWebView(context.coordinator) }
    func updateUIView(_ view: WKWebView, context: Context) { update(view, coordinator: context.coordinator) }
    static func dismantleUIView(_ view: WKWebView, coordinator: StaticHTMLCoordinator) {
        coordinator.cancelPendingLoad()
        coordinator.webView = nil
        view.stopLoading()
        view.navigationDelegate = nil
        view.configuration.userContentController.removeScriptMessageHandler(forName: "nexChartHeight", contentWorld: .defaultClient)
    }
}
#endif

@MainActor final class StaticHTMLCoordinator: NSObject, WKNavigationDelegate, WKScriptMessageHandler {
    private static let maxHeight: CGFloat = 32768
    var html = ""
    var lastMeasuredWidth: CGFloat = 0
    var navigation: WKNavigation?
    weak var webView: WKWebView?
    var height: Binding<CGFloat>
    var openLink: (URL) -> Void
    private var measureScheduled = false
    private var pendingLoadTask: Task<Void, Never>?
    private var queuedHTML: String?
    private var lastLoadAt: Date = .distantPast

    init(height: Binding<CGFloat>, openLink: @escaping (URL) -> Void) { self.height = height; self.openLink = openLink }

    func cancelPendingLoad() {
        pendingLoadTask?.cancel()
        pendingLoadTask = nil
        queuedHTML = nil
    }

    func scheduleLoad(_ nextHTML: String, width: CGFloat, pending: Bool, into view: WKWebView) {
        lastMeasuredWidth = width
        if !pending || html.isEmpty || Date().timeIntervalSince(lastLoadAt) >= 0.32 {
            pendingLoadTask?.cancel()
            pendingLoadTask = nil
            queuedHTML = nil
            html = nextHTML
            lastLoadAt = Date()
            navigation = view.loadHTMLString(nextHTML, baseURL: nil)
            return
        }
        queuedHTML = nextHTML
        guard pendingLoadTask == nil else { return }
        pendingLoadTask = Task { @MainActor [weak self, weak view] in
            try? await Task.sleep(for: .milliseconds(320))
            guard !Task.isCancelled, let self, let view, let latest = self.queuedHTML else { return }
            self.pendingLoadTask = nil
            self.queuedHTML = nil
            guard self.html != latest else { return }
            self.html = latest
            self.lastLoadAt = Date()
            self.navigation = view.loadHTMLString(latest, baseURL: nil)
        }
    }

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.name == "nexChartHeight", message.frameInfo.isMainFrame,
              let number = message.body as? NSNumber, number.doubleValue.isFinite else { return }
        let next = min(Self.maxHeight, max(1, CGFloat(number.doubleValue)))
        if abs(height.wrappedValue - next) > 0.5 { height.wrappedValue = next }
        if let webView { scheduleMeasure(webView) }
    }

    func scheduleMeasure(_ view: WKWebView) {
        guard !measureScheduled else { return }
        measureScheduled = true
        DispatchQueue.main.async { [weak self, weak view] in
            guard let self else { return }
            self.measureScheduled = false
            guard let view else { return }
            self.measure(view)
        }
    }

    func webView(_ view: WKWebView, didFinish navigation: WKNavigation!) {
        guard navigation === self.navigation else { return }
        let snapshot = html
        // Only the bundled renderer runs, in the app's isolated world. Model
        // output is parsed as bounded JSON; page scripts remain disabled.
        view.evaluateJavaScript(StaticHTML.chartScript, in: nil, in: .defaultClient) { [weak self, weak view] _ in
            guard let self, let view, self.html == snapshot else { return }
            self.measure(view)
        }
    }

    func measure(_ view: WKWebView) {
        let snapshot = html
        // Trusted, app-owned measurement in an isolated content world; page JS stays disabled.
        let script = """
        (() => {
            const b = document.body;
            if (!b) return [1, false];
            const h = Math.ceil(Math.max(b.getBoundingClientRect().height, b.scrollHeight));
            const x = Array.from(document.querySelectorAll('pre,table,.nex-chart-scroll')).some(e => e.scrollWidth > e.clientWidth + 1);
            return [h, x];
        })()
        """
        view.evaluateJavaScript(script, in: nil, in: .defaultClient) { [weak self, weak view] result in
            guard let self, self.html == snapshot,
                  case .success(let value) = result,
                  let list = value as? [Any],
                  let number = list.first as? NSNumber, number.doubleValue.isFinite else { return }
            let next = min(Self.maxHeight, max(1, CGFloat(number.doubleValue)))
            if abs(self.height.wrappedValue - next) > 0.5 { self.height.wrappedValue = next }
            #if os(macOS)
            if let staticView = view as? StaticHTMLWKWebView, list.count > 1,
               let overflow = (list[1] as? Bool) ?? (list[1] as? NSNumber)?.boolValue {
                staticView.hasHorizontalOverflow = overflow
            }
            #endif
        }
    }

    func webView(_ view: WKWebView, decidePolicyFor action: WKNavigationAction, decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        if action.navigationType == .linkActivated {
            if let url = action.request.url, StaticHTML.safeLink(url.absoluteString) { openLink(url) }
            decisionHandler(.cancel)
        } else {
            // Only the app's loadHTMLString document may navigate this web view.
            decisionHandler(action.navigationType == .other && action.request.url?.absoluteString == "about:blank" ? .allow : .cancel)
        }
    }
}
