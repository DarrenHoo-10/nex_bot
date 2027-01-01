import ImageIO
import Intents
import UIKit
import UserNotifications

/// The portrait beside a notification. iOS draws the banner and its glass itself; a sender image is the only
/// artwork an app may choose there, and unlike the app icon it is never served from the system's icon cache.
/// Raw values are the `look` field Core sends. A Bot with an uploaded picture has none and keeps the app icon.
enum NotificationLook: String {
    case blue, green, apricot, iris, petal, slate, gold, lagoon, berry
    case grok = "external-grok", muse = "external-muse", dot = "external-dot"

    static let category = "nexbot.message"
    static let approvalCategory = "nexbot.approval"
    static let replyCategory = "nexbot.reply"

    /// Same eye placement as `shared/plush-art.ts`.
    private var eyes: (x: CGFloat, y: CGFloat, width: CGFloat, tilt: CGFloat)? {
        switch self {
        case .blue: (0.414, 0.542, 0.42, -9.4)
        case .green: (0.4553, 0.5027, 0.421, 8.6)
        case .apricot: (0.53, 0.55, 0.41, -5.7)
        case .iris: (0.46, 0.56, 0.41, 4.9)
        case .petal: (0.52, 0.62, 0.38, 6.6)
        case .slate: (0.54, 0.56, 0.41, -2)
        case .gold: (0.524, 0.509, 0.394, -6.5)
        case .lagoon: (0.377, 0.584, 0.385, 5)
        case .berry: (0.521, 0.458, 0.41, -4.1)
        case .grok, .muse, .dot: nil
        }
    }

    /// The app ships the companions as a folder; the extensions carry only the files they draw.
    private static func layer(_ name: String, pixels: CGFloat) -> UIImage? {
        guard let url = Bundle.main.url(forResource: name, withExtension: "webp")
                ?? Bundle.main.url(forResource: name, withExtension: "webp", subdirectory: "companions/plush"),
              let source = CGImageSourceCreateWithURL(url as CFURL, nil),
              let image = CGImageSourceCreateThumbnailAtIndex(source, 0, [
                  kCGImageSourceCreateThumbnailFromImageAlways: true,
                  kCGImageSourceThumbnailMaxPixelSize: pixels,
              ] as CFDictionary) else { return nil }
        return UIImage(cgImage: image)
    }

    /// The companion alone, `side` points square at 1x.
    func portrait(side: CGFloat) -> UIImage? {
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = false
        let canvas = UIGraphicsImageRenderer(size: CGSize(width: side, height: side), format: format)
        guard let eyes else {
            let file: String = switch self { case .grok: "grok-bot"; case .muse: "muse-jolly"; default: "openai-dot" }
            guard let mark = UIImage(named: rawValue)
                    ?? Bundle.main.url(forResource: file, withExtension: "png").flatMap({ UIImage(contentsOfFile: $0.path) })
            else { return nil }
            return canvas.image { _ in mark.draw(in: CGRect(x: 0, y: 0, width: side, height: side)) }
        }
        guard let body = Self.layer(rawValue, pixels: side),
              let face = Self.layer(self == .green ? "green-eyes" : "blue-eyes", pixels: side) else { return nil }
        return canvas.image { context in
            let fit = side / max(body.size.width, body.size.height)
            let size = CGSize(width: body.size.width * fit, height: body.size.height * fit)
            body.draw(in: CGRect(x: (side - size.width) / 2, y: (side - size.height) / 2, width: size.width, height: size.height))
            let width = side * eyes.width * 1.11, height = width * face.size.height / face.size.width
            context.cgContext.translateBy(x: side * eyes.x, y: side * eyes.y)
            context.cgContext.rotate(by: eyes.tilt * .pi / 180)
            face.draw(in: CGRect(x: -width / 2, y: -height / 2, width: width, height: height))
        }
    }

    /// iOS crops the picture to a circle and lays the app icon over its lower right corner. The coat fills the whole
    /// circle, and the eyes sit up and to the left so the icon never covers one.
    private func avatar() -> Data? {
        let side: CGFloat = 180
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        let canvas = UIGraphicsImageRenderer(size: CGSize(width: side, height: side), format: format)
        guard let eyes else {
            guard let mark = portrait(side: side) else { return nil }
            return canvas.pngData { context in
                UIColor.white.setFill()
                context.fill(CGRect(x: 0, y: 0, width: side, height: side))
                mark.draw(in: CGRect(x: 0, y: 0, width: side, height: side))
            }
        }
        // These two carry their eyes low, so their chin would show inside the circle at the usual size.
        let width = side * (self == .petal || self == .lagoon ? 1.5 : 1.3)
        guard let coat = Self.layer(rawValue, pixels: side * 3), let face = portrait(side: width) else { return nil }
        return canvas.pngData { _ in
            let fill = side * 2.6
            coat.draw(in: CGRect(x: (side - fill) / 2, y: side / 2 - fill * 0.6, width: fill, height: fill * coat.size.height / coat.size.width))
            face.draw(in: CGRect(x: side * 0.45 - width * eyes.x, y: side * 0.43 - width * eyes.y, width: width, height: width))
        }
    }

    /// Turns a plain alert into one sent by this companion. Any failure keeps the alert as it was.
    func style(_ content: UNNotificationContent) -> UNNotificationContent {
        guard let avatar = avatar() else { return content }
        let conversation = content.threadIdentifier
        let sender = INPerson(
            personHandle: INPersonHandle(value: conversation, type: .unknown),
            nameComponents: nil, displayName: content.title, image: INImage(imageData: avatar),
            contactIdentifier: nil, customIdentifier: conversation
        )
        // The message text stays out of the intent, so Siri never learns it.
        let intent = INSendMessageIntent(
            recipients: nil, outgoingMessageType: .outgoingMessageText, content: nil, speakableGroupName: nil,
            conversationIdentifier: conversation, serviceName: nil, sender: sender, attachments: nil
        )
        let interaction = INInteraction(intent: intent, response: nil)
        interaction.direction = .incoming
        interaction.donate(completion: nil)
        return (try? content.updating(from: intent)) ?? content
    }
}
