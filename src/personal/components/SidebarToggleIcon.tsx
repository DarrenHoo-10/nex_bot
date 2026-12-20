/** Option A sidebar expand/collapse icon: three uneven horizontal bars + directional chevron (`> ≡` / `< ≡`). */
export function SidebarToggleIcon({ direction, size = 18 }: { direction: "expand" | "collapse"; size?: number }) {
  const isExpand = direction === "expand";
  return (
    <svg
      className="rail-toggle-icon"
      data-dir={direction}
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.85}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M9.5 6.5h11" />
      <path d="M11.5 12h9" />
      <path d="M9.5 17.5h11" />
      <path className="rail-toggle-arrow" d={isExpand ? "M3.5 8.5 7 12l-3.5 3.5" : "M7 8.5 3.5 12 7 15.5"} />
    </svg>
  );
}
