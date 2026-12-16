import Foundation

// Agent area phase 3 (macOS): pure state & persistence logic for sessions pinned to the right-hand pane.
// Up to 3 pinned sessions, oldest evicted on overflow, deduplicated, persisted under `nexbot.cliPinned`,
// pruning missing sessions on load/refresh, and hiding the active main-pane session.

public enum CliPinnedSessions {
    public static let storageKey = "nexbot.cliPinned"
    public static let maxCount = 3

    /// Account-scoped UserDefaults key (`nexbot.cliPinned:<scope>`) when `scope` is non-empty,
    /// falling back to `nexbot.cliPinned`.
    public static func storageKey(scope: String?) -> String {
        let trimmed = scope?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return trimmed.isEmpty ? storageKey : "\(storageKey):\(trimmed)"
    }

    /// Removes empty keys, launch placeholder keys and duplicates (keeping earliest occurrence),
    /// then trims from the front so at most `limit` most-recent pins remain.
    public static func normalize(_ keys: [CliSessionKey], limit: Int = maxCount) -> [CliSessionKey] {
        guard limit > 0 else { return [] }
        var seen = Set<CliSessionKey>()
        var out: [CliSessionKey] = []
        out.reserveCapacity(min(keys.count, limit))
        for raw in keys {
            let key = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !key.isEmpty, !CliLaunches.isLaunchKey(key), seen.insert(key).inserted else { continue }
            out.append(key)
        }
        if out.count > limit {
            return Array(out.suffix(limit))
        }
        return out
    }

    /// Pins `key` into `keys`. Already-pinned keys are kept in place (no duplicate, no eviction);
    /// new keys append to the end and evict the oldest when count exceeds `limit`.
    public static func pin(
        _ key: CliSessionKey,
        in keys: [CliSessionKey],
        limit: Int = maxCount
    ) -> [CliSessionKey] {
        let clean = normalize(keys, limit: limit)
        let target = key.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !target.isEmpty, !CliLaunches.isLaunchKey(target), limit > 0 else { return clean }
        if clean.contains(target) { return clean }
        var next = clean
        next.append(target)
        if next.count > limit {
            next = Array(next.suffix(limit))
        }
        return next
    }

    /// Removes `key` from `keys`.
    public static func unpin(
        _ key: CliSessionKey,
        from keys: [CliSessionKey]
    ) -> [CliSessionKey] {
        keys.filter { $0 != key }
    }

    /// Drops keys that no longer exist in `existing`, preserving order and enforcing `limit`.
    public static func prune(
        _ keys: [CliSessionKey],
        existing: Set<CliSessionKey>,
        limit: Int = maxCount
    ) -> [CliSessionKey] {
        normalize(keys.filter { existing.contains($0) }, limit: limit)
    }

    /// Replaces `oldKey` with `newKey` in place when `oldKey` is pinned, deduplicating and enforcing `limit`.
    public static func rekey(
        _ keys: [CliSessionKey],
        from oldKey: CliSessionKey,
        to newKey: CliSessionKey,
        limit: Int = maxCount
    ) -> [CliSessionKey] {
        let target = newKey.trimmingCharacters(in: .whitespacesAndNewlines)
        guard oldKey != target, !target.isEmpty, !CliLaunches.isLaunchKey(target), keys.contains(oldKey) else {
            return normalize(keys, limit: limit)
        }
        return normalize(keys.map { $0 == oldKey ? target : $0 }, limit: limit)
    }

    /// Pinned keys visible in the right-hand pane: excludes the session currently open in the main pane.
    public static func visible(
        _ keys: [CliSessionKey],
        excluding mainKey: CliSessionKey?
    ) -> [CliSessionKey] {
        guard let mainKey, !mainKey.isEmpty else { return keys }
        return keys.filter { $0 != mainKey }
    }

    /// Picks the active tab among `visible`: keeps `current` if still visible, else selects the latest pinned tab.
    public static func resolveActive(
        _ current: CliSessionKey?,
        in visible: [CliSessionKey]
    ) -> CliSessionKey? {
        if let current, visible.contains(current) { return current }
        return visible.last
    }

    /// Reads persisted pinned session keys from `defaults` (`nexbot.cliPinned` or `nexbot.cliPinned:<scope>`).
    /// Accepts either a plist `[String]` or a JSON-encoded `[String]`.
    /// When `existing` is supplied, drops sessions that no longer exist.
    public static func load(
        from defaults: UserDefaults = .standard,
        scope: String? = nil,
        existing: Set<CliSessionKey>? = nil,
        limit: Int = maxCount
    ) -> [CliSessionKey] {
        let key = storageKey(scope: scope)
        let legacy = storageKey(scope: nil)
        // Pins saved before they were kept per account move to the first account that reads them.
        if key != legacy, defaults.object(forKey: key) == nil, let old = defaults.object(forKey: legacy) {
            defaults.set(old, forKey: key)
            defaults.removeObject(forKey: legacy)
        }
        let raw: [CliSessionKey]
        if let array = defaults.stringArray(forKey: key) {
            raw = array
        } else if let json = defaults.string(forKey: key),
                  let data = json.data(using: .utf8),
                  let decoded = try? JSONDecoder().decode([CliSessionKey].self, from: data) {
            raw = decoded
        } else {
            raw = []
        }
        if let existing {
            return prune(raw, existing: existing, limit: limit)
        }
        return normalize(raw, limit: limit)
    }

    /// Persists normalized pinned session keys to `defaults` (`nexbot.cliPinned` or `nexbot.cliPinned:<scope>`).
    public static func save(
        _ keys: [CliSessionKey],
        to defaults: UserDefaults = .standard,
        scope: String? = nil,
        limit: Int = maxCount
    ) {
        let key = storageKey(scope: scope)
        let clean = normalize(keys, limit: limit)
        if clean.isEmpty {
            defaults.removeObject(forKey: key)
        } else {
            defaults.set(clean, forKey: key)
        }
    }
}
