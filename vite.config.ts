import babel from "@rolldown/plugin-babel";
import tailwindcss from "@tailwindcss/vite";
import react, { reactCompilerPreset } from "@vitejs/plugin-react";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { promisify } from "node:util";
import { brotliCompress, constants as zlib, gzip as gzipCompress } from "node:zlib";
import { defineConfig, type Plugin, type UserConfig } from "vite";

/**
 * Every address the server answers itself, which Vite's dev server sends on to it rather than
 * answering with the web app: `/health`, `/ready`, `/openapi.json`, `/tenants…`,
 * `/account…`, `/auth/…`, `/oauth/register`, `/oauth/token`, `/mcp`, `/features`,
 * `/alert-address-confirmations`, `/.well-known/…`, and
 * `/guide…`, the guide's old addresses, which it sends on to Attune's site, and `/community`,
 * which it sends on to Tidegate's community on GitHub. The consent page,
 * `/oauth/authorize`, is the web app's. The server's own list is what its routes claim, `routes`
 * in `crates/server/src/lib.rs`; keep the two the same. Vite tests it against the address with
 * its query, so each path ends at the end or at a `?`.
 */
const SERVER_PATHS =
  "^/(?:(?:health|ready|openapi\\.json|oauth/(?:register|token)|mcp|community|features|alert-address-confirmations)(?=$|\\?)|(?:tenants|account|guide)(?=$|[/?])|auth/|\\.well-known/)";

/**
 * Vite's dev server, as `pnpm dev` runs it (`.eph`): on PORT, sending the server's addresses to
 * the server at TIDEGATE_SERVER. Browsers reach both through Vite, at one origin, which the
 * server takes as its PUBLIC_ORIGIN, so its cookies, redirects, and OAuth metadata all name
 * Vite's address.
 */
function devServer(): UserConfig {
  const target = process.env["TIDEGATE_SERVER"];
  if (target === undefined || target === "") return {};
  return {
    server: {
      port: Number(process.env["PORT"]),
      strictPort: true,
      // Vite's own WebSocket, for reloading the page, stays Vite's: the server takes none.
      proxy: { [SERVER_PATHS]: { target, changeOrigin: false, ws: false } },
    },
  };
}

const brotli = promisify(brotliCompress);
const gzip = promisify(gzipCompress);

/**
 * Writes `<file>.br` (Brotli at its best) and `<file>.gz` (gzip at its best) beside each file of
 * the build that compresses well and is worth it, over 1 KB, which the server sends in its place
 * where the browser accepts one (`crates/server/src/web.rs`). Compressing once here costs the
 * server nothing per request, at a level too slow to use per request.
 */
function precompress(): Plugin {
  return {
    name: "tidegate:precompress",
    apply: "build",
    async writeBundle({ dir }, bundle) {
      if (dir === undefined) return;
      const files = Object.keys(bundle).filter((name) => /\.(?:js|css|svg|json|html)$/.test(name));
      await Promise.all(
        files.map(async (name) => {
          const path = join(dir, name);
          const raw = await readFile(path);
          if (raw.length <= 1024) return;
          const params = {
            [zlib.BROTLI_PARAM_QUALITY]: zlib.BROTLI_MAX_QUALITY,
            [zlib.BROTLI_PARAM_SIZE_HINT]: raw.length,
          };
          const [br, gz] = await Promise.all([
            brotli(raw, { params }),
            gzip(raw, { level: zlib.Z_BEST_COMPRESSION }),
          ]);
          await Promise.all([writeFile(`${path}.br`, br), writeFile(`${path}.gz`, gz)]);
        }),
      );
    },
  };
}

// The web app: `vite build` builds it into `dist/client`, which the image serves (CLIENT_DIR).
// Nothing about any one deployment is built in.
export default defineConfig({
  plugins: [
    react(),
    babel({ presets: [reactCompilerPreset({ target: "19" })] }),
    tailwindcss(),
    precompress(),
  ],
  // Files served as they are, at the root: Attune's mark, as the tab's and home screen's icon and
  // as the MCP server's (`crates/server/src/mcp/methods.rs`).
  publicDir: "web/public",
  build: {
    outDir: "dist/client",
    emptyOutDir: true,
    sourcemap: false,
    rolldownOptions: {
      output: {
        // Every dependency in one chunk, whose name (by its content) changes only when they do,
        // so a deploy of the app's own code leaves it in browsers' caches. Each page is a chunk
        // of its own too (`web/router.tsx`).
        codeSplitting: { groups: [{ name: "vendor", test: /node_modules/ }] },
      },
    },
  },
  ...devServer(),
});
