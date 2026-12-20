import Foundation
#if os(macOS)
import AppKit
#elseif os(iOS)
import UIKit
#endif

/// Writes an image to the system clipboard on macOS and iOS.
enum ImageViewerError: LocalizedError {
    case unreadable

    var errorDescription: String? {
        switch self {
        case .unreadable: "无法加载图片"
        }
    }
}

enum ImageClipboard {
    #if os(macOS)
    @MainActor
    @discardableResult
    static func copy(image: NSImage, data: Data? = nil) -> Bool {
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        let item = NSPasteboardItem()
        if let png = pngBytes(from: image, originalData: data) {
            item.setData(png, forType: .png)
        }
        if let tiff = image.tiffRepresentation {
            item.setData(tiff, forType: .tiff)
        }
        if !item.types.isEmpty, pasteboard.writeObjects([item]) {
            return true
        }
        return pasteboard.writeObjects([image])
    }

    @MainActor
    @discardableResult
    static func copy(data: Data) -> Bool {
        guard let image = NSImage(data: data) else { return false }
        return copy(image: image, data: data)
    }

    private static func pngBytes(from image: NSImage, originalData: Data?) -> Data? {
        if let originalData, originalData.starts(with: [0x89, 0x50, 0x4E, 0x47]) {
            return originalData
        }
        guard let tiff = image.tiffRepresentation,
              let rep = NSBitmapImageRep(data: tiff) else { return nil }
        return rep.representation(using: .png, properties: [:])
    }
    #elseif os(iOS)
    @MainActor
    @discardableResult
    static func copy(image: UIImage, data: Data? = nil) -> Bool {
        UIPasteboard.general.image = image
        return true
    }

    @MainActor
    @discardableResult
    static func copy(data: Data) -> Bool {
        guard let image = UIImage(data: data) else { return false }
        return copy(image: image, data: data)
    }
    #endif
}
