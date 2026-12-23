import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { Agent, getGlobalDispatcher, setGlobalDispatcher } from "undici";
import { expect, it } from "vitest";
import { assertPublicUrl, canonicalIp, createPublicLookup, isPrivateHostname, isPrivateOrReservedIp, parseAllowedPrivateHosts, patientFetch, publicFetch, rateLimitIpKey } from "./net-guard.ts";

it("canonicalizes IPv4, IPv4-mapped IPv6 and RFC 5952 IPv6 addresses while rejecting ports and garbage", () => {
  expect(canonicalIp("127.0.0.1")).toBe("127.0.0.1");
  expect(canonicalIp("::ffff:127.0.0.1")).toBe("127.0.0.1");
  expect(canonicalIp("::FFFF:7F00:1")).toBe("127.0.0.1");
  expect(canonicalIp("2001:0db8:0000:0000:0000:0000:0000:0001")).toBe("2001:db8::1");
  expect(canonicalIp("2001:db8:0:1:0:0:0:1")).toBe("2001:db8:0:1::1");
  expect(canonicalIp("0:0:0:0:0:0:0:1")).toBe("::1");
  expect(canonicalIp("0:0:0:0:0:0:0:0")).toBe("::");
  expect(canonicalIp("127.0.0.1:8799")).toBeUndefined();
  expect(canonicalIp("[::1]:8799")).toBeUndefined();
  expect(canonicalIp("fe80::1%eth0")).toBeUndefined();
  expect(canonicalIp("0127.0.0.1")).toBeUndefined();
  expect(canonicalIp("not-an-ip")).toBeUndefined();
});

it("aggregates IPv6 rate-limit keys by /64 prefix", () => {
  expect(rateLimitIpKey("2001:db8:abcd:0012::1")).toBe("2001:db8:abcd:12::/64");
  expect(rateLimitIpKey("2001:db8:abcd:12:ffff::99")).toBe("2001:db8:abcd:12::/64");
  expect(rateLimitIpKey("203.0.113.9")).toBe("203.0.113.9");
  expect(rateLimitIpKey("::ffff:203.0.113.9")).toBe("203.0.113.9");
});

it("rejects all private, loopback, link-local, CGNAT, documentation and multicast IP ranges", () => {
  for (const blocked of [
    "0.0.0.0",
    "10.0.0.1",
    "100.64.0.1",
    "127.0.0.1",
    "169.254.169.254",
    "172.16.0.1",
    "172.31.255.254",
    "192.0.0.1",
    "192.0.2.1",
    "192.168.1.1",
    "198.18.0.1",
    "198.51.100.1",
    "203.0.113.1",
    "224.0.0.1",
    "240.0.0.1",
    "::",
    "::1",
    "::ffff:127.0.0.1",
    "::ffff:7f00:1",
    "::ffff:10.0.0.1",
    "fc00::1",
    "fd12:3456::1",
    "fe80::1",
    "ff02::1",
    "2001:db8::1",
  ]) {
    expect(isPrivateOrReservedIp(blocked), blocked).toBe(true);
  }
  for (const allowed of ["1.1.1.1", "8.8.8.8", "93.184.216.34", "2606:4700:4700::1111"]) {
    expect(isPrivateOrReservedIp(allowed), allowed).toBe(false);
  }
});

it("detects private hostnames and enforces assertPublicUrl", async () => {
  for (const host of ["localhost", "a.localhost", "printer.local", "meta.internal", "intranet", "127.0.0.1", "[::1]", "0x7f000001"]) {
    expect(isPrivateHostname(host), host).toBe(true);
  }
  expect(isPrivateHostname("api.example.com")).toBe(false);

  await expect(assertPublicUrl("http://api.example.com")).rejects.toThrow(/HTTPS/);
  await expect(assertPublicUrl("https://user:pass@api.example.com")).rejects.toThrow(/用户名或密码/);
  await expect(assertPublicUrl("https://localhost/api")).rejects.toThrow(/不允许访问本机或私有网络地址/);
  await expect(assertPublicUrl("https://api.example.com", { lookup: async () => [] })).rejects.toThrow(/解析/);
  await expect(
    assertPublicUrl("https://api.example.com", {
      lookup: async () => [{ address: "10.0.0.5", family: 4 }],
    }),
  ).rejects.toThrow(/不允许访问本机或私有网络地址/);

  const parsed = await assertPublicUrl("https://api.example.com/v1", {
    lookup: async () => [{ address: "93.184.216.34", family: 4 }],
  });
  expect(parsed.href).toBe("https://api.example.com/v1");
});

it("createPublicLookup vets all DNS answers at connect time and publicFetch rejects auto-follow and private targets", async () => {
  const mixedLookup = createPublicLookup({
    lookup: async () => [
      { address: "93.184.216.34", family: 4 },
      { address: "::ffff:127.0.0.1", family: 6 },
    ],
  });
  await expect(
    new Promise<unknown>((resolve, reject) => {
      mixedLookup("rebind.example", { all: true }, (err, addresses) => (err ? reject(err) : resolve(addresses)));
    }),
  ).rejects.toThrow(/不允许访问本机或私有网络地址/);

  const okLookup = createPublicLookup({
    lookup: async () => [{ address: "93.184.216.34", family: 4 }],
  });
  const vetted = await new Promise<unknown>((resolve, reject) => {
    okLookup("public.example", { all: true }, (err, addresses) => (err ? reject(err) : resolve(addresses)));
  });
  expect(vetted).toEqual([{ address: "93.184.216.34", family: 4 }]);

  await expect(publicFetch("https://public.example/x", { redirect: "follow" })).rejects.toThrow(/重定向/);
  await expect(publicFetch("https://127.0.0.1/x")).rejects.toThrow(/不允许访问本机或私有网络地址/);
  await expect(
    publicFetch("https://rebind.example/x", undefined, {
      lookup: async () => [{ address: "10.0.0.2", family: 4 }],
    }),
  ).rejects.toThrow(/不允许访问本机或私有网络地址/);
});

it("parseAllowedPrivateHosts exempts only exact valid public hostnames from private-IP DNS rejection", async () => {
  expect(
    parseAllowedPrivateHosts(" API.Example.COM., localhost, 10.0.0.1, *.example.com, internal, bad:443, relay.example.net "),
  ).toEqual(["api.example.com", "relay.example.net"]);

  const parsed = await assertPublicUrl("https://api.example.com/cpa", {
    allowPrivateHosts: ["api.example.com"],
    lookup: async () => [{ address: "10.73.236.243", family: 4 }],
  });
  expect(parsed.href).toBe("https://api.example.com/cpa");

  // Still rejects other hosts, raw private IPs, HTTP, and redirects.
  await expect(
    assertPublicUrl("https://other.example.com/cpa", {
      allowPrivateHosts: ["api.example.com"],
      lookup: async () => [{ address: "10.73.236.243", family: 4 }],
    }),
  ).rejects.toThrow(/不允许访问本机或私有网络地址/);
  await expect(
    assertPublicUrl("https://10.73.236.243/cpa", {
      allowPrivateHosts: ["10.73.236.243"],
    }),
  ).rejects.toThrow(/不允许访问本机或私有网络地址/);
  await expect(
    assertPublicUrl("http://api.example.com/cpa", {
      allowPrivateHosts: ["api.example.com"],
      lookup: async () => [{ address: "10.73.236.243", family: 4 }],
    }),
  ).rejects.toThrow(/HTTPS/);

  const allowLookup = createPublicLookup({
    allowPrivateHosts: ["api.example.com"],
    lookup: async () => [{ address: "10.73.236.243", family: 4 }],
  });
  const allowed = await new Promise<unknown>((resolve, reject) => {
    allowLookup("API.Example.COM.", { all: true }, (err, addresses) => (err ? reject(err) : resolve(addresses)));
  });
  expect(allowed).toEqual([{ address: "10.73.236.243", family: 4 }]);
  await expect(
    new Promise<unknown>((resolve, reject) => {
      allowLookup("other.example.com", { all: true }, (err, addresses) => (err ? reject(err) : resolve(addresses)));
    }),
  ).rejects.toThrow(/不允许访问本机或私有网络地址/);
});

it("a patient request outlasts the idle limits of undici and is ended by its signal alone", async () => {
  const server = createServer((_request, response) => { setTimeout(() => response.end("done"), 1_600); });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const before = getGlobalDispatcher(), url = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  setGlobalDispatcher(new Agent({ headersTimeout: 300, bodyTimeout: 300 }));
  try {
    await expect(fetch(url)).rejects.toThrow();
    expect(await (await patientFetch(url)).text()).toBe("done");
    await expect(patientFetch(url, { signal: AbortSignal.timeout(100) })).rejects.toThrow(/timeout/);
  } finally {
    setGlobalDispatcher(before);
    server.closeAllConnections();
    server.close();
  }
});
