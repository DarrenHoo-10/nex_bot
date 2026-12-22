const WORKSPACE_ENTRY = "/src/personal/workspace-entry.tsx";

interface OutputFile {
  type: string;
  fileName: string;
  facadeModuleId?: string | null;
  imports?: string[];
  viteMetadata?: { importedCss?: Set<string> };
}

/** The workspace module, everything it statically imports, and their stylesheets, in load order. */
export function workspaceFiles(bundle: Record<string, OutputFile>): { scripts: string[]; styles: string[] } {
  const start = Object.values(bundle).find((file) => file.type === "chunk" && file.facadeModuleId?.replaceAll("\\", "/").endsWith(WORKSPACE_ENTRY));
  const scripts = new Set<string>(), styles = new Set<string>();
  const visit = (file?: OutputFile) => {
    if (!file || file.type !== "chunk" || scripts.has(file.fileName)) return;
    scripts.add(file.fileName);
    for (const style of file.viteMetadata?.importedCss ?? []) styles.add(style);
    for (const name of file.imports ?? []) visit(bundle[name]);
  };
  visit(start);
  return { scripts: [...scripts], styles: [...styles] };
}

/**
 * main.tsx starts the login check and then imports the workspace. Without these hints the browser would learn about that
 * module, its shared chunks and its CSS only after main.tsx had arrived and run: one more round trip on every first visit.
 * `crossorigin` must match the links Vite's own loader creates, or the files would be fetched twice.
 */
export function workspacePreloadPlugin() {
  return {
    name: "workspace-preload",
    apply: "build" as const,
    transformIndexHtml: {
      order: "post" as const,
      handler(html: string, context: { bundle?: unknown }) {
        if (!context.bundle) return;
        const { scripts, styles } = workspaceFiles(context.bundle as Record<string, OutputFile>);
        if (!scripts.length) console.warn("workspace-preload: no chunk for " + WORKSPACE_ENTRY);
        const link = (attrs: Record<string, string | boolean>) => ({ tag: "link", attrs, injectTo: "head" as const });
        return [
          ...scripts.filter((file) => !html.includes(file)).map((file) => link({ rel: "modulepreload", crossorigin: true, href: "/" + file })),
          ...styles.filter((file) => !html.includes(file)).map((file) => link({ rel: "preload", as: "style", crossorigin: true, href: "/" + file })),
        ];
      },
    },
  };
}
