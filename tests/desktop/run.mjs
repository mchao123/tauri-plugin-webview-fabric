import { cpSync, mkdirSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { resolve } from "node:path";

const args = process.argv.slice(2);
const modes = args.filter(arg => arg !== "--release");
if (modes.length > 1 || modes.some(arg => !["--backend", "--fallback", "--many"].includes(arg))) {
  throw Error("Usage: npm run test:desktop -- [--backend | --fallback | --many] [--release]");
}
const page = modes[0]?.slice(2) ?? "index";
const root = "tests/desktop";
const ui = root + "/ui";
mkdirSync(ui, { recursive: true });
cpSync("dist", ui, { recursive: true });
const env = { ...process.env, CARGO_TARGET_DIR: resolve("target") };
if (page === "fallback") {
  env.WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--disable-features=msWebView2TextureStream";
}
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
