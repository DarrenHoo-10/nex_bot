import SwiftUI
import UIKit
import UserNotifications
import UserNotificationsUI

/// The long-press view: the same companion leaning in from the corner as on the Lock Screen card.
/// It has no backdrop of its own, so the system's glass shows through.
final class NotificationViewController: UIViewController, UNNotificationContentExtension {
    func didReceive(_ notification: UNNotification) {
        let content = notification.request.content
        let look = (content.userInfo["look"] as? String).flatMap(NotificationLook.init)
        let host = UIHostingController(rootView: ExpandedNotification(
            title: content.title, subtitle: content.subtitle, message: content.body,
            portrait: look?.portrait(side: 420), stage: NotificationStage(content.userInfo)
        ))
        host.view.backgroundColor = .clear
        children.forEach { $0.willMove(toParent: nil); $0.view.removeFromSuperview(); $0.removeFromParent() }
        addChild(host)
        host.view.frame = view.bounds
        host.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        view.addSubview(host.view)
        host.didMove(toParent: self)
        preferredContentSize = host.sizeThatFits(in: CGSize(width: view.bounds.width, height: 600))
    }
}

/// Core sends the stage beside the text, so the long-press view reads like the Lock Screen card.
struct NotificationStage {
    let headline: String
    let command: Bool

    init?(_ info: [AnyHashable: Any]) {
        guard let stage = info["stage"] as? String else { return nil }
        let request = info["request"] as? [String: Any]
        switch stage {
        case "needs_you":
            headline = switch request?["kind"] as? String {
            case "question": "等你回答"
            case "secret": "等你填密钥"
            default: "等你批准"
            }
        case "decide": headline = "等你定"
        case "asked": headline = "等你回答"
        case "error": headline = "出错了"
        case "done": headline = "有结果了"
        default: return nil
        }
        command = request?["command"] as? Bool == true
    }
}

struct ExpandedNotification: View {
    let title: String
    let subtitle: String
    let message: String
    let portrait: UIImage?
    var stage: NotificationStage?

    private func stageContextLine(for stage: NotificationStage) -> String {
        let trimmed = subtitle.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed != stage.headline else { return title }
        let prefix = "\(stage.headline) · "
        let detail: String
        if trimmed.hasPrefix(prefix) {
            detail = String(trimmed.dropFirst(prefix.count)).trimmingCharacters(in: .whitespacesAndNewlines)
        } else {
            detail = trimmed
        }
        guard !detail.isEmpty else { return title }
        return "\(title) · \(detail)"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            if let stage {
                Text(verbatim: stageContextLine(for: stage)).font(.subheadline.weight(.medium)).foregroundStyle(.secondary).lineLimit(1)
                Text(stage.headline).font(.system(size: 26, weight: .semibold))
            } else {
                Text(verbatim: title).font(.system(size: 22, weight: .bold)).lineLimit(2)
                if !subtitle.isEmpty {
                    Text(verbatim: subtitle).font(.subheadline.weight(.medium)).foregroundStyle(.secondary).lineLimit(1)
                }
            }
            Text(verbatim: message)
                .font(stage?.command == true ? .system(size: 14, design: .monospaced) : .body)
                .padding(.top, 6).fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.leading, 20).padding(.vertical, 20)
        .padding(.trailing, portrait == nil ? 20 : 132)
        .frame(minHeight: 128)
        .background(alignment: .bottomTrailing) {
            if let portrait {
                Image(uiImage: portrait).resizable().scaledToFit().frame(width: 140, height: 140)
                    .offset(x: 12, y: 30).accessibilityHidden(true)
            }
        }
        .clipped()
    }
}
