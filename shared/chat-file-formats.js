import catalog from "../apps/apple/Packages/NexClientKit/Sources/NexClientKit/Resources/file-formats.json" with { type: "json" };
const pathPattern = new RegExp(catalog.pathPattern, "u");
const names = new Map(), extensions = new Map();
const prefixes = [];
for (const format of catalog.formats) {
    for (const name of format.names ?? [])
        names.set(name, format);
    for (const extension of format.extensions ?? [])
        extensions.set(extension, format);
    for (const prefix of format.prefixes ?? [])
        prefixes.push([prefix, format]);
}
export function chatFileFormat(path) {
    const name = path.split(/[\\/]/).pop()?.toLowerCase() ?? "";
    const dot = name.lastIndexOf(".");
    return names.get(name) ?? prefixes.find(([prefix]) => name.startsWith(prefix))?.[1]
        ?? (dot >= 0 ? extensions.get(name.slice(dot + 1)) : undefined);
}
export function isChatFilePath(path) {
    return path.length <= 1024 && pathPattern.test(path) && !!chatFileFormat(path);
}
