import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { execSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath, URL } from "node:url";
import { scalePxFontSizesInCss } from "./src/core/fontScaleCss";

// Tauri 前端：固定端口与 tauri.conf.json 的 devUrl 对齐
const host = process.env.TAURI_DEV_HOST;

function readExpectedApiRevision(): number {
  try {
    const coreLib = readFileSync(new URL("../crates/qioqio-core/src/lib.rs", import.meta.url), "utf8");
    const m = coreLib.match(/pub const DAEMON_API_REVISION:\s*u32\s*=\s*(\d+);/);
    if (m) return Number(m[1]);
  } catch {
    /* ignore */
  }
  return 13;
}

function readAppBuildMeta() {
  let version = "0.1.0";
  try {
    const pkg = JSON.parse(readFileSync(new URL("./package.json", import.meta.url), "utf8")) as {
      version?: string;
    };
    if (pkg.version) version = pkg.version;
  } catch {
    /* ignore */
  }
  let gitSha = "unknown";
  try {
    gitSha = execSync("git rev-parse --short=12 HEAD", {
      cwd: fileURLToPath(new URL("..", import.meta.url)),
      stdio: ["ignore", "pipe", "ignore"],
    })
      .toString("utf8")
      .trim() || "unknown";
  } catch {
    /* ignore */
  }
  const profile = process.env.TAURI_ENV_DEBUG ? "debug" : "release";
  const buildId = `${version}+${gitSha}.${profile}`;
  return { version, gitSha, buildId, expectedApiRevision: readExpectedApiRevision() };
}

function scalePxFontSizePlugin(): Plugin {
  return {
    name: "qioqio:scale-px-font-size",
    enforce: "pre",
    transform(code, id) {
      if (id.includes("/.vite/") || !/\.css(?:\?.*)?$/.test(id)) return;
      const next = scalePxFontSizesInCss(code);
      if (next === code) return;
      return { code: next, map: null };
    },
  };
}

const buildMeta = readAppBuildMeta();

export default defineConfig({
  plugins: [react(), tailwindcss(), scalePxFontSizePlugin()],
  resolve: { alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) } },
  define: {
    __APP_VERSION__: JSON.stringify(buildMeta.version),
    __APP_GIT_SHA__: JSON.stringify(buildMeta.gitSha),
    __APP_BUILD_ID__: JSON.stringify(buildMeta.buildId),
    __EXPECTED_API_REVISION__: JSON.stringify(buildMeta.expectedApiRevision),
  },

  // vite 会自动清屏，开发时想同时看 Rust 输出就关掉
  clearScreen: false,

  server: {
    port: 5173,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 5174,
        }
      : undefined,
    watch: {
      // 监听 src-tauri 配置变化
      ignored: ["**/src-tauri/target/**"],
    },
  },

  // Tauri 支持的环境变量前缀
  envPrefix: ["VITE_", "TAURI_ENV_*"],

  build: {
    // Windows 上提高浏览器基线，其余保持 safari13（含移动端目标）
    target: process.env.TAURI_ENV_PLATFORM == "windows" ? "chrome105" : "safari13",
    minify: !process.env.TAURI_ENV_DEBUG ? "esbuild" : false,
    sourcemap: !!process.env.TAURI_ENV_DEBUG,
  },
});
