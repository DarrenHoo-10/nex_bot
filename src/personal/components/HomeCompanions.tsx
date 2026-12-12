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

function followPointer(pair: HTMLElement) {
  const hero = pair.closest<HTMLElement>(".home-hero");
  if (!hero) return;
  const faces = [...pair.querySelectorAll<HTMLElement>(".home-face")];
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
  hero.addEventListener("pointermove", track);
  hero.addEventListener("pointerleave", reset);
  window.addEventListener("blur", reset);
  return () => {
    reset();
    hero.removeEventListener("pointermove", track);
    hero.removeEventListener("pointerleave", reset);
    window.removeEventListener("blur", reset);
  };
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
      if (!ready && [...event.currentTarget.querySelectorAll("img")].every(img => img.complete && img.naturalWidth)) setMove("land");
    }}>
    <div className="home-enter">
      <img src={enter} width={1200} height={600} alt=""/>
      <img className="home-enter-light" src={enterLight} width={1200} height={600} alt=""/>
    </div>
    <button type="button" className="home-mascot home-green" aria-label="让 NexAgent 探头"
      onClick={() => { if (move === "idle") setMove("peek"); }}
      onAnimationEnd={event => { if (event.target === event.currentTarget) setMove("idle"); }}>
      <span className="home-plush">
        <img src={green} srcSet={`${greenSmall} 380w, ${green} 760w`} fetchPriority="high"
          sizes="(max-width: 767px) min(39vw, 196px), min(24vw, 360px)" width={760} height={720} alt=""/>
        <span className="home-face"><img src={greenEyes} width={320} height={192} alt=""/></span>
      </span>
    </button>
    <button type="button" className="home-mascot home-blue" aria-label="让 NexBot 跳一下"
      onClick={() => { if (move === "idle") setMove("jump"); }}>
      <span className="home-plush">
        <img src={blue} srcSet={`${blueSmall} 500w, ${blue} 1000w`} fetchPriority="high"
          sizes="(max-width: 767px) min(51.4vw, 258px), min(31.6vw, 474px)" width={1000} height={1000} alt=""/>
        <span className="home-face"><img src={blueEyes} width={420} height={256} alt=""/></span>
      </span>
    </button>
  </div>;
}

export function HomeCompanions() {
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

  return <div className="home-art" ref={art} data-paused={!motion || !active || undefined}>
    <img className="home-command" src={commandKey} width={326} height={296} alt=""/>
    {motion ? <MovingPair active={active} onError={() => setMotion(false)}/> :
      <img className="home-duo" src={duo} srcSet={`${duoSmall} 800w, ${duo} 1520w`}
        sizes="(max-width: 767px) 80vw, (max-width: 1440px) 48vw, 720px"
        width={1520} height={1484} fetchPriority="high" alt=""/>}
    <img className="home-prompt" src={promptKey} width={410} height={378} alt=""/>
  </div>;
}
