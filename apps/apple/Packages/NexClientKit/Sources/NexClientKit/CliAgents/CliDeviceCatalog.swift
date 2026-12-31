import Foundation

public enum CliDeviceMergePurpose: Sendable {
    case dispatch
    case sessions
}

/// Computer identity comes from the device directory, runtime capabilities from NexAgent.
public enum CliDeviceCatalog {
    public static let unknownDeviceName = "未知设备"
    public static let unavailableDeviceName = "设备不可用"

    public static func isVisibleManagedDevice(_ device: ManagedDevice) -> Bool {
        device.online || device.wakeable || device.nexbot?.isUpgrading == true
    }

    private static func readableName(_ value: String?) -> String? {
        guard let name = value?.trimmingCharacters(in: .whitespacesAndNewlines),
              !name.isEmpty, UUID(uuidString: name) == nil else { return nil }
        return name
    }

    public static func deviceDisplayName(_ device: CliDevice?) -> String {
        readableName(device?.name) ?? unknownDeviceName
    }

    private static func computerID(_ card: ManagedDevice) -> String? {
        guard card.isComputer, card.platform != "mobile", card.platform != "web",
              let id = card.deviceId?.trimmingCharacters(in: .whitespacesAndNewlines),
              !id.isEmpty else { return nil }
        return id
    }

    /// Merges `/api/cli-agents` devices with the last successful `/api/clients` directory.
    /// - `dispatch`: includes only visible computers with `deviceId` (online/wakeable follow `managed`,
    ///   `cliAgents`/`accounts` join from `cli`); falls back to `cli` only when `managed == nil`.
    /// - `sessions`: keeps `cli` online/capability semantics while applying real computer names from `managed`.
    public static func mergeDevices(
        cli: [CliDevice],
        managed: [ManagedDevice]?,
        purpose: CliDeviceMergePurpose
    ) -> [CliDevice] {
        let known = Dictionary(cli.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        var result: [CliDevice] = []
        var seen = Set<String>()

        for card in managed ?? [] {
            guard let rawId = computerID(card), !seen.contains(rawId) else { continue }
            let agent = known[rawId]
            guard isVisibleManagedDevice(card) || (purpose == .sessions && agent != nil) else { continue }
            let resolvedName = readableName(card.name) ?? readableName(card.hostname) ?? deviceDisplayName(agent)
            let live = purpose == .sessions ? agent : nil
            seen.insert(rawId)
            result.append(CliDevice(
                id: rawId,
                name: resolvedName,
                online: live?.online ?? card.online,
                wakeable: live?.wakeable ?? card.wakeable,
                cliAgents: purpose == .dispatch && agent?.online != true ? nil : agent?.cliAgents,
                accounts: agent?.accounts
            ))
        }

        // A missing /api/clients directory (offline or older Core) differs from a successful empty one.
        if managed == nil || purpose == .sessions {
            for device in cli {
                guard !seen.contains(device.id) else { continue }
                if managed != nil && device.cliAgents == nil && !device.wakeable { continue }
                if purpose == .dispatch && !device.online && !device.wakeable { continue }
                seen.insert(device.id)
                var copy = device
                copy.name = deviceDisplayName(device)
                result.append(copy)
            }
        }

        return result
    }

    /// Computer names by `deviceId` from `/api/clients` (including offline computers) so historical
    /// sessions keep real computer names instead of showing UUIDs.
    public static func managedComputerNames(from managed: [ManagedDevice]?) -> [String: String] {
        var names: [String: String] = [:]
        for card in managed ?? [] {
            guard let id = computerID(card), names[id] == nil else { continue }
            names[id] = readableName(card.name) ?? readableName(card.hostname)
        }
        return names
    }
}
