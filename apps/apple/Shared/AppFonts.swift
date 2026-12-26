import CoreText
import Foundation
import SwiftUI
#if os(macOS)
import AppKit
#elseif os(iOS)
import UIKit
#endif

enum AppFonts {
    private static let latinFile = "InterVariable"
    private static let cjkFile = "MiSansVF"
    private static let latinPostScriptName = "InterVariable"
    private static let latinFamilyName = "Inter Variable"
    private static let cjkPostScriptName = "MiSansVF"
    private static let cjkFamilyName = "MiSans VF"

    /// Four-character OpenType `wght` axis tag (`'wght'` = 0x77676874).
    private static let weightAxisTag = 0x7767_6874

    private struct CacheKey: Hashable {
        let sizeHalfPoint: Int
        let weight: Int
    }

    private static let lock = NSLock()
    private nonisolated(unsafe) static var registered = false
    private nonisolated(unsafe) static var hasLatin = false
    private nonisolated(unsafe) static var hasCJK = false
    private nonisolated(unsafe) static var cache: [CacheKey: CTFont] = [:]

    /// 启动时调用一次：用 CTFontManagerRegisterFontsForURL(.process) 注册包里的 MiSansVF.ttf、InterVariable.ttf；没有文件就什么都不做。
    @MainActor static func register() {
        lock.lock()
        if registered {
            lock.unlock()
            return
        }
        registered = true
        lock.unlock()

        let latinOK = registerFont(named: latinFile)
        let cjkOK = registerFont(named: cjkFile)

        lock.lock()
        hasLatin = latinOK
        hasCJK = cjkOK
        cache.removeAll()
        lock.unlock()
    }

    private static func registerFont(named name: String) -> Bool {
        guard let url = Bundle.main.url(forResource: name, withExtension: "ttf")
            ?? Bundle.main.url(forResource: name, withExtension: "ttf", subdirectory: "Fonts") else {
            return false
        }
        var error: Unmanaged<CFError>?
        if CTFontManagerRegisterFontsForURL(url as CFURL, .process, &error) {
            return true
        }
        guard let cfError = error?.takeRetainedValue() else { return false }
        return CFErrorGetCode(cfError) == CTFontManagerError.alreadyRegistered.rawValue
    }

    static func clampedWeight(_ weight: Font.Weight) -> Font.Weight {
        switch weight {
        case .semibold, .bold, .heavy, .black: .semibold
        case .medium: .medium
        default: .regular
        }
    }

    private static func axisWeight(_ weight: Font.Weight) -> Int {
        switch weight {
        case .semibold, .bold, .heavy, .black: 600
        case .medium: 500
        default: 400
        }
    }

    /// The smallest text in the interface, as on the web (docs/plans/2026-12-16-tone-ui-redesign.md, section 2).
    static let minimumSize: CGFloat = 12

    static func font(_ requested: CGFloat, weight: Font.Weight = .regular) -> Font {
        let size = max(requested, minimumSize)
        if let ctFont = cachedCTFont(size: size, weight: weight) {
            return Font(ctFont)
        }
        return .system(size: size, weight: clampedWeight(weight))
    }

    #if os(macOS)
    static func platformFont(_ size: CGFloat, weight: Font.Weight = .regular) -> NSFont {
        if let ctFont = cachedCTFont(size: size, weight: weight) {
            return ctFont as NSFont
        }
        let nsWeight: NSFont.Weight = switch clampedWeight(weight) {
        case .semibold: .semibold
        case .medium: .medium
        default: .regular
        }
        return .systemFont(ofSize: size, weight: nsWeight)
    }
    #elseif os(iOS)
    static func platformFont(_ size: CGFloat, weight: Font.Weight = .regular) -> UIFont {
        if let font = cachedCTFont(size: size, weight: weight) { return font as UIFont }
        let uiWeight: UIFont.Weight = switch clampedWeight(weight) {
        case .semibold: .semibold
        case .medium: .medium
        default: .regular
        }
        return .systemFont(ofSize: size, weight: uiWeight)
    }
    #endif

    private static func cachedCTFont(size: CGFloat, weight: Font.Weight) -> CTFont? {
        let clampedSize = max(1, size)
        let wght = axisWeight(weight)
        let key = CacheKey(sizeHalfPoint: Int((clampedSize * 2).rounded()), weight: wght)

        lock.lock()
        let latinAvailable = hasLatin
        let cjkAvailable = hasCJK
        if let existing = cache[key] {
            lock.unlock()
            return existing
        }
        lock.unlock()

        guard latinAvailable || cjkAvailable else { return nil }
        let resolvedSize = CGFloat(key.sizeHalfPoint) / 2
        guard let built = buildCTFont(size: resolvedSize, wght: Double(wght), latin: latinAvailable, cjk: cjkAvailable) else {
            return nil
        }

        lock.lock()
        cache[key] = built
        lock.unlock()
        return built
    }

    private static func buildCTFont(size: CGFloat, wght: Double, latin: Bool, cjk: Bool) -> CTFont? {
        let cjkFont = cjk ? makeCTFont(postScript: cjkPostScriptName, family: cjkFamilyName, size: size, wght: wght, cascade: []) : nil
        if latin {
            let cascade = cjkFont.map { [CTFontCopyFontDescriptor($0)] } ?? []
            if let latinFont = makeCTFont(postScript: latinPostScriptName, family: latinFamilyName, size: size, wght: wght, cascade: cascade) {
                return latinFont
            }
        }
        return cjkFont
    }

    private static func makeCTFont(
        postScript: String,
        family: String,
        size: CGFloat,
        wght: Double,
        cascade: [CTFontDescriptor]
    ) -> CTFont? {
        let variation: [NSNumber: NSNumber] = [
            NSNumber(value: weightAxisTag): NSNumber(value: wght),
        ]
        for (key, name) in [(kCTFontNameAttribute, postScript), (kCTFontFamilyNameAttribute, family)] {
            var attributes: [CFString: Any] = [
                key: name as CFString,
                kCTFontSizeAttribute: NSNumber(value: Double(size)),
                kCTFontVariationAttribute: variation as CFDictionary,
            ]
            if !cascade.isEmpty {
                attributes[kCTFontCascadeListAttribute] = cascade as CFArray
            }
            let descriptor = CTFontDescriptorCreateWithAttributes(attributes as CFDictionary)
            let font = CTFontCreateWithFontDescriptor(descriptor, size, nil)
            let resolvedPS = CTFontCopyPostScriptName(font) as String
            let resolvedFamily = CTFontCopyFamilyName(font) as String
            if resolvedPS == postScript || resolvedFamily == family {
                return font
            }
        }
        return nil
    }
}

extension Theme {
    /// Inter Variable 显示拉丁字母和数字，MiSans VF 显示中文（字体级联）；字体没注册时退回系统字体。
    static func font(_ size: CGFloat, weight: Font.Weight = .regular) -> Font {
        AppFonts.font(size, weight: weight)
    }
}
