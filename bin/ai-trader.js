#!/usr/bin/env node
// ai-trader: a small wrapper around `docker compose` for the paper-first AI trading desk.
// It never reads, prints or sends your broker or model keys; it only checks that the keys file exists
// and that its two lines are filled in.
"use strict";
const fs = require("fs");
const path = require("path");
const {spawnSync} = require("child_process");

const PKG = path.resolve(__dirname, "..");
const VERSION = require(path.join(PKG, "package.json")).version;
const COPY = ["src", "config", "deploy", "docs", "scripts", "Dockerfile", ".dockerignore", "docker-compose.yml",
  "pyproject.toml", "alpaca-keys.example.txt", ".env.example", "README.md", "SPEC-GAPS.md", "SECURITY.md", "LICENSE"];

const help = `ai-trader ${VERSION}: paper-first AI trading desk (Docker Compose)

Usage: ai-trader <command> [options]

  init [dir]          Copy the desk into dir (default ./ai-trader) and create alpaca-keys.txt
  up                  Build and start every service (docker compose up -d --build)
  down                Stop the services; data in ./data and ./secrets stays
  status              Show containers and the API readiness check
  logs [service]      Follow logs (api, gateway, research-worker, order-service, exits, projector, scheduler)
  harness <args...>   Run a harness command in a one-off container, e.g.
                        ai-trader harness cost-estimate --summary
                        ai-trader harness ingest-alpaca --symbols AAPL,MSFT,NVDA
                        ai-trader harness arm ac_alpaca
  doctor              Check Docker, Compose, the keys file and the secrets folder
  token-path          Print where the owner API token lives (not the token itself)
  version             Print the version

Options:
  --dir <path>        Desk folder for every command except init (default: current folder)
  --alpaca            With up/harness: use config/harness.alpaca.yaml (Alpaca paper) instead of the simulator

Paper trading only. Live trading, IBKR and Robinhood are disabled in this release.`;

function die(msg, code = 1) { console.error("ai-trader: " + msg); process.exit(code); }
function run(cmd, args, opts = {}) {
  const r = spawnSync(cmd, args, {stdio: "inherit", ...opts});
  if (r.error) die(`could not run ${cmd}: ${r.error.message}`);
  return r.status ?? 1;
}
function have(cmd, args) { const r = spawnSync(cmd, args, {stdio: "ignore"}); return !r.error && r.status === 0; }
function compose() {
  if (have("docker", ["compose", "version"])) return ["docker", ["compose"]];
  if (have("docker-compose", ["version"])) return ["docker-compose", []];
  die("Docker Compose was not found. Install Docker Desktop or the docker compose plugin.");
}
function deskDir(argv) {
  const i = argv.indexOf("--dir");
  const d = path.resolve(i >= 0 ? argv[i + 1] || "." : ".");
  if (!fs.existsSync(path.join(d, "docker-compose.yml"))) die(`no docker-compose.yml in ${d}. Run \`ai-trader init\` first or pass --dir.`);
  return d;
}
function strip(argv) {
  const out = [];
  for (let i = 0; i < argv.length; i++) { if (argv[i] === "--dir") { i++; continue; } if (argv[i] === "--alpaca") continue; out.push(argv[i]); }
  return out;
}
function env(argv) {
  const e = {...process.env};
  if (argv.includes("--alpaca")) e.HARNESS_CONFIG = "/app/config/harness.alpaca.yaml";
  return e;
}
function copy(src, dst) {
  const st = fs.statSync(src);
  if (st.isDirectory()) {
    if (path.basename(src) === "__pycache__" || path.basename(src) === "node_modules") return;
    fs.mkdirSync(dst, {recursive: true});
    for (const f of fs.readdirSync(src)) copy(path.join(src, f), path.join(dst, f));
  } else if (!fs.existsSync(dst)) fs.copyFileSync(src, dst);
}
function keysState(dir) {
  const f = path.join(dir, "alpaca-keys.txt");
  if (!fs.existsSync(f)) return "missing";
  const filled = fs.readFileSync(f, "utf8").split(/\r?\n/).filter(l => /^\s*APCA_API_(KEY_ID|SECRET_KEY)\s*=\s*\S+/.test(l)).length;
  return filled >= 2 ? "filled" : "empty";
}

const argv = process.argv.slice(2);
const cmd = argv[0];
const rest = argv.slice(1);

switch (cmd) {
  case undefined: case "help": case "-h": case "--help": console.log(help); break;
  case "version": case "-v": case "--version": console.log(VERSION); break;

  case "init": {
    const dir = path.resolve(rest.find(a => !a.startsWith("-")) || "ai-trader");
    fs.mkdirSync(dir, {recursive: true});
    for (const f of COPY) if (fs.existsSync(path.join(PKG, f))) copy(path.join(PKG, f), path.join(dir, f));
    const keys = path.join(dir, "alpaca-keys.txt");
    if (!fs.existsSync(keys)) { fs.copyFileSync(path.join(dir, "alpaca-keys.example.txt"), keys); fs.chmodSync(keys, 0o600); }
    fs.mkdirSync(path.join(dir, "secrets"), {recursive: true, mode: 0o700});
    console.log(`Desk copied to ${dir}

Next:
  1. Optional: put Alpaca PAPER keys in ${path.join(dir, "alpaca-keys.txt")} (the simulator needs none).
  2. cd ${path.relative(process.cwd(), dir) || "."} && ai-trader up
  3. Open http://localhost:3070 and sign in with the token in secrets/migrate/harness_api_token.`);
    break;
  }

  case "up": {
    const dir = deskDir(rest), [c, pre] = compose();
    if (!fs.existsSync(path.join(dir, "alpaca-keys.txt"))) fs.copyFileSync(path.join(dir, "alpaca-keys.example.txt"), path.join(dir, "alpaca-keys.txt"));
    if (rest.includes("--alpaca") && keysState(dir) !== "filled") die("--alpaca needs both lines of alpaca-keys.txt filled in.");
    process.exit(run(c, [...pre, "up", "-d", "--build", ...strip(rest)], {cwd: dir, env: env(rest)}));
  }
  case "down": { const dir = deskDir(rest), [c, pre] = compose(); process.exit(run(c, [...pre, "down", ...strip(rest)], {cwd: dir})); }
  case "logs": { const dir = deskDir(rest), [c, pre] = compose(); process.exit(run(c, [...pre, "logs", "-f", "--tail", "200", ...strip(rest)], {cwd: dir})); }

  case "status": {
    const dir = deskDir(rest), [c, pre] = compose();
    run(c, [...pre, "ps"], {cwd: dir});
    fetch("http://127.0.0.1:3070/v1/readyz").then(r => r.json()).then(j => {
      console.log(`\nAPI ready: ${j.ok}  live trading: ${j.live_trading_enabled ? "ENABLED" : "off"}  order writer: ${j.order_writer ? j.order_writer.owner : "not started"}`);
    }).catch(() => console.log("\nAPI not answering on http://127.0.0.1:3070 yet."));
    break;
  }

  case "harness": {
    const dir = deskDir(rest), [c, pre] = compose(), args = strip(rest);
    if (!args.length) die("give a harness command, e.g. `ai-trader harness cost-estimate --summary`");
    process.exit(run(c, [...pre, "run", "--rm", "--no-deps", "api", ...args], {cwd: dir, env: env(rest)}));
  }

  case "doctor": {
    const dir = path.resolve((rest.indexOf("--dir") >= 0 && rest[rest.indexOf("--dir") + 1]) || ".");
    const ok = (b, t) => console.log(`${b ? "ok  " : "FIX "} ${t}`);
    ok(have("docker", ["version"]), "docker is installed and the daemon answers");
    ok(have("docker", ["compose", "version"]) || have("docker-compose", ["version"]), "docker compose is available");
    ok(fs.existsSync(path.join(dir, "docker-compose.yml")), `desk files in ${dir}`);
    const k = keysState(dir);
    ok(k !== "missing", `alpaca-keys.txt ${k === "missing" ? "is missing (ai-trader up creates an empty one)" : k === "filled" ? "has both lines filled" : "is empty (fine for the simulator)"}`);
    if (k !== "missing") { const m = fs.statSync(path.join(dir, "alpaca-keys.txt")).mode & 0o077; ok(m === 0, "alpaca-keys.txt is readable only by you"); }
    ok(fs.existsSync(path.join(dir, "secrets", "migrate", "harness_api_token")), "secrets generated (after the first `up`)");
    break;
  }

  case "token-path": {
    const dir = deskDir(rest);
    console.log(path.join(dir, "secrets", "migrate", "harness_api_token"));
    break;
  }

  default: die(`unknown command "${cmd}". Run \`ai-trader help\`.`);
}
