"use client";

import { useEffect, useRef, useState } from "react";
import duo from "../assets/home-duo.webp";
import duoSmall from "../assets/home-duo-small.webp";
import commandKey from "../assets/home-command.webp";
import promptKey from "../assets/home-prompt.webp";
import enter from "../assets/home-enter.webp";
import enterLight from "../assets/home-enter-light.webp";
import blue from "../assets/home-blue.webp";
import blueSmall from "../assets/home-blue-small.webp";
import blueEyes from "../assets/home-blue-eyes.webp";
import green from "../assets/home-green.webp";
import greenSmall from "../assets/home-green-small.webp";
import greenEyes from "../assets/home-green-eyes.webp";
import botPortrait from "../assets/home-bot.webp";
import agentPortrait from "../assets/home-agent.webp";

export const COMPANION_KEYS = { enterLight, commandKey, promptKey };

function followPointer(art: HTMLElement) {
  const area = art.closest("section");
  if (!area) return;
  const faces = [...art.querySelectorAll<HTMLElement>(".home-face")];
  let x = 0, y = 0, frame = 0;
  function look() {
    frame = 0;
    const bounds = faces.map(face => face.getBoundingClientRect());
    bounds.forEach(({ left, top, width, height }, i) => {
      const dx = x - left - width / 2, dy = y - top - height / 2;
      const distance = Math.max(1, width, Math.hypot(dx, dy));
      faces[i].style.setProperty("--gaze", `${12 * dx / distance}% ${14 * dy / distance}%`);
    });
  }
  function track(event: PointerEvent) {
    if (event.pointerType === "touch") return;
    x = event.clientX;
    y = event.clientY;
    if (!frame) frame = requestAnimationFrame(look);
  }
  function reset() {
    cancelAnimationFrame(frame);
    frame = 0;
    faces.forEach(face => face.style.removeProperty("--gaze"));
  }
  area.addEventListener("pointermove", track);
  area.addEventListener("pointerleave", reset);
  window.addEventListener("blur", reset);
  return () => {
    reset();
    area.removeEventListener("pointermove", track);
    area.removeEventListener("pointerleave", reset);
    window.removeEventListener("blur", reset);
  };
}

function layersReady(art: HTMLElement) {
  return [...art.querySelectorAll("img")].every(img => img.complete && img.naturalWidth);
}

export function Plush({ agent = false, portrait = false, compact = false }: { agent?: boolean; portrait?: boolean; compact?: boolean }) {
  const size = agent ? "(max-width: 767px) min(39vw, 196px), min(24vw, 360px)"
    : "(max-width: 767px) min(51.4vw, 258px), min(31.6vw, 474px)";
  return <span className="home-plush">
    <img src={agent ? green : blue} srcSet={agent ? `${greenSmall} 380w, ${green} 760w` : `${blueSmall} 500w, ${blue} 1000w`}
      sizes={compact ? "160px" : portrait ? "(max-width: 767px) min(35vw, 212px), min(18vw, 272px)" : size}
      fetchPriority={portrait ? "auto" : "high"} loading={portrait ? "lazy" : "eager"}
      width={agent ? 760 : 1000} height={agent ? 720 : 1000} alt=""/>
    <span className="home-face"><img src={agent ? greenEyes : blueEyes}
      width={agent ? 320 : 420} height={agent ? 192 : 256} alt=""/></span>
  </span>;
}

type Move = "loading" | "land" | "idle" | "jump" | "peek";

function MovingPair({ active, onError }: { active: boolean; onError: () => void }) {
  const pair = useRef<HTMLDivElement>(null);
  const [move, setMove] = useState<Move>("loading");
  const ready = move !== "loading";
  useEffect(() => {
    if (active && ready && pair.current) return followPointer(pair.current);
  }, [active, ready]);
  useEffect(() => {
    if (!active || move !== "idle") return;
    const timer = window.setTimeout(() => setMove(Math.random() < .5 ? "jump" : "peek"), 8500 + Math.random() * 6500);
    return () => window.clearTimeout(timer);
  }, [active, move]);

  return <div className="home-pair" ref={pair} data-move={move} onErrorCapture={onError}
    onLoadCapture={event => {
      if (!ready && layersReady(event.currentTarget)) setMove("land");
    }}>
    <div className="home-enter">
      <img src={enter} width={1200} height={600} alt=""/>
      <img className="home-enter-light" src={enterLight} width={1200} height={600} alt=""/>
    </div>
    <button type="button" className="home-mascot home-green" aria-label="让 NexAgent 探头"
      onClick={() => { if (move === "idle") setMove("peek"); }}
      onAnimationEnd={event => { if (event.target === event.currentTarget) setMove("idle"); }}>
      <Plush agent/>
    </button>
    <button type="button" className="home-mascot home-blue" aria-label="让 NexBot 跳一下"
      onClick={() => { if (move === "idle") setMove("jump"); }}>
      <Plush/>
    </button>
  </div>;
}

function useArtworkMotion() {
  const art = useRef<HTMLDivElement>(null);
  const [preference] = useState(() => globalThis.matchMedia?.("(prefers-reduced-motion: no-preference)"));
  const [motion, setMotion] = useState(preference?.matches ?? false);
  const [active, setActive] = useState(false);
  useEffect(() => {
    const update = () => setMotion(preference?.matches ?? false);
    preference?.addEventListener("change", update);
    return () => preference?.removeEventListener("change", update);
  }, [preference]);
  useEffect(() => {
    if (!motion || !art.current) return;
    let visible = typeof IntersectionObserver !== "function";
    const sync = () => setActive(visible && !document.hidden);
    const observer = visible ? null : new IntersectionObserver(entries => {
      visible = entries[entries.length - 1].isIntersecting;
      sync();
    });
    observer?.observe(art.current);
    document.addEventListener("visibilitychange", sync);
    sync();
    return () => {
      observer?.disconnect();
      document.removeEventListener("visibilitychange", sync);
    };
  }, [motion]);
  return { art, motion, active: motion && active, fallback: () => setMotion(false) };
}

export function ShowcasePortrait({ agent }: { agent: boolean }) {
  const { art, motion, active, fallback } = useArtworkMotion();
  const [ready, setReady] = useState(false);
  useEffect(() => {
    if (active && ready && art.current) return followPointer(art.current);
  }, [active, ready, art]);
  return <div ref={art} className={`home-portrait ${agent ? "home-green" : "home-blue"}`} aria-hidden="true"
    data-paused={!active || undefined} data-loading={motion && !ready || undefined}
    onLoadCapture={event => { if (motion && layersReady(event.currentTarget)) setReady(true); }} onErrorCapture={fallback}>
    {motion ? <Plush agent={agent} portrait/> : <img src={agent ? agentPortrait : botPortrait} width={560} height={448} alt="" loading="lazy"/>}
  </div>;
}

export function DownloadCompanions() {
  const { art, active } = useArtworkMotion();
  return <div className="home-download-pair" ref={art} aria-hidden="true" data-paused={!active || undefined}>
    <span className="home-green"><Plush agent portrait/></span>
    <span className="home-blue"><Plush portrait/></span>
  </div>;
}

export function HomeCompanions() {
  const { art, motion, active, fallback } = useArtworkMotion();
  return <div className="home-art" ref={art} data-paused={!active || undefined}>
    <img className="home-command" src={commandKey} width={326} height={296} alt=""/>
    {motion ? <MovingPair active={active} onError={fallback}/> :
      <img className="home-duo" src={duo} srcSet={`${duoSmall} 800w, ${duo} 1520w`}
        sizes="(max-width: 767px) 80vw, (max-width: 1440px) 48vw, 720px"
        width={1520} height={1484} fetchPriority="high" alt=""/>}
    <img className="home-prompt" src={promptKey} width={410} height={378} alt=""/>
  </div>;
}
