import { cpSync, mkdirSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { resolve } from "node:path";

const root = "tests/desktop";
const ui = root + "/ui";
mkdirSync(ui, { recursive: true });
cpSync("dist", ui, { recursive: true });
const benchmark = process.argv.includes("--benchmark");
const stream = process.argv.includes("--texture-stream");
const env = { ...process.env, CARGO_TARGET_DIR: resolve("target") };
const fallback = process.argv.includes("--fallback");
if (fallback) {
  env.WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--disable-features=msWebView2TextureStream";
}
const backend = process.argv.includes("--backend");
const page = fallback ? "fallback" : backend ? "backend" :
  stream ? "texture-stream" : benchmark ? "benchmark" : "index";
cpSync(root + "/" + page + ".html", ui + "/index.html");
cpSync(root + "/probe.html", ui + "/probe.html");
cpSync("node_modules/@tauri-apps/api", ui + "/api", { recursive: true });
const result = spawnSync(
  "cargo",
  ["run", ...(process.argv.includes("--release") ? ["--release"] : []),
    "--manifest-path", root + "/Cargo.toml"],
  {
    stdio: "inherit",
    env,
  },
);
process.exitCode = result.status ?? 1;
