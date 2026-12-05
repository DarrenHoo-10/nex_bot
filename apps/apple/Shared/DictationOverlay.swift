import SwiftUI

struct DictationFeedback: Equatable {
    var levels: [Double]
    var cancelling: Bool
    var hint: String
}

private struct DictationBackdrop: View {
    let feedback: DictationFeedback
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        GeometryReader { area in
            ZStack {
                Rectangle().fill(.ultraThinMaterial).opacity(0.35)
                Color.black.opacity(0.52)
                VStack(spacing: 16) {
                    HStack(spacing: 6) {
                        ForEach(feedback.levels.indices, id: \.self) { index in
                            Capsule().fill(LinearGradient(colors: [light, color], startPoint: .top, endPoint: .bottom))
                                .frame(width: 7, height: 6 + 48 * CGFloat(feedback.levels[index]))
                        }
                    }
                    .frame(height: 54)
                    .shadow(color: color.opacity(0.25), radius: 4)
                    .animation(reduceMotion ? nil : .linear(duration: 0.085), value: feedback.levels)
                    Text(feedback.hint).font(.body.weight(.medium))
                        .foregroundStyle(feedback.cancelling ? Color(red: 1, green: 0.71, blue: 0.69) : .white)
                }
                .position(x: area.size.width / 2, y: area.size.height * 0.62)
            }
        }
        .ignoresSafeArea()
        .accessibilityHidden(true)
    }

    private var color: Color {
        feedback.cancelling ? Color(red: 0.94, green: 0.31, blue: 0.32) : Color(red: 0.027, green: 0.757, blue: 0.376)
    }

    private var light: Color {
        feedback.cancelling ? Color(red: 1, green: 0.61, blue: 0.58) : Color(red: 0.455, green: 0.929, blue: 0.655)
    }
}

// Present in the composer's own window, including sheets, without moving the control
// that owns the ongoing drag or imposing a minimum size on the chat toolbar.
#if os(iOS)
import UIKit
private typealias DictationPlatformView = UIView
#else
import AppKit
private typealias DictationPlatformView = NSView
#endif

private final class DictationOverlayAnchor: DictationPlatformView {
    var feedback: DictationFeedback? { didSet { if oldValue != feedback { present() } } }

    #if os(iOS)
    private var host: UIHostingController<DictationBackdrop>?
    override func didMoveToWindow() { super.didMoveToWindow(); present() }
    #else
    private var host: NSHostingView<DictationBackdrop>?
    override func viewDidMoveToWindow() { super.viewDidMoveToWindow(); present() }
    #endif

    private func present() {
        #if os(iOS)
        let surface: UIView? = window
        #else
        let surface = window?.contentView
        #endif
        guard let feedback, let surface else {
            #if os(iOS)
            host?.view.removeFromSuperview()
            #else
            host?.removeFromSuperview()
            #endif
            host = nil
            return
        }

        let content = DictationBackdrop(feedback: feedback)
        #if os(iOS)
        if let host { host.rootView = content } else { host = UIHostingController(rootView: content) }
        guard let overlay = host?.view else { return }
        overlay.isOpaque = false
        overlay.backgroundColor = .clear
        overlay.accessibilityElementsHidden = true
        #else
        if let host { host.rootView = content } else { host = NSHostingView(rootView: content) }
        guard let overlay = host else { return }
        #endif
        guard overlay.superview !== surface else { return }
        overlay.removeFromSuperview()
        overlay.translatesAutoresizingMaskIntoConstraints = false
        surface.addSubview(overlay)
        NSLayoutConstraint.activate([
            overlay.leadingAnchor.constraint(equalTo: surface.leadingAnchor),
            overlay.trailingAnchor.constraint(equalTo: surface.trailingAnchor),
            overlay.topAnchor.constraint(equalTo: surface.topAnchor),
            overlay.bottomAnchor.constraint(equalTo: surface.bottomAnchor)
        ])
    }
}

#if os(iOS)
struct DictationOverlayHost: UIViewRepresentable {
    let feedback: DictationFeedback?
    func makeUIView(context: Context) -> UIView { DictationOverlayAnchor() }
    func updateUIView(_ view: UIView, context: Context) { (view as? DictationOverlayAnchor)?.feedback = feedback }
    static func dismantleUIView(_ view: UIView, coordinator: ()) { (view as? DictationOverlayAnchor)?.feedback = nil }
}
#else
struct DictationOverlayHost: NSViewRepresentable {
    let feedback: DictationFeedback?
    func makeNSView(context: Context) -> NSView { DictationOverlayAnchor() }
    func updateNSView(_ view: NSView, context: Context) { (view as? DictationOverlayAnchor)?.feedback = feedback }
    static func dismantleNSView(_ view: NSView, coordinator: ()) { (view as? DictationOverlayAnchor)?.feedback = nil }
}
#endif
