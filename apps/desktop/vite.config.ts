import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";
import { searchForWorkspaceRoot } from "vite";

export default defineConfig({
  plugins: [react()],
  server: { fs: { allow: [searchForWorkspaceRoot("."), "../../kernels/typescript/dumpString.ts"] } },
  clearScreen: false,
  test: { environment: "jsdom", setupFiles: ["./src/test-setup.ts"] },
});
