export function BrandTitle() {
  return (
    <span className="flex items-center gap-2.5">
      <img src="/brand/favicon.png" alt="" className="size-7 dark:hidden" />
      <img src="/brand/favicon-dark.png" alt="" className="hidden size-7 dark:block" />
      <span className="font-semibold tracking-tight">OpenMausBot</span>
      <span className="rounded-full border border-fd-border px-2 py-0.5 text-[10px] font-semibold uppercase tracking-[0.12em] text-fd-muted-foreground">
        Docs
      </span>
    </span>
  );
}
