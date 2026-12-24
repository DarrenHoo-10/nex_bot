import { useCallback, useEffect, useRef, useState } from "react";
import { Check, ChevronLeft, Copy, RefreshCw } from "lucide-react";
import {
  EXTERNAL_BOT_PLATFORMS,
  externalBotPlatformMeta,
  isExternalSignalLive,
  type ExternalBotPairingStart,
  type ExternalBotPairingStatus,
  type ExternalBotPlatform,
} from "../../../shared/external-bots";
import { useCopyFeedback } from "../../lib/copy-text";
import { userErrorText } from "../../lib/http-errors";
import { api } from "../api";
import { Button } from "../ui/Button";
import { Dialog } from "../ui/Dialog";
import { EXTERNAL_BOT_AVATARS } from "./external-bot-avatars";

function CopyInstruction({ text }: { text: string }) {
  const { state, copy } = useCopyFeedback(text);
  return <button type="button" className="ext-bot-copy-btn" disabled={!text} onClick={copy}>
    {state === "copied" ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
    <span>{state === "copied" ? "已复制" : state === "failed" ? "复制失败" : "复制"}</span>
  </button>;
}

export function ExternalBotDialog({
  initialPlatform,
  rebindBotId,
  onClose,
  onConnected,
}: {
  initialPlatform?: ExternalBotPlatform;
  rebindBotId?: string;
  onClose(): void;
  onConnected(botId: string): void;
}) {
  const [platform, setPlatform] = useState<ExternalBotPlatform | undefined>(initialPlatform);
  const [pairing, setPairing] = useState<ExternalBotPairingStart | null>(null);
  const [status, setStatus] = useState<ExternalBotPairingStatus | null>(null);
  const [loading, setLoading] = useState(false);
  const [offline, setOffline] = useState(false);
  const requestId = useRef(0);
  const [error, setError] = useState("");

  const startPairing = useCallback(
    async (target: ExternalBotPlatform) => {
      const request = ++requestId.current;
      setLoading(true);
      setError("");
      setPairing(null);
      setStatus(null);
      setOffline(false);
      try {
        const started = await api<ExternalBotPairingStart>("external-bots/pair/start", {
          platform: target,
          ...(rebindBotId ? { botId: rebindBotId } : {}),
        });
        if (request === requestId.current) setPairing(started);
      } catch (cause) {
        if (request !== requestId.current) return;
        setError(userErrorText(cause, "生成配对码失败，请重试"));
        setPairing(null);
      } finally {
        if (request === requestId.current) setLoading(false);
      }
    },
    [rebindBotId],
  );

  useEffect(() => {
    if (!platform) return;
    void startPairing(platform);
    return () => { requestId.current++; };
  }, [platform, startPairing]);

  useEffect(() => {
    if (!pairing) return;
    const request = requestId.current;
    let active = true;
    let slowAt = 0;
    const poll = async () => {
      if (!active || requestId.current !== request) return;
      try {
        const next = await api<ExternalBotPairingStatus>(`external-bots/pair/status?code=${encodeURIComponent(pairing.code)}`);
        if (!active || requestId.current !== request) return;
        setStatus(next);
        setOffline(false);
        if (next.status === "expired") return;
        if (next.status === "paired") {
          const nextMeta = externalBotPlatformMeta(next.platform);
          const waitingDevice = Boolean(nextMeta?.supportsCloudComputer && !next.linkedDeviceId);
          const waitingSignal = Boolean(nextMeta?.supportsSignalHooks && !isExternalSignalLive(next.signalLastSeenAt) && !next.checkinEveryMinutes);
          const waitingCheckin = Boolean(!nextMeta?.supportsCloudComputer && !nextMeta?.supportsSignalHooks && !next.checkinEveryMinutes);
          if (!waitingDevice && !waitingSignal && !waitingCheckin) return;
          slowAt ||= Date.now() + 60_000;
        }
      } catch (cause) {
        if (!active || requestId.current !== request) return;
        // The server forgets old codes; anything else is a dropped connection and worth another try.
        if ((cause as { status?: number }).status === 404) { setStatus({ status: "expired" } as ExternalBotPairingStatus); return; }
        setOffline(true);
      }
      // Still waiting after a minute: keep looking, just less often.
      if (active && requestId.current === request) timer = window.setTimeout(poll, slowAt && Date.now() >= slowAt ? 10_000 : 2500);
    };
    let timer = window.setTimeout(poll, 2500);
    return () => { active = false; window.clearTimeout(timer); };
  }, [pairing]);

  const meta = platform ? externalBotPlatformMeta(platform) : undefined;
  const isPaired = status?.status === "paired" && Boolean(status.botId);
  const isExpired = status?.status === "expired";

  return (
    <Dialog
      open
      variant="sheet"
      onClose={onClose}
      title={meta ? `接入 ${meta.name}` : "外部 Bot"}
      headerStart={
        platform && !rebindBotId ? (
          <Button
            variant="icon"
            size="md"
            aria-label="返回"
            onClick={() => {
              setPlatform(undefined);
              setPairing(null);
              setStatus(null);
              setError("");
            }}
          >
            <ChevronLeft size={18} />
          </Button>
        ) : undefined
      }
      className="create-bot-dialog external-bot-dialog"
      headerClassName="create-bot-header"
      bodyClassName="create-bot-body"
    >
      {!platform ? (
        <div className="ext-bot-grid" role="list" aria-label="选择外部 Bot">
          {EXTERNAL_BOT_PLATFORMS.map((item) => (
            <button
              key={item.id}
              type="button"
              className="ext-bot-card"
              onClick={() => setPlatform(item.id)}
            >
              <span className={`ext-bot-avatar is-${item.id}`} aria-hidden="true">
                <img src={EXTERNAL_BOT_AVATARS[item.id]} alt="" draggable={false} />
              </span>
              <strong className="ext-bot-card-name">{item.name}</strong>
              <span className="ext-bot-card-sub">{item.subtitle}</span>
            </button>
          ))}
        </div>
      ) : (
        <div className="ext-bot-setup">
          <div className="ext-bot-hero">
            <span className={`ext-bot-avatar is-lg is-${platform}`} aria-hidden="true">
              <img src={EXTERNAL_BOT_AVATARS[platform]} alt="" draggable={false} />
            </span>
            <strong className="ext-bot-hero-name">{meta?.name}</strong>
            <span className="ext-bot-vendor-pill">{meta?.vendor}</span>
          </div>

          <div className="ext-bot-card-box">
            <div className="ext-bot-box-head">
              <span>复制发送给 {meta?.name}</span>
              <CopyInstruction key={pairing?.code} text={isExpired ? "" : pairing?.instruction ?? ""} />
            </div>
            {!error && <pre className="ext-bot-code">{loading ? "正在生成配对码…" : pairing?.instruction}</pre>}
          </div>

          {error && (
            <p className="identity-error" role="alert">
              {error}
            </p>
          )}

          <div className="ext-bot-status-row" role="status">
            {isPaired ? (
              <>
                <span className="ext-bot-status-label">
                  <i className="ext-bot-dot is-online" aria-hidden="true" />
                  <span>
                    {offline ? "网络中断，正在重试…" : status?.linkedDeviceId
                      ? "已连接 · 已关联云电脑"
                      : meta?.supportsSignalHooks
                        ? isExternalSignalLive(status?.signalLastSeenAt)
                          ? "已连接 · 实时监听中"
                          : status?.checkinEveryMinutes
                            ? `已连接 · 每 ${status.checkinEveryMinutes} 分钟巡检`
                            : "已配对 · 等待监听就绪…"
                        : meta?.supportsCloudComputer
                          ? "已配对 · 等待关联云电脑…"
                          : status?.checkinEveryMinutes
                            ? `已连接 · 每 ${status.checkinEveryMinutes} 分钟巡检`
                            : "已配对 · 等待巡检就绪…"}
                  </span>
                </span>
                <button
                  type="button"
                  className="ext-bot-primary-pill"
                  onClick={() => status?.botId && onConnected(status.botId)}
                >
                  开始对话
                </button>
              </>
            ) : (
              <>
                <span className="ext-bot-status-label">
                  <i className={`ext-bot-dot ${isExpired ? "is-error" : "is-waiting"}`} aria-hidden="true" />
                  <span>{error ? "未连接" : isExpired ? "配对码已过期" : offline ? "网络中断，正在重试…" : "等待接入…"}</span>
                </span>
                <button
                  type="button"
                  className="ext-bot-refresh-btn"
                  disabled={loading}
                  onClick={() => void startPairing(platform)}
                >
                  <RefreshCw size={13} aria-hidden="true" />
                  <span>换码</span>
                </button>
              </>
            )}
          </div>
        </div>
      )}
    </Dialog>
  );
}
