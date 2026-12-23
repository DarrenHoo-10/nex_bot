import { describe, expect, it, vi } from "vitest";
import { createClientTray } from "../../electron/nex-client-tray.mjs";
import { activateExistingWindow } from "../../electron/single-instance.mjs";
function makeHarness(platform = "win32", floatMenu) {
    const listeners = new Map();
    let tooltip = "";
    let menuTemplate = [];
    let destroyed = false;
    let trayCtorArgs = [];
    class FakeTray {
        constructor(...args) {
            trayCtorArgs = args;
        }
        setToolTip(next) {
            tooltip = next;
        }
        setContextMenu(menu) {
            menuTemplate = menu;
        }
        on(event, fn) {
            listeners.set(event, [...(listeners.get(event) ?? []), fn]);
        }
        isDestroyed() {
            return destroyed;
        }
        destroy() {
            destroyed = true;
        }
    }
    const win = {
        destroyed: false,
        minimized: false,
        visible: true,
        skipTaskbar: false,
        focused: false,
        isDestroyed() {
            return this.destroyed;
        },
        isMinimized() {
            return this.minimized;
        },
        isFocused() {
            return this.focused;
        },
        restore: vi.fn(function () {
            this.minimized = false;
        }),
        show: vi.fn(function () {
            this.visible = true;
        }),
        hide: vi.fn(function () {
            this.visible = false;
        }),
        focus: vi.fn(function () {
            this.focused = true;
        }),
        setSkipTaskbar: vi.fn(function (flag) {
            this.skipTaskbar = flag;
        }),
    };
    const onQuit = vi.fn();
    const tray = createClientTray({
        Tray: FakeTray,
        Menu: { buildFromTemplate: (items) => items },
        nativeImage: { createFromPath: (p) => ({ resize: (opts) => ({ path: p, ...opts }) }) },
        iconPath: "/icon.png",
        getWindow: () => win,
        floatMenu,
        onQuit,
        platform,
    });
    return {
        tray,
        win,
        onQuit,
        refresh() {
            tray.refresh();
        },
        tooltip: () => tooltip,
        menu: () => menuTemplate,
        ctorArgs: () => trayCtorArgs,
        emit(event) {
            for (const fn of listeners.get(event) ?? [])
                fn();
        },
        isDestroyed: () => destroyed,
    };
}
describe("NexBot client system tray", () => {
    it("hides to tray and restores on click or double-click with taskbar visibility synced", () => {
        const h = makeHarness();
        expect(h.ctorArgs()).toHaveLength(2);
        expect(h.tray.isHidden()).toBe(false);
        expect(h.tray.hide(h.win)).toBe(true);
        expect(h.tray.isHidden()).toBe(true);
        expect(h.win.visible).toBe(false);
        expect(h.win.skipTaskbar).toBe(true);
        h.win.minimized = true;
        h.emit("click");
        expect(h.tray.isHidden()).toBe(false);
        expect(h.win.minimized).toBe(false);
        expect(h.win.visible).toBe(true);
        expect(h.win.skipTaskbar).toBe(false);
        expect(h.win.focus).toHaveBeenCalledTimes(1);
        h.tray.hide(h.win);
        expect(activateExistingWindow([h.win])).toBe(true);
        expect(h.win.skipTaskbar).toBe(false);
        expect(h.win.visible).toBe(true);
    });
    it("only offers a floating window on a signed-in Windows client", () => {
        let loggedIn = false, open = false;
        const floatMenu = () => loggedIn ? { open, toggle: () => { open = !open; } } : undefined;
        const h = makeHarness("win32", floatMenu);
        expect(h.menu()[1]?.type).toBe("separator");
        loggedIn = true;
        h.refresh();
        expect(h.menu()[1]?.label).toBe("显示悬浮球");
        h.menu()[1]?.click?.();
        h.refresh();
        expect(h.menu()[1]?.label).toBe("关闭悬浮窗");
        expect(makeHarness("darwin", floatMenu).menu()[1]?.type).toBe("separator");
        loggedIn = false;
        h.refresh();
        expect(h.menu()[1]?.type).toBe("separator");
    });
    it("offers only open and quit: control of this computer follows the login", () => {
        const h = makeHarness();
        expect(h.menu().map((item) => item.label ?? item.type)).toEqual(["打开 NexBot", "separator", "退出 NexBot"]);
        expect(h.tooltip()).toBe("NexBot");
        h.refresh();
        expect(h.menu().map((item) => item.label ?? item.type)).toEqual(["打开 NexBot", "separator", "退出 NexBot"]);
        expect(h.tooltip()).toBe("NexBot");
        h.menu().at(-1)?.click?.();
        expect(h.onQuit).toHaveBeenCalledTimes(1);
        h.tray.destroy();
        expect(h.isDestroyed()).toBe(true);
    });
});
