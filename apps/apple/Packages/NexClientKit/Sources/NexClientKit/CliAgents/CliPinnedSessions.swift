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

    private static func readRaw(from defaults: UserDefaults, forKey key: String) -> [CliSessionKey] {
        if let array = defaults.stringArray(forKey: key) {
            return array
        }
        if let json = defaults.string(forKey: key),
           let data = json.data(using: .utf8),
           let decoded = try? JSONDecoder().decode([CliSessionKey].self, from: data) {
            return decoded
        }
        return []
    }

    /// Reads persisted pinned session keys from `defaults` (`nexbot.cliPinned` or `nexbot.cliPinned:<scope>`).
    /// Accepts either a plist `[String]` or a JSON-encoded `[String]`.
    /// When `existing` is supplied, drops sessions that no longer exist.
    /// Does not migrate legacy global pins; call `migrateLegacy` or `reconcile` after the account and session list are confirmed.
    public static func load(
        from defaults: UserDefaults = .standard,
        scope: String? = nil,
        existing: Set<CliSessionKey>? = nil,
        limit: Int = maxCount
    ) -> [CliSessionKey] {
        let key = storageKey(scope: scope)
        let raw = readRaw(from: defaults, forKey: key)
        if let existing {
            return prune(raw, existing: existing, limit: limit)
        }
        return normalize(raw, limit: limit)
    }

    /// Claims legacy global pins (`nexbot.cliPinned`) that exist in `existing` into the account-scoped key
    /// (`nexbot.cliPinned:<scope>`). Unmatched keys stay in legacy storage for other accounts, and the legacy key
    /// is removed only when no valid keys remain. Existing scoped pins are merged without being overwritten.
    @discardableResult
    public static func migrateLegacy(
        in defaults: UserDefaults = .standard,
        scope: String?,
        existing: Set<CliSessionKey>,
        limit: Int = maxCount
    ) -> [CliSessionKey] {
        guard limit > 0 else { return [] }
        let scopedKey = storageKey(scope: scope)
        let legacyKey = storageKey(scope: nil)
        let currentScoped = load(from: defaults, scope: scope, limit: limit)
        guard scopedKey != legacyKey else { return currentScoped }
        guard defaults.object(forKey: legacyKey) != nil else { return currentScoped }

        let rawLegacy = readRaw(from: defaults, forKey: legacyKey)
        let cleanedLegacy = normalize(rawLegacy, limit: max(rawLegacy.count, 1))
        guard !cleanedLegacy.isEmpty else {
            defaults.removeObject(forKey: legacyKey)
            return currentScoped
        }

        let claimed = cleanedLegacy.filter { existing.contains($0) }
        guard !claimed.isEmpty else {
            return currentScoped
        }

        let remaining = cleanedLegacy.filter { !existing.contains($0) }
        let newFromLegacy = claimed.filter { !currentScoped.contains($0) }
        let merged = normalize(newFromLegacy + currentScoped, limit: limit)
        save(merged, to: defaults, scope: scope, limit: limit)

        if remaining.isEmpty {
            defaults.removeObject(forKey: legacyKey)
        } else {
            defaults.set(remaining, forKey: legacyKey)
        }
        return merged
    }

    /// Reconciles `current` pins against the authoritative `existing` session set for `scope`:
    /// prunes keys no longer in `existing`, then claims any matching legacy global pins without
    /// overwriting existing scoped pins or deleting unmatched legacy keys belonging to other accounts.
    @discardableResult
    public static func reconcile(
        _ current: [CliSessionKey],
        in defaults: UserDefaults = .standard,
        scope: String?,
        existing: Set<CliSessionKey>,
        limit: Int = maxCount
    ) -> [CliSessionKey] {
        let scopedKey = storageKey(scope: scope)
        let legacyKey = storageKey(scope: nil)
        let pruned = prune(current, existing: existing, limit: limit)
        guard scopedKey != legacyKey else { return pruned }
        let stored = load(from: defaults, scope: scope, limit: limit)
        if pruned != current || pruned != stored {
            save(pruned, to: defaults, scope: scope, limit: limit)
        }
        if defaults.object(forKey: legacyKey) != nil {
            return migrateLegacy(in: defaults, scope: scope, existing: existing, limit: limit)
        }
        return pruned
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
