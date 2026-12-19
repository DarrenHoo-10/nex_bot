import {
  ArrowDownToLine, ChevronDown, FolderOpen, FolderSearch, Info,
  MessagesSquare, Network, PanelsTopLeft, UsersRound, X,
} from "lucide-react";
import { QRCodeSVG } from "qrcode.react";
import { useEffect, useLayoutEffect, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { BrandMark } from "./components/BrandMark";
import { privacyPolicyUrl, termsOfServiceUrl } from "./privacy-url";
import { DownloadCompanions, HomeCompanions, ShowcasePortrait } from "./components/HomeCompanions";
import { NexBotWordmark } from "./components/NexBotWordmark";
import assistantDemo from "./assets/home-assistant-demo.svg";
import agentDemo from "./assets/home-agent-demo.svg";

const repo = "https://github.com/DarrenHoo-10/nex_bot";
export const registerUrl = "https://user.nexorai.com.cn/register/nexbot";
const links = { releases: `${repo}/releases` };

interface ClientDownload { name?: string; url: string; size?: number; version: string; publishedAt: string; tag?: string; notarized?: boolean; testFlightUrl?: string; appStoreUrl?: string }
type Platform = "windows" | "mac" | "android" | "ios";
type ClientDownloads = Partial<Record<Platform, ClientDownload>>;

/** Core resolves the shared release manifest; unavailable platforms fall back to the release list. */
function useClientDownloads() {
  const [downloads, setDownloads] = useState<ClientDownloads>();
  useEffect(() => {
    const controller = new AbortController();
    void fetch("/api/client/downloads", { signal: controller.signal })
      .then(response => response.ok ? response.json() as Promise<ClientDownloads> : {})
      .catch(() => ({}))
      .then(value => { if (!controller.signal.aborted) setDownloads(value ?? {}); });
    return () => controller.abort();
  }, []);
  return downloads;
}

const modes = [
  {
    name: "NexBot", title: "你的 AI 个人助理。",
    image: assistantDemo, alt: "行程示例：个人助理整理杭州行程。在出差群里点名出行助手和会议助手讨论，由个人助理汇总出发时间和会前安排。",
    features: [
      { icon: MessagesSquare, title: "一句话理清行程", text: "连接 Gmail，把车票、会议邀请和酒店确认信整理成一份行程。" },
      { icon: UsersRound, title: "把助手拉进同一个群", text: "在群里 @ 助手，或发起「讨论一轮」，指定一位助手汇总建议。" },
      { icon: FolderOpen, title: "出门也能找文件", text: "用手机让助理在电脑上找到最新版方案，提炼出会前要点。" },
    ],
  },
  {
    name: "NexAgent", title: "在手机上继续编程。",
    image: agentDemo, alt: "协作示例：在订单中心新建会话，请 Claude Code 组织协作。Codex 汇总订单，Antigravity 核对退款，主会话收到汇报后交付销售周报。",
    features: [
      { icon: FolderSearch, title: "新建或接手会话", text: "选好电脑和项目，开始新任务，或继续上次没做完的工作。" },
      { icon: Network, title: "让多个 Agent 协作", text: "在对话里提出协作，让一个 Agent 汇总订单，另一个同时核对退款。" },
      { icon: PanelsTopLeft, title: "在主会话里跟进", text: "打开协作面板看各自的进度，完成后直接预览销售周报。" },
    ],
  },
];

export function downloadPlatform({ userAgent, platform, maxTouchPoints }: Pick<Navigator, "userAgent" | "platform" | "maxTouchPoints">): Platform | undefined {
  if (/Android/i.test(userAgent)) return "android";
  // iPadOS can request the desktop site with the same platform string as a Mac.
  if (/iPhone|iPad|iPod/i.test(userAgent) || (maxTouchPoints > 1 && /Mac/i.test(platform || userAgent))) return "ios";
  if (/Windows/i.test(userAgent) || /^Win/i.test(platform)) return "windows";
  if (/Macintosh/i.test(userAgent) || /^Mac/i.test(platform)) return "mac";
}

interface ClientOption {
  id: Platform;
  name: string;
  format: string;
  extension: string;
  note: string;
  install?: string;
}

function clientOptions({ windows, mac }: ClientDownloads): ClientOption[] {
  const portable = windows?.name?.endsWith("-Client-Portable.exe");
  return [
    { id: "windows", name: "Windows", extension: "EXE", format: portable ? "x64 便携版" : "x64 安装版",
      note: "安装包尚无发布者签名", install: portable ? "直接运行 EXE，无需安装。" : "运行安装向导，升级时沿用原安装目录。" },
    { id: "mac", name: "Mac", extension: "DMG", format: "Apple 芯片 · macOS 14+",
      note: mac?.notarized ? "已通过 Apple 公证" : "临时签名，尚未公证", install: "打开 DMG，将 NexBot 拖入「应用程序」。升级时请先退出 NexBot，再替换旧版。" },
    { id: "android", name: "Android", extension: "APK", format: "Android 8.0+", note: "安装包使用测试签名",
      install: "在手机上打开 APK。同签名的旧版可直接覆盖安装。" },
    { id: "ios", name: "iPhone", extension: "IPA", format: "iOS 17 及以上", note: "侧载 IPA 需自行签名" },
  ];
}

function ClientEntry({ option, downloads, featured = false, current = false }: {
  option: ClientOption; downloads?: ClientDownloads; featured?: boolean; current?: boolean;
}) {
  const { id, name, format, extension, note, install } = option;
  const file = downloads?.[id];
  const stores = id === "ios" && !!(file?.testFlightUrl || file?.appStoreUrl);
  const size = featured && !stores && file?.size && file.size > 0 ? ` · ${Math.round(file.size / 1024 ** 2)} MB` : "";
  const versionInRegion = featured && stores && !!file.testFlightUrl;
  const href = file?.url ?? links.releases;
  return <article className="home-client" data-platform={id}>
    <div className="home-client-info">
      <h3>{name}{current && <span>当前设备</span>}</h3>
      {file && !versionInRegion && <span className="home-version">{file.version}{(featured || id === "ios") && " 预览版"}</span>}
      <span className="home-format">{format}{size}</span>
    </div>
    {!downloads && featured && <span role="status" className="home-signature">正在获取下载链接…</span>}
    {stores ? <div className="home-regions">
      {file.testFlightUrl && <a href={file.testFlightUrl} {...external(file.testFlightUrl)}>
        <span>中国大陆区{featured && <small>{file.version} 预览版</small>}</span><b>TestFlight</b>
      </a>}
      {file.appStoreUrl && <a href={file.appStoreUrl} {...external(file.appStoreUrl)}>
        <span>{file.testFlightUrl ? "其他地区" : "非中国大陆区"}{featured && <small>正式版</small>}</span><b>App Store</b>
      </a>}
    </div> : downloads && <>
      {file && <span className="home-signature">{featured && <Info size={16} aria-hidden="true"/>}{note}</span>}
      <a className={featured ? "home-button" : "home-file"} href={href} {...external(href)}>
        <ArrowDownToLine size={featured ? 20 : 17} aria-hidden="true"/>
        {!file ? "前往 GitHub 下载" : featured ? `下载 ${name} 版` : `下载 ${extension}`}
      </a>
      {file && install && <details className="home-install">
        <summary>安装说明<ChevronDown size={16} aria-hidden="true"/></summary>
        <p>{install}</p>
      </details>}
    </>}
  </article>;
}

function ClientPlatforms({ downloads }: { downloads?: ClientDownloads }) {
  const device = downloadPlatform(navigator);
  const options = clientOptions(downloads ?? {});
  const primary = options.find(item => item.id === device) ?? options[0];
  const mobile = device === "ios" || device === "android";
  return <div className="home-platforms" aria-busy={!downloads}>
    <div className="home-primary" data-mobile={mobile || undefined}>
      <ClientEntry option={primary} downloads={downloads} featured current={!!device}/>
      <div className="home-download-art">
        <DownloadCompanions/>
        {!mobile && <div className="home-phone">
          <strong>扫码下载手机端</strong>
          <QRCodeSVG value="https://bot.nexorai.com.cn/#platforms" title="手机端下载二维码" level="M" size={148} marginSize={4}/>
          <span>iPhone · Android</span>
        </div>}
      </div>
    </div>
    <div className="home-others">
      {options.filter(item => item.id !== primary.id).map(item => <ClientEntry key={item.id} option={item} downloads={downloads}/>)}
    </div>
  </div>;
}

export function latestClientRelease({ windows, android, mac, ios }: ClientDownloads) {
  return [windows, android, mac, ios]
    .filter((client) => client !== undefined)
    .sort((a, b) => (Date.parse(b.publishedAt) || 0) - (Date.parse(a.publishedAt) || 0))[0];
}

function releaseDate(published?: string) {
  if (!published || !Number.isFinite(Date.parse(published))) return null;
  return new Date(published).toLocaleDateString("zh-CN", { year: "numeric", month: "long", day: "numeric" });
}

function external(href: string) { return href.startsWith("http") ? { target: "_blank", rel: "noopener noreferrer" } : {}; }

function ModeCopy({ mode }: { mode: typeof modes[number] }) {
  return <>
    <h2>{mode.title}</h2>
    <ul className="home-features">
      {mode.features.map(({ icon: Icon, title, text }) => <li key={title}>
        <Icon size={22} aria-hidden="true"/>
        <div><h3>{title}</h3><p>{text}</p></div>
      </li>)}
    </ul>
  </>;
}

function ProductFeatures() {
  const [mode, setMode] = useState(modes[0]);
  return <section id="features" className="home-showcase" data-mode={mode.name} aria-label="功能">
    <div className="home-width home-stage">
      <div className="home-switch" role="group" aria-label="切换产品介绍">
        {modes.map(item => <button type="button" key={item.name} onClick={() => setMode(item)}
          aria-pressed={mode === item} aria-controls="home-description">
          <span aria-hidden="true"><BrandMark size={25} agent={item.name === "NexAgent"}/></span>{item.name}
        </button>)}
      </div>
      {/* The other modes' copy sits hidden in the same grid cell, so the column keeps the tallest height and the switch does not jump between modes. */}
      <div className="home-description">
        {modes.filter(item => item !== mode).map(item => <div key={item.name} className="home-description-sizer" aria-hidden="true">
          <ModeCopy mode={item}/>
        </div>)}
        <div id="home-description" aria-live="polite" aria-atomic="true"><ModeCopy mode={mode}/></div>
      </div>
      <figure className="home-scene" key={mode.name}>
        <ShowcasePortrait agent={mode.name === "NexAgent"}/>
        <img className="home-screen" src={mode.image} alt={mode.alt} width={640} height={392} loading="lazy"/>
      </figure>
    </div>
  </section>;
}

function focusLoginField(dialog: HTMLDialogElement) {
  // Prefer the email field when visible, otherwise the first text field; never leave focus on the close button.
  const field = dialog.querySelector<HTMLInputElement>('input[name="email"], input:not([type="hidden"])');
  if (field) field.focus({ preventScroll: true });
  else dialog.focus({ preventScroll: true });
}

function showLogin(dialog: HTMLDialogElement) {
  if (!dialog.open) dialog.showModal();
  focusLoginField(dialog);
}

type HomePageProps = { login: ReactNode; signedIn?: false } | { login?: never; signedIn: true };

export function HomePage({ login, signedIn = false }: HomePageProps) {
  const downloads = useClientDownloads();
  const publishedClient = downloads && latestClientRelease(downloads);
  const published = releaseDate(publishedClient?.publishedAt);
  const dialog = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    // The browser may resolve the QR fragment while LoginGate is still showing its splash.
    const hash = location.hash;
    if (hash === "#platforms" || hash === "#features") document.getElementById(hash.slice(1))?.scrollIntoView({ behavior: "instant" });
  }, []);
  useEffect(() => {
    const node = dialog.current;
    if (!node) return;
    const sync = () => {
      if (location.hash === "#login") showLogin(node);
      else if (node.open) node.close();
    };
    // The gate can send a signed-in visitor back here with a session-expired error.
    if (node.querySelector('[role="alert"]')) showLogin(node);
    else sync();
    window.addEventListener("hashchange", sync);
    return () => window.removeEventListener("hashchange", sync);
  }, [signedIn]);
  function toLogin(event: MouseEvent) {
    if (!dialog.current || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    showLogin(dialog.current);
  }
  const webLink = signedIn ? { href: "#workspace" } : { href: "#login", onClick: toLogin, "aria-haspopup": "dialog" as const };
  return <div className="home">
    <a className="home-skip" href="#top">跳到正文</a>
    <header className="home-nav">
      <div className="home-width home-bar">
        <a className="home-logo" href="#top" aria-label="NexBot 首页"><BrandMark size={44}/><NexBotWordmark className="home-wordmark"/></a>
        <div className="home-nav-actions">
          {signedIn ? <a className="home-button" {...webLink}>进入工作台</a> : <>
            <a {...webLink}>登录</a>
            <a className="home-button" href={registerUrl} {...external(registerUrl)}>注册</a>
          </>}
        </div>
      </div>
    </header>
    <main id="top" tabIndex={-1}>
      <section className="home-hero">
        <div className="home-width home-poster">
          <div className="home-copy">
            <h1 lang="en">Vibe Coding <span>Anywhere</span></h1>
            <div className="home-cta">
              <a className="home-button" href="#platforms"><ArrowDownToLine size="1.25em" strokeWidth={2.4} aria-hidden="true"/>下载客户端</a>
              <a className="home-link" {...webLink}>{signedIn ? "进入工作台" : "登录网页版"}</a>
            </div>
          </div>
          <HomeCompanions/>
        </div>
      </section>
      <ProductFeatures/>
      <section id="platforms" className="home-width home-downloads">
        <h2>下载客户端</h2>
        <ClientPlatforms downloads={downloads}/>
        <div className="home-releases">
          {published && <span>预览版更新于 {published}</span>}
          <a href={publishedClient?.tag ? `${links.releases}/tag/${encodeURIComponent(publishedClient.tag)}` : links.releases} {...external(repo)}>发布说明</a>
          <a href={links.releases} {...external(links.releases)}>全部版本与校验文件</a>
        </div>
      </section>
    </main>
    <footer className="home-width home-footer">
      <span><BrandMark size={26}/>NexBot · NexorAI</span>
      <nav aria-label="其他链接"><a href={links.releases} {...external(links.releases)}>版本发布</a><a href={registerUrl} {...external(registerUrl)}>注册</a><a href={privacyPolicyUrl()} target="_blank" rel="noopener noreferrer">隐私政策</a><a href={termsOfServiceUrl()} target="_blank" rel="noopener noreferrer">服务条款</a><a href={repo} {...external(repo)}>GitHub</a></nav>
    </footer>
    {!signedIn && <dialog id="login" className="home-auth" ref={dialog} tabIndex={-1} aria-label="登录 NexBot"
      onClick={event => { if (event.target === event.currentTarget) event.currentTarget.close(); }}
      onClose={() => { if (location.hash === "#login") history.replaceState(history.state, "", "#home"); }}>
      <div className="home-login login-screen">{login}</div>
      <button type="button" className="home-close" aria-label="关闭登录" onClick={() => dialog.current?.close()}><X size={20}/></button>
    </dialog>}
  </div>;
}
