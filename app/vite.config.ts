import { defineConfig } from "vite";
import { resolve } from "path";

export default defineConfig({
  clearScreen: false,
  server: { port: 1420, strictPort: true },
  build: {
    target: "chrome110",
    rollupOptions: {
      input: { panel: resolve(__dirname, "panel.html"), settings: resolve(__dirname, "settings.html") },
    },
  },
});
