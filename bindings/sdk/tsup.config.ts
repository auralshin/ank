import { defineConfig } from "tsup";

export default defineConfig([
  {
    entry: { "index-node": "src/index-node.ts", "index": "src/index.ts" },
    platform: "node",
    target: "node18",
    format: ["esm", "cjs"],
    dts: {
      entry: {
        "index": "src/index.ts",
        "index-node": "src/index-node.ts",
      },
    },
    sourcemap: true,
    clean: true,
    external: ["fs", "path", "url"],
    esbuildOptions(o) {
      o.loader = o.loader || {};
      o.loader[".wasm"] = "file";
    },
  },
  {
    entry: { "index-web": "src/index-web.ts" },
    platform: "browser",
    target: "es2020",
    format: ["esm"],
    dts: {
      entry: {
        "index-web": "src/index-web.ts", // << make this!
      },
    },
    sourcemap: true,
    clean: false,
    esbuildOptions(o) {
      o.loader = o.loader || {};
      o.loader[".wasm"] = "file";
    },
  },
]);
