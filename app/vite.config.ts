import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { fileURLToPath, URL } from "node:url";

// Tauri 前端：固定端口与 tauri.conf.json 的 devUrl 对齐
const host = process.env.TAURI_DEV_HOST;

export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: { alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) } },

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
