import type { LibraryCover } from "../../shared/memory-library";
import me from "../../apps/apple/Shared/BookCovers/nxb-library-me.jpg";
import nex from "../../apps/apple/Shared/BookCovers/nxb-library-nex.jpg";
import invest from "../../apps/apple/Shared/BookCovers/nxb-library-invest.jpg";
import work from "../../apps/apple/Shared/BookCovers/nxb-library-work.jpg";
import tech from "../../apps/apple/Shared/BookCovers/nxb-library-tech.jpg";
import travel from "../../apps/apple/Shared/BookCovers/nxb-library-travel.jpg";
import read from "../../apps/apple/Shared/BookCovers/nxb-library-read.jpg";
import notes from "../../apps/apple/Shared/BookCovers/nxb-library-notes.jpg";

export const libraryCovers: Record<LibraryCover, string> = { me, nex, invest, work, tech, travel, read, notes };
