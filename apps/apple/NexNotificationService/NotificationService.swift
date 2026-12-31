import UserNotifications

/// Gives a push the companion it came from before iOS shows it.
final class NotificationService: UNNotificationServiceExtension {
    private var deliver: ((UNNotificationContent) -> Void)?
    private var original: UNNotificationContent?

    override func didReceive(
        _ request: UNNotificationRequest,
        withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void
    ) {
        deliver = contentHandler
        original = request.content
        let sanitized = Self.sanitizeCategory(request.content)
        let look = (sanitized.userInfo["look"] as? String).flatMap(NotificationLook.init)
        finish(look?.style(sanitized) ?? sanitized)
    }

    /// Safety gate: never display approve/deny actions unless Core explicitly sent
    /// `request.kind == "permission"` and `request.quick == true` with a non-empty id.
    private static func sanitizeCategory(_ content: UNNotificationContent) -> UNNotificationContent {
        guard content.categoryIdentifier == NotificationLook.approvalCategory else { return content }
        let req = content.userInfo["request"] as? [AnyHashable: Any]
        let id = req?["id"] as? String
        let kind = req?["kind"] as? String
        let quick = req?["quick"] as? Bool
        let stage = content.userInfo["stage"] as? String
        let stageOK = stage == nil || stage == "needs_you"
        if let id, !id.isEmpty, kind == "permission", quick == true, stageOK {
            return content
        }
        guard let mutable = content.mutableCopy() as? UNMutableNotificationContent else { return content }
        mutable.categoryIdentifier = NotificationLook.category
        return mutable
    }

    override func serviceExtensionTimeWillExpire() {
        if let original { finish(original) }
    }

    private func finish(_ content: UNNotificationContent) {
        deliver?(content)
        deliver = nil
    }
}
