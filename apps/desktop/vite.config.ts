import { fileURLToPath, URL } from "node:url";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

const vendorChunks: Record<string, RegExp> = {
  react: /[\\/]node_modules[\\/](react|react-dom|scheduler)[\\/]/,
  phone: /[\\/]node_modules[\\/]libphonenumber-js[\\/]/,
};

/** Fixture-only modules and the production stand-ins that replace them in `vite build` (dev and tests keep the real ones). */
const FIXTURE_MODULE_STUBS = ["fixtureBridge", "fixtureScenarios", "fixturePluginContent", "fixturePluginIcons", "fixtureTranslations", "rcsMediaFixtures"];
const productionFixtureAliases = FIXTURE_MODULE_STUBS.map(name => ({
  find: new RegExp(`^\\.{1,2}/${name}$`),
  replacement: fileURLToPath(new URL(`./src/bridge/fixtureStubs/${name}.stub.ts`, import.meta.url)),
}));

export default defineConfig(({ mode }) => ({
  plugins: [react()],
  clearScreen: false,
  server: { port: 1420, strictPort: true },
  envPrefix: "VITE_",
  resolve: {
    alias: mode === "production" ? productionFixtureAliases : [],
  },
  build: {
    rollupOptions: {
      output: {
        manualChunks(id) {
          return Object.keys(vendorChunks).find((name) => vendorChunks[name].test(id));
        },
      },
    },
  },
}));
