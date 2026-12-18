import { resolve } from "node:path";
import { defineConfig } from "vite";

export default defineConfig({
  root: __dirname,
  base: "./",
  clearScreen: false,
  resolve: {
    alias: {
      "@brand": resolve(__dirname, "../assets/brand"),
    },
  },
  server: {
    port: 1420,
    strictPort: true,
    fs: {
      allow: [resolve(__dirname, "..")],
    },
  },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    target: ["es2022", "safari15"],
    rollupOptions: {
      input: {
        dock: resolve(__dirname, "dock.html"),
        overlay: resolve(__dirname, "overlay.html"),
        tray: resolve(__dirname, "tray.html"),
        consent: resolve(__dirname, "consent.html"),
        onboarding: resolve(__dirname, "onboarding.html"),
        permHelper: resolve(__dirname, "perm-helper.html"),
        settings: resolve(__dirname, "settings.html"),
      },
    },
  },
});
