import { File, FileArchive, FileCode, FileImage, FileJson, FileLock, FileSpreadsheet, FileTerminal, FileText, type LucideIcon } from "lucide-react";

// Matches Desktop ui/file_icons.rs. The inspector's active color-scheme, not the
// system preference, determines the tint. Unknown formats stay neutral.
type Spec = readonly [LucideIcon, string?];
const tint = (light: string, dark: string) => `light-dark(#${light}, #${dark})`;
const rust = tint("B85635", "DF8663");
const script = tint("2F7B5A", "6DC098");
const data = tint("9A6B2F", "D4A56A");
const groups: ReadonlyArray<readonly [string, Spec]> = [
  ["rs", [FileCode, rust]],
  ["ts tsx mts cts", [FileCode, tint("2F6DB2", "6DA6E6")]],
  ["js jsx mjs cjs", [FileCode, tint("A87A18", "DFB452")]],
  ["py pyi ipynb", [FileCode, tint("3572A5", "6CA6D8")]],
  ["go", [FileCode, tint("0B839E", "5BC0D6")]],
  ["c cc cpp cxx h hpp java kt kts swift zig sol rb php lua cs", [FileCode, tint("52658C", "8CA2CC")]],
  ["html htm vue svelte astro", [FileCode, tint("BD563C", "E2846A")]],
  ["css scss sass less", [FileCode, tint("5A63B8", "9199E6")]],
  ["sh bash zsh fish ps1 bat cmd", [FileTerminal, script]],
  ["toml yaml yml ini conf cfg", [FileJson, tint("74589E", "B094D8")]],
  ["json jsonc json5 jsonl xml", [FileJson, data]],
  ["sql csv tsv sqlite db", [FileSpreadsheet, tint("367978", "72B8B7")]],
  ["md mdx rst adoc", [FileText, tint("4A6B8A", "87ABC9")]],
  ["txt log pdf doc docx", [FileText]],
  ["png jpg jpeg gif webp svg bmp ico", [FileImage, tint("965884", "CD8FBC")]],
  ["zip tar gz tgz xz bz2 7z rar", [FileArchive]],
  ["lock", [FileLock]],
];
const extensions = new Map<string, Spec>();
for (const [keys, spec] of groups) for (const key of keys.split(" ")) extensions.set(key, spec);

function specForPath(path: string): Spec {
  const name = path.trim().replace(/:[\d,-]+$/, "").split("/").pop()?.toLowerCase() ?? "";
  if (["cargo.lock", "package-lock.json", "pnpm-lock.yaml", "yarn.lock", "uv.lock", "poetry.lock"].includes(name)) return [FileLock];
  if (name === "cargo.toml") return [FileJson, rust];
  if (["dockerfile", "makefile", "justfile", "procfile"].includes(name)) return [FileTerminal, script];
  if (name.startsWith(".env")) return [FileLock, data];
  const dot = name.lastIndexOf(".");
  return (dot > 0 ? extensions.get(name.slice(dot + 1)) : undefined) ?? [File];
}

export function FileTypeIcon({ path }: { path: string }) {
  const [Icon, color] = specForPath(path);
  return <Icon aria-hidden="true" size={13} strokeWidth={2} style={{ color }}
    className="shrink-0 text-[var(--qio-muted)]" />;
}
