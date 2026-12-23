// Read-only file access for the NexAgent file viewer and HTML page previews.
// The owner can open any file on the computer (they already hold its terminal),
// but credentials never leave it: secret files and credential folders are refused
// by name, before and after symlinks are resolved.
import { open, realpath } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { AGY_CREDENTIAL_FILES } from "./agy-profile.ts";
export class FileReadError extends Error {
    code;
    constructor(code, message) {
        super(message);
        this.code = code;
    }
}
/** Folders whose contents are credentials or repository internals. */
const SECRET_DIRS = new Set([".git", ".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker", "cli-accounts"]);
const SECRET_NAMES = new Set([".credentials.json", "credentials.json", "oauth_creds.json", "auth.json", ".npmrc", ".yarnrc.yml", ".netrc", "_netrc", ".pypirc", ".git-credentials", ".pgpass", ".htpasswd", ...AGY_CREDENTIAL_FILES]);
const SECRET_EXTENSIONS = /\.(?:key|pem|p12|pfx|keystore|jks|kdbx|ppk|gpg)$/i;
const SSH_PRIVATE_KEY = /^id_(?:rsa|dsa|ecdsa|ed25519)(?:_sk)?$/i;
const ENV_FILE = /^\.env(?:\..+)?$/i;
const ENV_TEMPLATE = /^\.env\.(?:example|sample|template|dist|defaults)$/i;
const WINDOWS_DEVICE = /^(?:con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³]|conin\$|conout\$)(?:\..*)?$/i;
/** Why `target` must not be read, or undefined when it may be. */
export function secretReason(target) {
    const parts = target.split(/[\\/]+/).filter(Boolean);
    const name = parts.at(-1) ?? "";
    if (parts.slice(0, -1).some((part) => SECRET_DIRS.has(part.toLowerCase())))
        return "不能读取凭据或 Git 内部目录里的文件";
    if (SECRET_NAMES.has(name.toLowerCase()) || SECRET_EXTENSIONS.test(name) || SSH_PRIVATE_KEY.test(name)
        || (ENV_FILE.test(name) && !ENV_TEMPLATE.test(name)))
        return "不能读取密钥或凭据文件";
    return undefined;
}
function inside(root, candidate) {
    const relative = path.relative(root, candidate);
    return relative === "" || (!!relative && !relative.startsWith("..") && !path.isAbsolute(relative));
}
/** The absolute file `name` names: absolute as given, `~/…` under the home folder,
 * anything else relative to the session's folder. */
export function resolveFilePath(name, cwd, options = {}) {
    const platform = options.platform ?? process.platform;
    // Reject UNC and device paths before any OS call: on Windows they would authenticate to a network host.
    if (/^[\\/]{2}/.test(name) || Array.from(name).some((char) => char.charCodeAt(0) < 32))
        throw new FileReadError("invalid", "无法读取这个路径");
    let target;
    if (/^~(?:[\\/]|$)/.test(name))
        target = path.join(options.homedir ?? os.homedir(), name.slice(1));
    else if (path.isAbsolute(name))
        target = path.resolve(name);
    else if (cwd)
        target = path.resolve(cwd, name);
    else
        throw new FileReadError("invalid", "会话没有工作目录，无法解析相对路径");
    if (/^[\\/]{2}/.test(target))
        throw new FileReadError("invalid", "无法读取这个路径");
    if (platform === "win32") {
        // A colon after the drive letter is an alternate data stream; device names open hardware.
        if (target.slice(2).includes(":") || target.split(/[\\/]/).some((part) => WINDOWS_DEVICE.test(part)))
            throw new FileReadError("invalid", "无法读取这个路径");
    }
    return target;
}
/** Reads the first `maxBytes` of a regular file, refusing secrets and anything outside `root`. */
export async function readDeviceFile(name, options) {
    const target = resolveFilePath(name, options.cwd, options);
    const before = secretReason(target);
    if (before)
        throw new FileReadError("invalid", before);
    let real;
    try {
        real = await realpath(target);
    }
    catch (error) {
        throw fsFailure(error);
    }
    const after = secretReason(real);
    if (after)
        throw new FileReadError("invalid", after);
    if (options.root) {
        let root;
        try {
            root = await realpath(options.root);
        }
        catch (error) {
            throw fsFailure(error);
        }
        if (!inside(root, real))
            throw new FileReadError("not_found", "文件不存在");
    }
    let handle;
    try {
        handle = await open(real, "r");
    }
    catch (error) {
        throw fsFailure(error);
    }
    try {
        const info = await handle.stat();
        if (info.isDirectory())
            throw new FileReadError("invalid", "这是一个文件夹");
        if (!info.isFile())
            throw new FileReadError("invalid", "不是普通文件，无法读取");
        const length = Math.min(info.size, options.maxBytes);
        const buffer = Buffer.alloc(length);
        let offset = 0;
        while (offset < length) {
            const { bytesRead } = await handle.read(buffer, offset, length - offset, offset);
            if (!bytesRead)
                break;
            offset += bytesRead;
        }
        return { path: real, size: info.size, mtime: Math.max(0, Math.round(info.mtimeMs)), data: buffer.subarray(0, offset).toString("base64"), truncated: info.size > offset };
    }
    finally {
        await handle.close();
    }
}
function fsFailure(error) {
    if (error instanceof FileReadError)
        return error;
    const code = error?.code;
    if (code === "ENOENT" || code === "ENOTDIR")
        return new FileReadError("not_found", "文件不存在");
    if (code === "EACCES" || code === "EPERM")
        return new FileReadError("invalid", "没有权限读取这个文件");
    if (code === "EISDIR")
        return new FileReadError("invalid", "这是一个文件夹");
    if (code === "EBUSY")
        return new FileReadError("busy", "文件正被其他程序占用");
    return new FileReadError("unknown", "读取文件失败");
}
