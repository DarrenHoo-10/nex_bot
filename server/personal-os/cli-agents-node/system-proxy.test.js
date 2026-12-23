import { describe, expect, it } from "vitest";
import { bypassEntry, claudeNetworkSettings, hasExplicitProxy, parseMacProxy, parseWindowsProxy, proxyEnvironment, systemProxyEnvironment, } from "./system-proxy.ts";
// This machine's real WinINet values on 2026-12-01 (iKuuu VPN on 12012).
const OVERRIDE = "*zhihu.com;*zhimg.com;*jd.com;100ime-iat-api.xfyun.cn;*360buyimg.com;localhost;*.local;127.*;10.*;172.16.*;172.17.*;172.2*;192.168.*;*douyin*;*xiaohongshu.com;<local>";
describe("system proxy for NexAgent launches", () => {
    it("adopts a local WinINet proxy and turns the bypass list into NO_PROXY", () => {
        const proxy = parseWindowsProxy("127.0.0.1:12012", OVERRIDE);
        expect(proxy).toMatchObject({ http: "http://127.0.0.1:12012", https: "http://127.0.0.1:12012" });
        const env = proxyEnvironment(proxy);
        expect(env).toMatchObject({ HTTP_PROXY: "http://127.0.0.1:12012", https_proxy: "http://127.0.0.1:12012" });
        const noProxy = env.NO_PROXY.split(",");
        expect(noProxy.slice(0, 3)).toEqual(["localhost", "127.0.0.1", "::1"]);
        expect(noProxy).toEqual(expect.arrayContaining([
            "zhihu.com", "jd.com", "100ime-iat-api.xfyun.cn", "local", "127.0.0.0/8", "10.0.0.0/8", "172.16.0.0/16", "192.168.0.0/16", "xiaohongshu.com",
        ]));
        // NO_PROXY cannot express a wildcard inside a label or an octet, nor "<local>".
        expect(env.NO_PROXY).not.toMatch(/douyin|172\.2\b|<local>/);
        expect(env.no_proxy).toBe(env.NO_PROXY);
    });
    it("keeps per-protocol proxies and ignores remote ones", () => {
        expect(parseWindowsProxy("http=127.0.0.1:1234;https=127.0.0.1:2345")).toMatchObject({ http: "http://127.0.0.1:1234", https: "http://127.0.0.1:2345" });
        expect(parseWindowsProxy("proxy.corp.example:8080")).toBeNull();
        expect(parseWindowsProxy("")).toBeNull();
    });
    it("converts single bypass entries", () => {
        expect(bypassEntry("*.example.com")).toBe("example.com");
        expect(bypassEntry("192.168.1.20")).toBe("192.168.1.20");
        expect(bypassEntry("169.254/16")).toBe("169.254.0.0/16");
        expect(bypassEntry("300.*")).toBeNull();
        expect(bypassEntry("*douyin*")).toBeNull();
    });
    it("reads macOS scutil output", () => {
        const output = `<dictionary> {
  ExceptionsList : <array> {
    0 : *.local
    1 : 169.254/16
  }
  HTTPEnable : 1
  HTTPPort : 7890
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 7890
  HTTPSProxy : 127.0.0.1
}`;
        const proxy = parseMacProxy(output);
        expect(proxy).toMatchObject({ http: "http://127.0.0.1:7890", https: "http://127.0.0.1:7890", bypass: ["*.local", "169.254/16"] });
        expect(parseMacProxy(output.replace(/HTTPEnable : 1/, "HTTPEnable : 0").replace(/HTTPSEnable : 1/, "HTTPSEnable : 0"))).toBeNull();
    });
    it("reads the system setting at launch, and steps aside for an explicit proxy", async () => {
        const run = async () => ({ code: 0, stdout: `127.0.0.1:12012\r\n${OVERRIDE}` });
        expect(await systemProxyEnvironment("win32", {}, run)).toMatchObject({ HTTPS_PROXY: "http://127.0.0.1:12012" });
        expect(await systemProxyEnvironment("win32", { HTTPS_PROXY: "http://10.0.0.2:3128" }, run)).toEqual({});
        expect(await systemProxyEnvironment("win32", {}, async () => ({ code: 0, stdout: "" }))).toEqual({});
        expect(await systemProxyEnvironment("linux", {}, run)).toEqual({});
        expect(hasExplicitProxy({ NO_PROXY: "*", HTTP_PROXY: "" })).toBe(false);
    });
    it("hands Claude the same variables as command-line settings", () => {
        expect(claudeNetworkSettings({})).toBeNull();
        expect(JSON.parse(claudeNetworkSettings({ HTTP_PROXY: "http://127.0.0.1:1" }))).toEqual({ env: { HTTP_PROXY: "http://127.0.0.1:1" } });
    });
});
