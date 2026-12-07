// Pixel companions shared by the NexBot and NexAgent composers.
// React gently to idle, active streaming, turn completion, and clicks.
import { useEffect, useRef, useState } from "react";

export interface PixelCompanionsProps {
  running?: boolean;
  celebrateNonce?: number;
}

export function PixelCompanions({ running = false, celebrateNonce = 0 }: PixelCompanionsProps) {
  const [burstKey, setBurstKey] = useState(0);
  const [celebrating, setCelebrating] = useState(false);

  const previous = useRef(celebrateNonce);
  useEffect(() => {
    if (celebrateNonce && previous.current !== celebrateNonce) setBurstKey((n) => n + 1);
    previous.current = celebrateNonce;
  }, [celebrateNonce]);

  useEffect(() => {
    if (!burstKey) return;
    setCelebrating(true);
    const timer = setTimeout(() => setCelebrating(false), 1500);
    return () => clearTimeout(timer);
  }, [burstKey]);

  const poke = () => setBurstKey((n) => n + 1);

  return (
    <div
      className="na-pets"
      data-running={running ? "1" : "0"}
      data-celebrate={celebrating ? "1" : "0"}
      onMouseDown={(event) => event.preventDefault()}
      aria-hidden="true"
    >
      {/* 1. Mini Lavender Imp */}
      <button type="button" tabIndex={-1} className="na-pet na-pet-1" onClick={poke} title="逗逗桌宠">
        <svg viewBox="0 0 12 10" width="20" height="16" shapeRendering="crispEdges">
          <rect x="2" y="2" width="2" height="2" fill="#7c6cf0" />
          <rect x="7" y="2" width="2" height="2" fill="#7c6cf0" />
          <rect x="1" y="4" width="9" height="4" fill="#8b7cf6" />
          <rect x="2" y="3" width="7" height="1" fill="#a296ff" />
          <rect x="3" y="5" width="1" height="1" fill="#18162b" />
          <rect x="7" y="5" width="1" height="1" fill="#18162b" />
          <rect x="2" y="8" width="2" height="2" fill="#6858dc" />
          <rect x="7" y="8" width="2" height="2" fill="#6858dc" />
        </svg>
      </button>

      {/* 2. Cloud Cat / Axolotl */}
      <button type="button" tabIndex={-1} className="na-pet na-pet-2" onClick={poke} title="逗逗桌宠">
        {celebrating ? <span key={`p2-${burstKey}`} className="na-pet-plus">+</span> : null}
        <svg viewBox="0 0 16 14" width="28" height="24" shapeRendering="crispEdges">
          {/* ears */}
          <rect x="3" y="1" width="2" height="2" fill="#dbe6fb" />
          <rect x="11" y="1" width="2" height="2" fill="#dbe6fb" />
          <rect x="4" y="2" width="1" height="1" fill="#b7c8ee" />
          <rect x="11" y="2" width="1" height="1" fill="#b7c8ee" />
          {/* body */}
          <rect x="2" y="3" width="12" height="8" fill="#eef4ff" />
          <rect x="1" y="5" width="1" height="4" fill="#c9d8f4" />
          <rect x="14" y="5" width="1" height="4" fill="#c9d8f4" />
          {/* shading */}
          <rect x="2" y="10" width="12" height="1" fill="#c9d8f4" />
          {/* eyes */}
          <rect x="5" y="6" width="1" height="2" fill="#1d243b" />
          <rect x="10" y="6" width="1" height="2" fill="#1d243b" />
          {/* feet */}
          <rect x="3" y="11" width="2" height="2" fill="#b7c8ee" />
          <rect x="11" y="11" width="2" height="2" fill="#b7c8ee" />
        </svg>
      </button>

      {/* 3. Terracotta Claude Buddy */}
      <button type="button" tabIndex={-1} className="na-pet na-pet-3" onClick={poke} title="逗逗桌宠">
        {celebrating ? <span key={`p3-${burstKey}`} className="na-pet-plus">+</span> : null}
        <svg viewBox="0 0 16 14" width="28" height="24" shapeRendering="crispEdges">
          <rect x="2" y="2" width="12" height="9" fill="#d97745" />
          <rect x="3" y="2" width="10" height="1" fill="#ea8f5c" />
          <rect x="1" y="5" width="1" height="3" fill="#c66535" />
          <rect x="14" y="5" width="1" height="3" fill="#c66535" />
          {/* eyes */}
          <rect x="5" y="5" width="1" height="2" fill="#1d1410" />
          <rect x="10" y="5" width="1" height="2" fill="#1d1410" />
          {/* legs */}
          <rect x="3" y="11" width="2" height="2" fill="#b85a2c" />
          <rect x="6" y="11" width="1" height="2" fill="#b85a2c" />
          <rect x="9" y="11" width="1" height="2" fill="#b85a2c" />
          <rect x="11" y="11" width="2" height="2" fill="#b85a2c" />
        </svg>
      </button>

      {/* 4. Violet Prism Buddy */}
      <button type="button" tabIndex={-1} className="na-pet na-pet-4" onClick={poke} title="逗逗桌宠">
        {celebrating ? <span key={`p4-${burstKey}`} className="na-pet-plus">+</span> : null}
        <svg viewBox="0 0 16 14" width="28" height="24" shapeRendering="crispEdges">
          {/* horns */}
          <rect x="2" y="1" width="2" height="2" fill="#7c63e6" />
          <rect x="12" y="1" width="2" height="2" fill="#7c63e6" />
          {/* body */}
          <rect x="2" y="3" width="12" height="8" fill="#8b73f5" />
          <rect x="3" y="3" width="10" height="1" fill="#a794ff" />
          <rect x="1" y="6" width="1" height="3" fill="#735cd6" />
          <rect x="14" y="6" width="1" height="3" fill="#735cd6" />
          {/* eyes */}
          <rect x="5" y="6" width="1" height="2" fill="#16112e" />
          <rect x="10" y="6" width="1" height="2" fill="#16112e" />
          {/* mint scarf / cushion */}
          <rect x="4" y="11" width="8" height="2" fill="#2fb585" />
          <rect x="3" y="11" width="1" height="2" fill="#6b52cc" />
          <rect x="12" y="11" width="1" height="2" fill="#6b52cc" />
        </svg>
      </button>
    </div>
  );
}
