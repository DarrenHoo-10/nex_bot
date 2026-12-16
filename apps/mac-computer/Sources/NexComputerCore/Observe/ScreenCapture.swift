import AppKit
import CoreGraphics
import Foundation
import ImageIO
import ScreenCaptureKit
import UniformTypeIdentifiers

// Portions adapted from Freefall (MIT, Copyright (c) 2026 Walid Boulanouar):
// display geometry lookup and CGImage JPEG encoding helpers.

/// Result of capturing and encoding a screenshot.
public struct CapturedImage {
    public var jpeg: Data
    public var width: Int
    public var height: Int
    public var nativeWidth: Int
    public var nativeHeight: Int
    public var scaleFactor: Double
    public var geometry: PixelGeometry

    public init(jpeg: Data, width: Int, height: Int, nativeWidth: Int, nativeHeight: Int,
                scaleFactor: Double, geometry: PixelGeometry)
    {
        self.jpeg = jpeg
        self.width = width
        self.height = height
        self.nativeWidth = nativeWidth
        self.nativeHeight = nativeHeight
        self.scaleFactor = scaleFactor
        self.geometry = geometry
    }
}

/// Pure geometry result for `zoom`: padded region in screenshot pixels, crop rect in native pixels,
/// and exact global-point frame of the cropped output.
public struct ZoomCropPlan: Equatable {
    /// Padded and clipped region in the source screenshot's pixel space.
    public var paddedScreenshotRect: CGRect
    /// Integer pixel crop rect inside a native-resolution capture of the window.
    public var nativeCropRect: CGRect
    /// Exact global-point rect covered by `nativeCropRect`.
    public var globalFrame: CGRect

    public init(paddedScreenshotRect: CGRect, nativeCropRect: CGRect, globalFrame: CGRect) {
        self.paddedScreenshotRect = paddedScreenshotRect
        self.nativeCropRect = nativeCropRect
        self.globalFrame = globalFrame
    }
}

public enum ScreenCapture {
    public static let defaultMaxDimension = 1280
    public static let zoomMaxDimension = 1600
    public static let jpegQuality: Double = 0.8

    // MARK: permissions & screen lock

    public static var hasScreenRecordingPermission: Bool {
        CGPreflightScreenCaptureAccess()
    }

    /// True when the macOS session reports that the screen is locked.
    public static func isScreenLocked() -> Bool {
        guard let dict = CGSessionCopyCurrentDictionary() as? [String: Any] else { return false }
        if let locked = dict["CGSSessionScreenIsLocked"] as? Bool, locked { return true }
        if let num = dict["CGSSessionScreenIsLocked"] as? NSNumber, num.boolValue { return true }
        return false
    }

    static func isPermissionError(_ error: Error) -> Bool {
        let ns = error as NSError
        // SCStreamError.userDeclined == -3801 (com.apple.ScreenCaptureKit.SCStreamErrorDomain)
        if ns.domain == SCStreamErrorDomain, ns.code == SCStreamError.userDeclined.rawValue {
            return true
        }
        let desc = ns.localizedDescription.lowercased()
        return desc.contains("declined") || desc.contains("permission") || desc.contains("tcc")
    }

    // MARK: display geometry

    public static func displayScale(for displayId: CGDirectDisplayID) -> Double {
        if let mode = CGDisplayCopyDisplayMode(displayId), mode.width > 0 {
            let s = Double(mode.pixelWidth) / Double(mode.width)
            if s > 0 { return s }
        }
        return 1.0
    }

    public static func displayBounds(for displayId: CGDirectDisplayID) -> CGRect {
        CGDisplayBounds(displayId)
    }

    public static func activeDisplayIds() -> [CGDirectDisplayID] {
        var count: UInt32 = 0
        CGGetActiveDisplayList(0, nil, &count)
        guard count > 0 else { return [CGMainDisplayID()] }
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
        CGGetActiveDisplayList(count, &ids, &count)
        return Array(ids.prefix(Int(count)))
    }

    /// Best display containing the center of `rect` (or largest intersection), falling back to main display.
    public static func displayForRect(_ rect: CGRect) -> CGDirectDisplayID {
        let center = CGPoint(x: rect.midX, y: rect.midY)
        let ids = activeDisplayIds()
        if let hit = ids.first(where: { CGDisplayBounds($0).contains(center) }) {
            return hit
        }
        var bestId = CGMainDisplayID()
        var bestArea: CGFloat = 0
        for id in ids {
            let inter = CGDisplayBounds(id).intersection(rect)
            if !inter.isNull {
                let area = inter.width * inter.height
                if area > bestArea {
                    bestArea = area
                    bestId = id
                }
            }
        }
        return bestId
    }

    // MARK: pure image sizing & zoom geometry

    /// Aspect-preserving target dimensions capped so `max(width, height) <= maxDimension`.
    /// `maxDimension <= 0` keeps the original dimensions.
    public static func scaledSize(width: Int, height: Int, maxDimension: Int) -> (width: Int, height: Int) {
        let w0 = max(1, width)
        let h0 = max(1, height)
        guard maxDimension > 0 else { return (w0, h0) }
        let longest = max(w0, h0)
        guard longest > maxDimension else { return (w0, h0) }
        let ratio = Double(maxDimension) / Double(longest)
        return (max(1, Int((Double(w0) * ratio).rounded())), max(1, Int((Double(h0) * ratio).rounded())))
    }

    /// Computes the 20%-padded, bounds-clipped zoom crop plan.
    ///
    /// - Parameters:
    ///   - x1, y1, x2, y2: Corner coordinates in the previous screenshot's pixel space.
    ///   - screenshotSize: Dimensions of that previous screenshot (in pixels).
    ///   - nativeSize: Native-resolution capture dimensions of the window (in pixels).
    ///   - windowBounds: Current window bounds in Quartz global points.
    ///   - paddingFraction: Fractional margin added to each side (default 0.20).
    public static func planZoomCrop(
        x1: Double, y1: Double, x2: Double, y2: Double,
        screenshotSize: CGSize,
        nativeSize: CGSize,
        windowBounds: CGRect,
        paddingFraction: Double = 0.20
    ) throws -> ZoomCropPlan {
        let minX = min(x1, x2)
        let maxX = max(x1, x2)
        let minY = min(y1, y2)
        let maxY = max(y1, y2)
        let rw = maxX - minX
        let rh = maxY - minY
        guard rw > 0, rh > 0 else {
            throw ToolError.invalid("zoom region must have positive width and height")
        }
        let sw = Double(screenshotSize.width)
        let sh = Double(screenshotSize.height)
        guard sw > 0, sh > 0 else {
            throw ToolError("no_screenshot_geometry", "stored screenshot geometry has empty size")
        }

        let padX = rw * paddingFraction
        let padY = rh * paddingFraction
        let px1 = max(0.0, min(sw, minX - padX))
        let py1 = max(0.0, min(sh, minY - padY))
        let px2 = max(0.0, min(sw, maxX + padX))
        let py2 = max(0.0, min(sh, maxY + padY))
        guard px2 > px1, py2 > py1 else {
            throw ToolError.invalid("zoom region is outside the screenshot bounds")
        }

        let fx1 = px1 / sw
        let fy1 = py1 / sh
        let fx2 = px2 / sw
        let fy2 = py2 / sh

        let natW = max(1, Int(nativeSize.width.rounded()))
        let natH = max(1, Int(nativeSize.height.rounded()))
        let cx1 = max(0, min(natW - 1, Int((fx1 * Double(natW)).rounded(.down))))
        let cy1 = max(0, min(natH - 1, Int((fy1 * Double(natH)).rounded(.down))))
        let cx2 = max(cx1 + 1, min(natW, Int((fx2 * Double(natW)).rounded(.up))))
        let cy2 = max(cy1 + 1, min(natH, Int((fy2 * Double(natH)).rounded(.up))))

        let gx1 = Double(windowBounds.minX) + (Double(cx1) / Double(natW)) * Double(windowBounds.width)
        let gy1 = Double(windowBounds.minY) + (Double(cy1) / Double(natH)) * Double(windowBounds.height)
        let gw = (Double(cx2 - cx1) / Double(natW)) * Double(windowBounds.width)
        let gh = (Double(cy2 - cy1) / Double(natH)) * Double(windowBounds.height)

        return ZoomCropPlan(
            paddedScreenshotRect: CGRect(x: px1, y: py1, width: px2 - px1, height: py2 - py1),
            nativeCropRect: CGRect(x: cx1, y: cy1, width: cx2 - cx1, height: cy2 - cy1),
            globalFrame: CGRect(x: gx1, y: gy1, width: gw, height: gh)
        )
    }

    // MARK: CGImage resize & JPEG encode

    public static func resizeCGImage(_ image: CGImage, width: Int, height: Int) -> CGImage? {
        if image.width == width && image.height == height { return image }
        let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB()
        let bitmapInfo = CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
        guard let ctx = CGContext(
            data: nil,
            width: width,
            height: height,
            bitsPerComponent: 8,
            bytesPerRow: 0,
            space: colorSpace,
            bitmapInfo: bitmapInfo.rawValue
        ) else {
            return nil
        }
        ctx.interpolationQuality = .high
        ctx.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
        return ctx.makeImage()
    }

    public static func encodeJPEG(_ image: CGImage, quality: Double = jpegQuality) -> Data? {
        let data = NSMutableData()
        guard let dest = CGImageDestinationCreateWithData(data, UTType.jpeg.identifier as CFString, 1, nil) else {
            return nil
        }
        CGImageDestinationAddImage(dest, image, [kCGImageDestinationLossyCompressionQuality: quality] as CFDictionary)
        return CGImageDestinationFinalize(dest) ? (data as Data) : nil
    }

    // MARK: live capture via ScreenCaptureKit

    /// Captures a single window at native backing scale (ignoring drop shadow), then scales down to `maxDimension`.
    /// Throws `ToolError("permission_denied", ...)` if Screen Recording is missing; returns `nil` when the window
    /// is minimized or otherwise unavailable for pixel capture (`px_capture_unavailable`).
    public static func captureWindow(
        _ windowInfo: WindowInfo,
        isMinimized: Bool = false,
        maxDimension: Int = defaultMaxDimension,
        quality: Double = jpegQuality
    ) async throws -> CapturedImage? {
        guard hasScreenRecordingPermission else {
            throw ToolError(
                "permission_denied",
                "Screen Recording permission is required for screenshots; grant access to NexComputer in System Settings -> Privacy & Security -> Screen Recording (or pass include_screenshot:false)"
            )
        }
        if isMinimized { return nil }

        let content: SCShareableContent
        do {
            content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
        } catch {
            if isPermissionError(error) {
                throw ToolError(
                    "permission_denied",
                    "Screen Recording permission denied by ScreenCaptureKit: \(error.localizedDescription)"
                )
            }
            return nil
        }

        guard let scWindow = content.windows.first(where: { $0.windowID == windowInfo.windowId }) else {
            return nil
        }

        let filter = SCContentFilter(desktopIndependentWindow: scWindow)
        let displayId = displayForRect(windowInfo.bounds)
        let scale = max(Double(filter.pointPixelScale), displayScale(for: displayId))
        let nativeW = max(1, Int((Double(windowInfo.bounds.width) * scale).rounded()))
        let nativeH = max(1, Int((Double(windowInfo.bounds.height) * scale).rounded()))

        let cfg = SCStreamConfiguration()
        cfg.width = nativeW
        cfg.height = nativeH
        cfg.showsCursor = false
        cfg.scalesToFit = true
        cfg.ignoreShadowsSingleWindow = true

        let rawImage: CGImage
        do {
            rawImage = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: cfg)
        } catch {
            if isPermissionError(error) {
                throw ToolError(
                    "permission_denied",
                    "Screen Recording permission denied while capturing window: \(error.localizedDescription)"
                )
            }
            return nil
        }

        let (targetW, targetH) = scaledSize(width: rawImage.width, height: rawImage.height, maxDimension: maxDimension)
        guard let finalImage = resizeCGImage(rawImage, width: targetW, height: targetH),
              let jpeg = encodeJPEG(finalImage, quality: quality)
        else {
            return nil
        }

        let geom = PixelGeometry(frame: windowInfo.bounds, imageSize: CGSize(width: finalImage.width, height: finalImage.height))
        return CapturedImage(
            jpeg: jpeg,
            width: finalImage.width,
            height: finalImage.height,
            nativeWidth: rawImage.width,
            nativeHeight: rawImage.height,
            scaleFactor: scale,
            geometry: geom
        )
    }

    /// Captures a window at native resolution and crops to a padded region from the previous screenshot.
    public static func captureWindowZoom(
        _ windowInfo: WindowInfo,
        pixelGeometry: PixelGeometry,
        x1: Double, y1: Double, x2: Double, y2: Double,
        isMinimized: Bool = false
    ) async throws -> (image: CapturedImage, plan: ZoomCropPlan) {
        guard hasScreenRecordingPermission else {
            throw ToolError(
                "permission_denied",
                "Screen Recording permission is required for zoom; grant access to NexComputer in System Settings -> Privacy & Security -> Screen Recording"
            )
        }
        if isMinimized {
            throw ToolError("window_not_visible", "window \(windowInfo.windowId) is minimized and cannot be zoomed")
        }

        let content: SCShareableContent
        do {
            content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
        } catch {
            if isPermissionError(error) {
                throw ToolError(
                    "permission_denied",
                    "Screen Recording permission denied by ScreenCaptureKit: \(error.localizedDescription)"
                )
            }
            throw ToolError("internal_error", "ScreenCaptureKit failed: \(error.localizedDescription)")
        }

        guard let scWindow = content.windows.first(where: { $0.windowID == windowInfo.windowId }) else {
            throw ToolError("window_not_visible", "window \(windowInfo.windowId) is not available for capture")
        }

        let filter = SCContentFilter(desktopIndependentWindow: scWindow)
        let displayId = displayForRect(windowInfo.bounds)
        let scale = max(Double(filter.pointPixelScale), displayScale(for: displayId))
        let nativeW = max(1, Int((Double(windowInfo.bounds.width) * scale).rounded()))
        let nativeH = max(1, Int((Double(windowInfo.bounds.height) * scale).rounded()))

        let cfg = SCStreamConfiguration()
        cfg.width = nativeW
        cfg.height = nativeH
        cfg.showsCursor = false
        cfg.scalesToFit = true
        cfg.ignoreShadowsSingleWindow = true

        let rawImage: CGImage
        do {
            rawImage = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: cfg)
        } catch {
            if isPermissionError(error) {
                throw ToolError(
                    "permission_denied",
                    "Screen Recording permission denied while zooming window: \(error.localizedDescription)"
                )
            }
            throw ToolError("window_not_visible", "could not capture window \(windowInfo.windowId): \(error.localizedDescription)")
        }

        let plan = try planZoomCrop(
            x1: x1, y1: y1, x2: x2, y2: y2,
            screenshotSize: pixelGeometry.imageSize,
            nativeSize: CGSize(width: rawImage.width, height: rawImage.height),
            windowBounds: windowInfo.bounds
        )

        guard let cropped = rawImage.cropping(to: plan.nativeCropRect) else {
            throw ToolError("internal_error", "failed to crop window capture")
        }

        let (targetW, targetH) = scaledSize(width: cropped.width, height: cropped.height, maxDimension: zoomMaxDimension)
        guard let finalImage = resizeCGImage(cropped, width: targetW, height: targetH),
              let jpeg = encodeJPEG(finalImage, quality: jpegQuality)
        else {
            throw ToolError("internal_error", "failed to encode zoom JPEG")
        }

        let zoomGeom = PixelGeometry(frame: plan.globalFrame, imageSize: CGSize(width: finalImage.width, height: finalImage.height))
        let captured = CapturedImage(
            jpeg: jpeg,
            width: finalImage.width,
            height: finalImage.height,
            nativeWidth: cropped.width,
            nativeHeight: cropped.height,
            scaleFactor: scale,
            geometry: zoomGeom
        )
        return (captured, plan)
    }

    /// Captures an entire display at native backing scale, then scales down to `maxDimension`.
    public static func captureDisplay(
        displayId requestedId: CGDirectDisplayID?,
        maxDimension: Int = defaultMaxDimension,
        quality: Double = jpegQuality
    ) async throws -> (displayId: CGDirectDisplayID, bounds: CGRect, scaleFactor: Double, image: CapturedImage) {
        guard hasScreenRecordingPermission else {
            throw ToolError(
                "permission_denied",
                "Screen Recording permission is required for get_desktop_state; grant access to NexComputer in System Settings -> Privacy & Security -> Screen Recording"
            )
        }

        let content: SCShareableContent
        do {
            content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
        } catch {
            if isPermissionError(error) {
                throw ToolError(
                    "permission_denied",
                    "Screen Recording permission denied by ScreenCaptureKit: \(error.localizedDescription)"
                )
            }
            throw ToolError("internal_error", "ScreenCaptureKit failed: \(error.localizedDescription)")
        }

        let scDisplay: SCDisplay
        if let requestedId {
            guard let found = content.displays.first(where: { $0.displayID == requestedId }) else {
                throw ToolError.invalid("display_id \(requestedId) not found")
            }
            scDisplay = found
        } else {
            let mainId = CGMainDisplayID()
            guard let found = content.displays.first(where: { $0.displayID == mainId }) ?? content.displays.first else {
                throw ToolError("internal_error", "no active display found")
            }
            scDisplay = found
        }

        let displayId = scDisplay.displayID
        let bounds = displayBounds(for: displayId)
        let filter = SCContentFilter(display: scDisplay, excludingWindows: [])
        let scale = max(Double(filter.pointPixelScale), displayScale(for: displayId))
        let nativeW = max(1, Int((Double(bounds.width) * scale).rounded()))
        let nativeH = max(1, Int((Double(bounds.height) * scale).rounded()))

        let cfg = SCStreamConfiguration()
        cfg.width = nativeW
        cfg.height = nativeH
        cfg.showsCursor = true
        cfg.scalesToFit = true

        let rawImage: CGImage
        do {
            rawImage = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: cfg)
        } catch {
            if isPermissionError(error) {
                throw ToolError(
                    "permission_denied",
                    "Screen Recording permission denied while capturing display: \(error.localizedDescription)"
                )
            }
            throw ToolError("internal_error", "could not capture display \(displayId): \(error.localizedDescription)")
        }

        let (targetW, targetH) = scaledSize(width: rawImage.width, height: rawImage.height, maxDimension: maxDimension)
        guard let finalImage = resizeCGImage(rawImage, width: targetW, height: targetH),
              let jpeg = encodeJPEG(finalImage, quality: quality)
        else {
            throw ToolError("internal_error", "failed to encode desktop JPEG")
        }

        let geom = PixelGeometry(frame: bounds, imageSize: CGSize(width: finalImage.width, height: finalImage.height))
        let captured = CapturedImage(
            jpeg: jpeg,
            width: finalImage.width,
            height: finalImage.height,
            nativeWidth: rawImage.width,
            nativeHeight: rawImage.height,
            scaleFactor: scale,
            geometry: geom
        )
        return (displayId, bounds, scale, captured)
    }
}
