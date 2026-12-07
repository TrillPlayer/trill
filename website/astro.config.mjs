import { defineConfig } from "astro/config";

// A static site: `npm run build` writes dist/, which the host publishes.
export default defineConfig({
  outDir: "dist",
  build: { assets: "assets/_" },
});
