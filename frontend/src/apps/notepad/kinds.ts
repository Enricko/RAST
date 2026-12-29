// Which files Notepad opens. File Station and the desktop ask before Notepad's
// own code is loaded, so this stands apart from it.

/** Extensions Notepad opens from File Station (besides what reads as text). */
export const NOTEPAD_OPENS = [
  "text",
  // Files of no kind File Station knows that may be text (see maybeText).
  "other-text",
  ".mts", ".cts", ".jsonc", ".json5", ".xhtml", ".vue", ".svelte", ".astro",
  ".scss", ".sass", ".less", ".pyi", ".php", ".kt", ".kts", ".cs", ".scala",
  ".sbt", ".dart", ".swift", ".lua", ".rb", ".rake", ".gemspec", ".r", ".rmd",
  ".pl", ".pm", ".diff", ".patch", ".cmake", ".proto", ".hs", ".erl", ".jl",
  ".groovy", ".gradle", ".clj", ".cljs", ".edn", ".lisp", ".el", ".ml", ".mli",
  ".fsx", ".glsl", ".wgsl", ".hlsl", ".vert", ".frag", ".ps1", ".svg", ".ksh",
  ".fish", ".dockerfile", ".properties", ".cc", ".cxx", ".hh", ".hxx", ".ino",
  ".mm", ".cu", ".log", ".out", ".err", ".lock", ".service", ".socket",
  ".timer", ".mount", ".target", ".rules", ".list", ".sources", ".desktop",
  ".gitignore", ".gitattributes", ".editorconfig", ".htaccess", ".npmrc",
  ".nvmrc", ".prettierrc", ".eslintrc", ".babelrc", ".bashrc", ".profile",
  ".zshrc", ".vimrc", ".tf", ".tfvars", ".hcl", ".nix", ".bat", ".cmd",
  ".vb", ".asm", ".s", ".tex", ".bib", ".adoc", ".rst", ".org", ".srt", ".vtt",
  ".pem", ".crt", ".csr", ".pub", ".gpg", ".asc",
];

/**
 * Extensions that are not text, so Notepad is not offered for them
 * (File Station previews images and PDFs itself).
 */
const NOT_TEXT = new Set([
  "zip", "gz", "tgz", "tar", "bz2", "xz", "zst", "7z", "rar", "lz", "lzma", "iso", "img", "dmg",
  "exe", "dll", "so", "dylib", "bin", "o", "a", "class", "jar", "war", "apk", "aab", "ipa", "deb", "rpm", "msi", "appimage",
  "pdf", "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tif", "tiff", "heic", "avif", "psd", "ai", "sketch", "fig", "xcf",
  "mp3", "wav", "flac", "ogg", "oga", "m4a", "aac", "opus", "wma", "mid", "midi",
  "mp4", "mkv", "mov", "avi", "webm", "wmv", "flv", "m4v", "3gp", "mpg", "mpeg",
  "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf", "pages", "numbers", "key", "epub", "mobi",
  "ttf", "otf", "woff", "woff2", "eot",
  "sqlite", "sqlite3", "db", "mdb", "accdb", "frm", "ibd", "myd", "myi",
  "wasm", "pyc", "pyo", "mo", "blend", "glb", "fbx", "stl", "dat", "pak", "swp",
]);

/**
 * Whether Notepad may be offered for a file that File Station has no other
 * answer for: no extension (hosts, Dockerfile, LICENSE) or one that is not
 * known as something else. Notepad tells a file that is not text when it
 * opens it.
 */
export function maybeText(name: string, mime: string): boolean {
  const lower = (mime || "").toLowerCase();
  if (/^(image|audio|video|font)\//.test(lower)) return false;
  if (lower === "application/pdf" || lower.includes("zip") || lower.includes("compressed")) return false;
  const dot = name.lastIndexOf(".");
  if (dot <= 0 || dot === name.length - 1) return true;
  return !NOT_TEXT.has(name.slice(dot + 1).toLowerCase());
}

/** As many as one look takes in. */
const RECENT_SHOWN = 12;

/** Of the files opened last, those that Notepad opens. */
export function recentTexts<T extends { name: string; mime: string; kind: string }>(files: readonly T[]): T[] {
  return files.filter((file) => file.kind !== "dir" && maybeText(file.name, file.mime)).slice(0, RECENT_SHOWN);
}
