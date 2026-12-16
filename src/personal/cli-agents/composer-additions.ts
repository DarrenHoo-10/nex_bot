import {CLI_ENGINES, CLI_PERMISSION_MODES, MAX_SEND_TEXT, cliPermissionModes, type CliEngine, type CliPermissionMode, type CliSessionKey} from "../../../shared/cli-agents";
import {cliImageId, cliImageReference, isVideoFileName} from "../../../shared/cli-images";
import {parseMessageMedia} from "../message-media";
import {uploadAttachment} from "./api";
import {localCacheScope, queueLocalCache} from "../local-content-cache";
import type {PastedTextCard} from "../paste-cards";

export interface PickedFile {id:string; file:File}
export interface RestoredAttachment {
  id: string;
  kind: "image" | "video" | "file";
  name: string;
  reference: string;
  previewUrl?: string;
}
export interface ComposerExtras {files:PickedFile[];restored:RestoredAttachment[];pastes:PastedTextCard[];goal:string|null;skill?:string}
const extras=new Map<string,ComposerExtras>();
const deliveredFiles=new WeakMap<File,{key:string;reference:string}>();
const localImageURLs = new WeakMap<File, Promise<string>>();
export const isPickedVideo = (file: File) => file.type.startsWith("video/") || isVideoFileName(file.name);
export const isPickedImage = (file: File) => !isPickedVideo(file) && (file.type.startsWith("image/") || /\.(?:png|jpe?g|webp)$/i.test(file.name));
export const isPickedMedia = (file: File) => isPickedImage(file) || isPickedVideo(file);
export interface AttachmentPreview {
  text: string;
  images: readonly File[];
}

export function attachmentPreview(text: string, files: readonly File[]): AttachmentPreview {
  const labels = files.filter(file => !isPickedImage(file)).map(file => (isPickedVideo(file) ? "视频：" : "附件：") + file.name);
  return { text: [text.trim(), ...labels].filter(Boolean).join("\n"), images: files.filter(isPickedImage) };
}

/** The composer and its outgoing bubble can reuse the same local image. */
export function localImageURL(file: File): Promise<string> {
  const cached = localImageURLs.get(file);
  if (cached) return cached;
  const url = new Promise<string>((resolve) => {
    const reader = new FileReader();
    reader.onload = () => resolve(typeof reader.result === "string" ? reader.result : "");
    reader.onerror = () => resolve("");
    reader.readAsDataURL(file);
  });
  localImageURLs.set(file, url);
  return url;
}
const goalKey=(key:string)=>"nexagent.goal."+key;
export function getExtras(key:string):ComposerExtras {
  const saved=extras.get(key);
  if(saved)return saved;
  let goal=null;
  try{goal=sessionStorage.getItem(goalKey(key))}catch{/* optional storage */}
  return {files:[],restored:[],pastes:[],goal};
}
export function saveExtras(key:string,value:{files:PickedFile[];restored?:RestoredAttachment[];pastes?:PastedTextCard[];goal:string|null;skill?:string}){
  const normalized: ComposerExtras = { ...value, restored: value.restored ?? [], pastes: value.pastes ?? [] };
  if(!normalized.files.length && !normalized.restored.length && !normalized.pastes.length && !normalized.skill && normalized.goal===null)extras.delete(key);else extras.set(key,normalized);
  try{if(normalized.goal===null)sessionStorage.removeItem(goalKey(key));else sessionStorage.setItem(goalKey(key),normalized.goal)}catch{/* memory still works */}
}
/** The model and effort chosen for a session, kept in this browser. */
const launchKey=(key:string)=>"nexagent.launch."+key;
export function getLaunch(key:string):{model:string;effort:string}{
  try{const value=JSON.parse(localStorage.getItem(launchKey(key))||"{}") as {model?:unknown;effort?:unknown};
    return {model:typeof value.model==="string"?value.model:"",effort:typeof value.effort==="string"?value.effort:""};
  }catch{return {model:"",effort:""}}
}
export function saveLaunch(key:string,value:{model:string;effort:string}){
  try{if(!value.model&&!value.effort)localStorage.removeItem(launchKey(key));else localStorage.setItem(launchKey(key),JSON.stringify(value))}catch{/* lasts for the page */}
}
/** The model and effort the session's CLI already runs with, as far as this browser knows: it was started with them
 * or was told them (/model, /effort). A send types only what differs, so reopening the page repeats nothing. */
const appliedKey=(key:string)=>"nexagent.applied."+key;
export function getApplied(key:string):{model:string;effort:string}|null{
  try{const raw=localStorage.getItem(appliedKey(key));if(raw===null)return null;
    const value=JSON.parse(raw) as {model?:unknown;effort?:unknown};
    return {model:typeof value.model==="string"?value.model:"",effort:typeof value.effort==="string"?value.effort:""};
  }catch{return null}
}
export function saveApplied(key:string,value:{model:string;effort:string}){
  try{localStorage.setItem(appliedKey(key),JSON.stringify({model:value.model,effort:value.effort}))}catch{/* lasts for the page */}
}
/** The permission mode chosen for a session in this browser, and whether its CLI still has to take it: a CLI running in
 * a terminal takes it the next time it starts, an idle Antigravity session at the next message. */
export interface PermissionChoice {mode:CliPermissionMode;pending:boolean}
const permissionKey=(key:string)=>"nexagent.permission."+key;
export function getPermission(key:string):PermissionChoice|null{
  try{const value=JSON.parse(localStorage.getItem(permissionKey(key))||"null") as {mode?:unknown;pending?:unknown}|null;
    const mode=CLI_PERMISSION_MODES.find(entry=>entry===value?.mode);
    return mode?{mode,pending:value?.pending===true}:null;
  }catch{return null}
}
export function savePermission(key:string,value:PermissionChoice|null){
  try{if(value)localStorage.setItem(permissionKey(key),JSON.stringify(value));else localStorage.removeItem(permissionKey(key))}catch{/* lasts for the page */}
}
const newSessionPermissionsKey="nexagent.new-session.permissions";
export function getNewSessionPermissions():Partial<Record<CliEngine,CliPermissionMode>>{
  try{
    const raw=JSON.parse(localStorage.getItem(newSessionPermissionsKey)||"{}") as Record<string,unknown>;
    if(!raw||typeof raw!=="object")return {};
    const out:Partial<Record<CliEngine,CliPermissionMode>>={};
    for(const engine of CLI_ENGINES){
      // Antigravity starts each new session form with full access, including after an old default was saved.
      if(engine==="agy")continue;
      const mode=CLI_PERMISSION_MODES.find(entry=>entry===raw[engine]);
      if(mode&&cliPermissionModes(engine).includes(mode))out[engine]=mode;
    }
    return out;
  }catch{return {}}
}
export function saveNewSessionPermission(engine:CliEngine,mode:CliPermissionMode){
  if(engine==="agy")return;
  try{
    const next={...getNewSessionPermissions(),[engine]:mode};
    localStorage.setItem(newSessionPermissionsKey,JSON.stringify(next));
  }catch{/* lasts for the page */}
}
export function transferGoal(from:string,to:string){
  const goal=getExtras(from).goal;
  if(goal!==null && from!==to)saveExtras(to,{...getExtras(to),goal});
  if(from!==to && !getLaunch(to).model && !getLaunch(to).effort)saveLaunch(to,getLaunch(from));
  const permission=getPermission(from);
  if(from!==to && permission && !getPermission(to))savePermission(to,permission);
}
/** What a message says about an attached file. `upload` is true for the review fixture's endpoint, a
 * function that puts the file on the session's computer, or false where only small text files go inline. */
export async function fileReference(entry:PickedFile,key:CliSessionKey,upload:boolean|((file:File)=>Promise<{path:string}>)):Promise<string>{
  const {file}=entry;
  const cached=deliveredFiles.get(file);
  if(cached?.key===key)return cached.reference;
  if(typeof upload==="function" || (upload===false && isPickedMedia(file))){
    const scope = localCacheScope();
    const {path}=await (typeof upload==="function" ? upload(file) : uploadAttachment(key,file));
    const image = cliImageId(path);
    if (image && isPickedImage(file) && file.size < 2 * 1024 * 1024) queueLocalCache(scope, "image:" + path, file);
    const reference=image ? cliImageReference(file.name,path) : "附件："+file.name+"\n"+path;
    deliveredFiles.set(file,{key,reference});return reference;
  }
  if(!upload){
    if(file.size<=MAX_SEND_TEXT){
      try{const text=new TextDecoder("utf-8",{fatal:true}).decode(await file.arrayBuffer());
        // the class deliberately rejects control characters: that is the binary check
        // oxlint-disable-next-line no-control-regex
        if(!/[\x00-\x08\x0e-\x1f]/.test(text))return "文件："+file.name+"\n"+text;
      }catch{/* binary file */}
    }
    throw Error("目前只能附加小型文本文件");
  }
  const params=new URLSearchParams({key,name:file.name,id:entry.id});
  const response=await fetch("/__review/file?"+params,{method:"POST",body:file});
  const result=await response.json();
  if(!response.ok || typeof result.path!=="string")throw Error(result.error||"附件未能送达");
  const reference="附件："+file.name+"\n"+result.path;
  deliveredFiles.set(file,{key,reference});return reference;
}

export async function attachmentReferences(files: readonly PickedFile[], key: CliSessionKey, upload: Parameters<typeof fileReference>[2]): Promise<string[]> {
  // The at-most-five Core media files are independent. Device file operations still run in order.
  if (files.length > 1 && files.length <= 5 && files.every(entry => isPickedMedia(entry.file))) {
    const results = await Promise.allSettled(files.map(entry => fileReference(entry, key, upload)));
    return results.map(result => { if (result.status === "rejected") throw result.reason; return result.value; });
  }
  const references: string[] = [];
  for (const file of files) references.push(await fileReference(file, key, upload));
  return references;
}

const FILE_ATTACHMENT_BLOCK = /(?:^|\n)附件：([^\n]+)\n([^\n]+)(?=\n|$)/g;

/** Extract media links and file attachment references from a recorded user message
 * so edit-and-resend restores clean text plus attachment chips even after a page reload
 * or when editing a message sent from another device. */
export function extractRestoredAttachments(rawText: string): { body: string; attachments: RestoredAttachment[] } {
  const media = parseMessageMedia(rawText, true);
  const attachments: RestoredAttachment[] = media.images.map((item, index) => ({
    id: `restored-media-${index}-${item.id}`,
    kind: item.kind === "video" ? "video" : "image",
    name: item.name,
    reference: cliImageId(item.id) ? cliImageReference(item.name, item.id) : `![${item.name}](${item.url || item.previewUrl})`,
    previewUrl: item.previewUrl,
  }));
  let fileIndex = 0;
  const remaining = media.text.replace(FILE_ATTACHMENT_BLOCK, (_match, rawName: string, rawPath: string) => {
    const name = rawName.trim();
    const filePath = rawPath.trim();
    if (!name || !filePath) return _match;
    attachments.push({
      id: `restored-file-${fileIndex++}-${name}`,
      kind: "file",
      name,
      reference: `附件：${name}\n${filePath}`,
    });
    return "";
  });
  const body = remaining.replace(/^(?:[ \t]*\n)+/, "").replace(/(?:\n[ \t]*)+$/, "").replace(/\n{3,}/g, "\n\n");
  return { body: body.trim() ? body : "", attachments };
}

/** Files of messages sent from this page, so edit-and-resend puts them back in the box. */
const sentFiles: { key: string; body: string; files: PickedFile[]; restored: RestoredAttachment[] }[] = [];
const plain = (text: string) => text.replace(/\s+/g, " ").trim();
export function rememberSent(key: string, body: string, files: PickedFile[], restored: RestoredAttachment[] = []) {
  if (!files.length && !restored.length) return;
  sentFiles.push({ key, body, files, restored });
  if (sentFiles.length > 40) sentFiles.shift();
}
/** The typed words and files of a message this page sent, found by its recorded text. */
export function recallSent(key: string, text: string): { body: string; files: PickedFile[]; restored: RestoredAttachment[] } | null {
  const recorded = plain(text);
  for (let i = sentFiles.length - 1; i >= 0; i--) {
    const entry = sentFiles[i];
    if (entry.key !== key) continue;
    const filesMatch = entry.files.every((picked) => {
      const ref = deliveredFiles.get(picked.file)?.reference;
      return recorded.includes(picked.file.name) || (ref ? recorded.includes(plain(ref)) : false);
    });
    const restoredMatch = entry.restored.every((att) => recorded.includes(att.name) || recorded.includes(plain(att.reference)));
    if (!filesMatch || !restoredMatch) continue;
    if (!entry.body || recorded.startsWith(plain(entry.body))) {
      return { body: entry.body, files: entry.files, restored: entry.restored };
    }
  }
  return null;
}
