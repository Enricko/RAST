import { createHash } from "node:crypto";
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { brotliCompress, constants, gzip } from "node:zlib";
import { defineConfig, type Plugin } from "vite";

/**
 * Classic scripts from `public/` keep their name, and the server (and
 * Cloudflare in front of it) caches such files for hours. index.html is never
 * cached, so give each one a content-hash query: a changed script is a new URL.
 */
function versionPublicScripts(names: string[]): Plugin {
  return {
    name: "rast-version-public-scripts",
    transformIndexHtml(html) {
      let out = html;
      for (const name of names) {
        const file = fileURLToPath(new URL(`./public/${name}`, import.meta.url));
        const hash = createHash("sha256").update(readFileSync(file)).digest("hex").slice(0, 12);
        const tag = `src="/${name}"`;
        if (!out.includes(tag)) throw new Error(`index.html does not load /${name}`);
        out = out.replace(tag, `src="/${name}?v=${hash}"`);
      }
      return out;
    },
  };
}

/**
 * Lists the parts that load later (apps' windows) in the page, for
 * `keepParts` in src/core/parts.ts.
 */
function listParts(): Plugin {
  return {
    name: "rast-list-parts",
    transformIndexHtml: {
      order: "post",
      handler(html, { bundle }) {
        const parts = Object.keys(bundle ?? {})
          .map((name) => `/${name}`)
          .filter((path) => /\.(js|css)$/.test(path) && !html.includes(`"${path}"`))
          .sort();
        if (parts.length === 0) return html;
        return [{ tag: "meta", attrs: { name: "rast-parts", content: parts.join(" ") }, injectTo: "head" }];
      },
    },
  };
}

/** Smaller files gain nothing from being compressed. */
const WORTH_COMPRESSING = 1024;

/**
 * Writes `<file>.br` and `<file>.gz` beside every text file of the build. The
 * server hands them to browsers that take them (src/server.rs), so nothing is
 * compressed while it serves and the best level costs nothing there.
 */
function compressAhead(): Plugin {
  const brotli = promisify(brotliCompress);
  const deflate = promisify(gzip);
  return {
    name: "rast-compress-ahead",
    apply: "build",
    async writeBundle({ dir }) {
      if (!dir) return;
      const files = readdirSync(dir, { recursive: true, encoding: "utf8" })
        .filter((name) => /\.(js|css|html|svg|json)$/.test(name))
        .map((name) => join(dir, name));
      await Promise.all(
        files.map(async (file) => {
          const raw = readFileSync(file);
          if (raw.length < WORTH_COMPRESSING) return;
          const [br, gz] = await Promise.all([
            brotli(raw, { params: { [constants.BROTLI_PARAM_QUALITY]: 11, [constants.BROTLI_PARAM_SIZE_HINT]: raw.length } }),
            deflate(raw, { level: 9 }),
          ]);
          if (br.length < raw.length) writeFileSync(`${file}.br`, br);
          if (gz.length < raw.length) writeFileSync(`${file}.gz`, gz);
        }),
      );
    },
  };
}

// The built assets are embedded into the Rust binary and served from `/`.
// During development, `pnpm dev` proxies API calls to a locally running
// `cargo run -- serve` instance on port 8720.
export default defineConfig({
  base: "/",
  plugins: [versionPublicScripts(["boot-splash.js"]), listParts(), compressAhead()],
  // Keep `/*! … */` license notices of bundled libraries (xterm.js) in the
  // minified output.
  esbuild: {
    legalComments: "inline",
  },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    assetsDir: "assets",
    target: "es2022",
    sourcemap: false,
    chunkSizeWarningLimit: 600,
  },
  server: {
    host: "127.0.0.1",
    port: 5273,
    proxy: {
      "/api": {
        target: "http://127.0.0.1:8720",
        changeOrigin: false,
      },
      "/healthz": {
        target: "http://127.0.0.1:8720",
        changeOrigin: false,
      },
    },
  },
});
