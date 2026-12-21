import { useId } from "react";
import type { LibraryCover } from "../../../shared/memory-library";
import { AgentAvatar } from "./AgentAvatar";
import { libraryCovers } from "../library-covers";

/** Same reader at every scale, from the directory shortcut to a full shelf tile. */
export function FeltLibraryMark({ cover = "nex", size = 23 }: { cover?: LibraryCover; size?: number }) {
  const id = useId();
  const { companion, binding, ribbon } = libraryCovers[cover] ?? libraryCovers.nex;
  return <span className="felt-reader" style={{ width: size, height: size }} aria-hidden="true">
    <AgentAvatar appearance={{ kind: "plush", id: companion }} size={Math.round(size * .78)} showBadge={false}/>
    <svg viewBox="0 0 100 45" fill="none" focusable="false">
      <defs>
        <linearGradient id={id + "-edge"} x2="0%" y2="100%">
          <stop offset="0" stopColor="#fff" stopOpacity=".32"/>
          <stop offset=".58" stopColor="#fff" stopOpacity="0"/>
          <stop offset="1" stopColor="#1a0e04" stopOpacity=".22"/>
        </linearGradient>
        <linearGradient id={id}>
          <stop stopColor="#ece1cf"/><stop offset=".09" stopColor="#fffaf0"/>
          <stop offset=".39" stopColor="#fffdf5"/><stop offset=".5" stopColor="#d8c9b3"/>
          <stop offset=".6" stopColor="#fff8e9"/><stop offset=".89" stopColor="#fffdf6"/>
          <stop offset="1" stopColor="#e5d8c4"/>
        </linearGradient>
      </defs>
      <g fill={binding}><path id={id + "-cloth"} d="M4 13Q4 9 9 9Q31 8 50 15Q69 8 91 9Q96 9 96 13L91 35Q90 39 85 39Q68 37 54 42Q50 44 46 42Q32 37 15 39Q10 39 9 35Z"/></g>
      <use href={`#${id}-cloth`} fill={`url(#${id}-edge)`}/>
      <path fill="#c7b99e" d="M8 9Q31 5 50 12Q69 5 92 9L87 35Q66 33 50 39Q34 33 13 35Z"/>
      <path fill={`url(#${id})`} stroke="#e4d8c6" strokeWidth=".8" d="M10 8Q9 5 13 4Q34 1 50 10Q66 1 87 4Q91 5 90 8L85 31Q84 33 81 33Q65 31 50 37Q35 31 19 33Q16 33 15 31Z"/>
      {size >= 40 && <path d="M20 13Q31 12 42 16M21 19Q30 18 38 21M58 16Q69 12 80 13M59 22Q66 19 73 19" stroke="#d6c8b3" strokeWidth="2" strokeLinecap="round"/>}
      <path d="M70 4L78 3L76 18L72 15L68 19Z" fill={ribbon}/>
    </svg>
  </span>;
}
