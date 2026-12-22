import SwiftUI

enum AppAppearance: String, CaseIterable, Identifiable {
    case system, light, dark
    static let storageKey = "nexbot.theme"

    private static let legacyStorageKey = "nexbot.dark"

    var id: String { rawValue }

    var label: String {
        switch self {
        case .system: "跟随系统"
        case .light: "浅色"
        case .dark: "深色"
        }
    }

    var colorScheme: ColorScheme? {
        switch self {
        case .system: nil
        case .light: .light
        case .dark: .dark
        }
    }

    static var current: AppAppearance {
        UserDefaults.standard.string(forKey: storageKey).flatMap(AppAppearance.init) ?? .system
    }

    /// Migrates the pre-Tone `nexbot.dark` preference once when `nexbot.theme` is unset.
    static func migrateLegacyIfNeeded(defaults: UserDefaults = .standard) {
        guard defaults.string(forKey: storageKey) == nil,
              let legacy = defaults.string(forKey: legacyStorageKey),
              let mapped = AppAppearance(rawValue: legacy) else {
            return
        }
        defaults.set(mapped.rawValue, forKey: storageKey)
    }
}
