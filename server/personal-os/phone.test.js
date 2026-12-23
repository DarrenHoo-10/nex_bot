import { expect, it } from "vitest";
import { isDeviceRead } from "./computer.ts";
import { leaseResources } from "./device-leases.ts";
import { validatePhone } from "./phone.ts";
const snapshot = "1234567890abcdef";
const phone = { action: "device.phone", deviceId: "phone" };
it("keeps phone observation and gestures on the same screen lease and distinguishes effects", () => {
    for (const [operation, parameters] of Object.entries({
        list_apps: {}, get_state: {}, screenshot: { snapshot }, open_app: { packageName: "org.example.notes" },
        tap: { snapshot, node: 1 }, long_press: { snapshot, node: 150 }, input_text: { snapshot, node: 2, text: "明天见 🌤️" },
        scroll: { snapshot, node: 1, direction: "backward" }, swipe: { snapshot, direction: "up" }, back: { snapshot }, home: { snapshot },
    })) {
        const args = { ...phone, operation, parameters };
        expect(() => validatePhone(args)).not.toThrow();
        expect(leaseResources(phone.action, args)).toEqual(["screen"]);
        expect(isDeviceRead(phone.action, args)).toBe(["list_apps", "get_state", "screenshot"].includes(operation));
    }
});
it("refuses arbitrary intents, coordinates, unsupported operations and malformed inputs", () => {
    for (const args of [
        { operation: "constructor" }, { operation: "shell" }, { operation: "get_state", command: "ignored" },
        { operation: "open_app", parameters: { packageName: "https://example.invalid/" } },
        { operation: "open_app", parameters: { packageName: "org.example", intent: "anything" } },
        { operation: "tap", parameters: { snapshot, x: 20, y: 30 } }, { operation: "screenshot" },
        { operation: "back", parameters: { snapshot: "old" } }, { operation: "swipe", parameters: { snapshot, direction: "forward" } },
        ...[0, -1, 1.5, 151, "1"].map(node => ({ operation: "tap", parameters: { snapshot, node } })),
        ...["a\nb", "a‮b", "x".repeat(501)].map(text => ({ operation: "input_text", parameters: { snapshot, node: 1, text } })),
    ])
        expect(() => validatePhone({ ...phone, ...args })).toThrow();
});
