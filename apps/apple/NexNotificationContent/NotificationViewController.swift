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
            portrait: look?.portrait(side: 420)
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

struct ExpandedNotification: View {
    let title: String
    let subtitle: String
    let message: String
    let portrait: UIImage?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(verbatim: title).font(.system(size: 22, weight: .bold)).lineLimit(2)
            if !subtitle.isEmpty {
                Text(verbatim: subtitle).font(.subheadline.weight(.medium)).foregroundStyle(.secondary).lineLimit(1)
            }
            Text(verbatim: message).font(.body).padding(.top, 6).fixedSize(horizontal: false, vertical: true)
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
