import { cpSync, mkdirSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { resolve } from "node:path";

const root = "tests/desktop";
const ui = root + "/ui";
mkdirSync(ui, { recursive: true });
cpSync("dist", ui, { recursive: true });
cpSync(root + "/index.html", ui + "/index.html");
cpSync(root + "/probe.html", ui + "/probe.html");
cpSync("node_modules/@tauri-apps/api", ui + "/api", { recursive: true });
const result = spawnSync(
  "cargo",
  ["run", "--manifest-path", root + "/Cargo.toml"],
  {
    stdio: "inherit",
    env: { ...process.env, CARGO_TARGET_DIR: resolve("target") },
  },
);
process.exitCode = result.status ?? 1;
