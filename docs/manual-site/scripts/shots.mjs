#!/usr/bin/env node
// Renders every manual screenshot in each layout, headless, from the procedural demo library.
//   node scripts/shots.mjs [--cli path/to/app-cli] [--jobs N] [--out dir] [--reverse] [shot-name ...]
// Output: src/assets/shots/<layout>/<shot>.jpg (1280 px wide, compressed), or under --out.
// Every picture, in every layout, is taken by its own run of the app with its own empty home folder, so none
// depends on another. The runs share only the demo photos, which take most of a start to generate: they
// are kept in a folder that is deleted at the end. --reverse takes the pictures in the opposite order (to check that).
import { readFileSync, writeFileSync, mkdirSync, mkdtempSync, rmSync, readdirSync } from 'node:fs';
import { execFile, execFileSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { join, resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const site = resolve(here, '..');
const repo = resolve(site, '../..');
const args = process.argv.slice(2);
let cli = process.env.MANUAL_CLI;
let jobs = 4;
let outRoot = join(site, 'src/assets/shots');
let reverse = false;
const only = [];
for (let i = 0; i < args.length; i++) {
  if (args[i] === '--cli') cli = args[++i];
  else if (args[i] === '--jobs') jobs = Number(args[++i]);
  else if (args[i] === '--out') outRoot = resolve(args[++i] ?? '');
  else if (args[i] === '--reverse') reverse = true;
  else if (args[i].startsWith('-')) throw new Error(`unknown option ${args[i]}`);
  else only.push(args[i]);
}
if (!cli) throw new Error('pass --cli <path to the app-cli binary> or set MANUAL_CLI');
if (!Number.isInteger(jobs) || jobs < 1) throw new Error('--jobs takes a whole number, 1 or more');
cli = cli.includes('/') ? resolve(cli) : cli;

const spec = JSON.parse(readFileSync(join(here, 'shots.json'), 'utf8'));
// Layout config is scripts/shots.json; the shots themselves live one array per area in scripts/shots.d/*.json.
const dir = join(here, 'shots.d');
const all = readdirSync(dir).filter((f) => f.endsWith('.json')).sort().flatMap((f) => JSON.parse(readFileSync(join(dir, f), 'utf8')));
const names = new Set();
for (const s of all) { if (names.has(s.name)) throw new Error(`duplicate shot name: ${s.name}`); names.add(s.name); }
for (const name of only) { if (!names.has(name)) throw new Error(`no such shot: ${name}`); }
const shots = all.filter((s) => only.length === 0 || only.includes(s.name));
const work = mkdtempSync(join(tmpdir(), 'manual-shots-'));
// How long to wait for the app to finish one step. A quick computer moves on as soon as it's done; a build server
// can take minutes to draw its first demo photos.
const settleMs = 600_000;
const settle = { method: 'ui.settle', params: { timeoutMs: settleMs } };
// The longest one picture's app run may take.
const runMs = 900_000;

const todo = [];
for (const [layout, cfg] of Object.entries(spec.layouts)) {
  for (const s of shots) {
    if (!s.layouts || s.layouts.includes(layout)) todo.push({ layout, cfg, shot: s });
  }
}
if (reverse) todo.reverse();

// Ctrl-C ends the script without its `finally`: stop the app runs and delete the folder here too.
const running = new Set();
for (const [signal, code] of [['SIGINT', 130], ['SIGTERM', 143]]) {
  process.on(signal, () => {
    for (const child of running) child.kill('SIGKILL');
    rmSync(work, { recursive: true, force: true, maxRetries: 5 });
    process.exit(code);
  });
}

let failure;
let done = 0;
try {
  const worker = async () => {
    while (!failure && todo.length) {
      const job = todo.shift();
      try {
        await take(job);
        done++;
      } catch (e) {
        // Said at once: the runs still going can take long enough for a build server to stop the script first.
        if (!failure) console.error(`failed: ${failure = `${job.shot.name} (${job.layout}): ${e.message}`}`);
      }
    }
  };
  await Promise.all(Array.from({ length: jobs }, worker));
} finally {
  rmSync(work, { recursive: true, force: true });
}
if (failure) process.exit(1);
console.log(`${done} pictures written to ${outRoot}`);
if (only.length === 0) listUnused();

// One picture in one layout, in an app run of its own.
async function take({ layout, cfg, shot }) {
  const vars = cfg.vars ?? {};
  const sub = (v) => typeof v === 'string' ? (vars[v] ?? v) : Array.isArray(v) ? v.map(sub)
    : v && typeof v === 'object' ? Object.fromEntries(Object.entries(v).map(([k, x]) => [k, sub(x)])) : v;
  // A step with `only: [layout, …]` runs in those layouts alone.
  const steps = stepsOf(shot).filter((st) => !st.only || st.only.includes(layout)).map(({ only, ...st }) => sub(st));
  const dir = join(work, `${layout}-${shot.name}`);
  mkdirSync(dir, { recursive: true });
  const png = join(dir, 'shot.png');
  // The screen is redrawn after every step, so the next one finds what the last one opened.
  const lines = [...cfg.steps, ...steps].flatMap((step) => [step, settle]);
  // Then twenty seconds of frames: messages that pop up and go again are gone, however fast this computer is.
  lines.push({ method: 'ui.settle', params: { frames: 1200, timeoutMs: settleMs } });
  lines.push({ method: 'ui.screenshot', params: { path: png } });
  const script = join(dir, 'script.jsonl');
  writeFileSync(script, lines.map((l) => JSON.stringify(l)).join('\n') + '\n');
  // --example-machine: made-up addresses, memory, graphics card and folders, never this computer's.
  const argv = ['snapshot', '--demo', '--example-machine', '--script', script, '--size', cfg.size];
  const env = { ...process.env, ...isolatedEnv(dir) };
  const { error, stdout, stderr } = await new Promise((done) => {
    const child = execFile(cli, argv, { cwd: repo, env, maxBuffer: 64 << 20, timeout: runMs }, (error, stdout, stderr) => {
      running.delete(child);
      done({ error, stdout, stderr });
    });
    running.add(child);
  });
  // The run carries on past a failed step, so look at every reply: a picture after one is wrong.
  // (a run that was stopped may end in half a line)
  const replies = stdout.split('\n').slice(0, -1).filter((l) => l.startsWith('{')).map((l) => JSON.parse(l));
  for (const [n, line] of replies.entries()) {
    const step = JSON.stringify(lines[n]);
    if (line.ok !== true) throw new Error(`${line.error ?? 'request failed'}\n  step: ${step}`);
    if (line.result?.settled === false) throw new Error(`the app didn't settle\n  step: ${step}`);
  }
  // Stopped for taking too long: the step without a reply is the one it was on.
  if (error?.killed && error.code !== 'ERR_CHILD_PROCESS_STDIO_MAXBUFFER') {
    const step = JSON.stringify(lines[replies.length]);
    throw new Error(`the app run took more than ${runMs / 60_000} minutes\n  step: ${step}`);
  }
  if (error) throw new Error(`${error.message}\n${stderr.slice(-2000)}`);
  const out = join(outRoot, layout);
  mkdirSync(out, { recursive: true });
  toJpeg(png, join(out, `${shot.name}.jpg`));
  rmSync(join(out, `${shot.name}.png`), { force: true }); // an older picture of the same name would still be shown
}

// A shot with `base: "name"` starts from what that shot's steps leave on screen: they run first, in the same app.
function stepsOf(shot, seen = []) {
  if (!shot.base) return shot.steps;
  const base = all.find((s) => s.name === shot.base);
  if (!base) throw new Error(`no such base shot: ${shot.base}`);
  if (seen.includes(base.name)) throw new Error(`base shots go in a circle: ${[...seen, base.name].join(' -> ')}`);
  return [...stepsOf(base, [...seen, shot.name]), ...shot.steps];
}

// Pictures no page shows: `<Shot name="x" …>` or a direct reference to the file.
function listUnused() {
  const content = join(site, 'src/content');
  const pages = readdirSync(content, { recursive: true }).filter((f) => /\.mdx?$/.test(f))
    .map((f) => readFileSync(join(content, f), 'utf8')).join('\n');
  for (const layout of Object.keys(spec.layouts)) {
    for (const file of readdirSync(join(outRoot, layout)).sort()) {
      const name = file.replace(/\.(jpg|png)$/, '');
      if (name !== file && !pages.includes(`name="${name}"`) && !pages.includes(`/${file}`)) {
        console.log(`unused: ${layout}/${file}`);
      }
    }
  }
}

// `<PREFIX>_…` variables: the prefix comes from brand.toml's env_prefix.
function isolatedEnv(dir) {
  const toml = readFileSync(join(repo, 'brand.toml'), 'utf8');
  const prefix = /env_prefix\s*=\s*"([^"]+)"/.exec(toml)?.[1];
  if (!prefix) throw new Error('env_prefix not found in brand.toml');
  const empty = join(dir, 'no-face-models');
  const home = join(dir, 'home');
  const config = join(dir, 'config');
  mkdirSync(empty, { recursive: true });
  mkdirSync(home, { recursive: true });
  mkdirSync(config, { recursive: true });
  // no update check: a picture must not depend on what was released lately
  writeFileSync(join(config, 'updates.json'), '{"version": 1, "updates": {"checkAtStartup": false}}\n');
  return {
    [`${prefix}_CONFIG_DIR`]: config,
    [`${prefix}_FACE_MODELS`]: empty,
    [`${prefix}_NO_PREFS`]: '1',
    [`${prefix}_DEMO_SCENE_CACHE`]: join(work, 'demo-photos'),
    HOME: home,
    XDG_CONFIG_HOME: join(home, '.config'),
    APPDATA: join(home, 'AppData'),
  };
}

// PNG -> 1280 px wide JPEG: ImageMagick when installed, else ffmpeg.
var converter; // var: toJpeg runs before this line is reached
function toJpeg(png, jpg) {
  converter ??= ['magick', 'ffmpeg'].find((c) => { try { execFileSync(c, ['-version'], { stdio: 'ignore' }); return true; } catch { return false; } });
  if (converter === 'magick') {
    execFileSync('magick', [png, '-resize', '1280x>', '-strip', '-sampling-factor', '4:2:0', '-quality', '82', jpg]);
  } else if (converter === 'ffmpeg') {
    execFileSync('ffmpeg', ['-v', 'error', '-y', '-i', png, '-vf', "scale='min(1280,iw)':-2", '-pix_fmt', 'yuvj420p', '-q:v', '4', '-map_metadata', '-1', jpg]);
  } else {
    throw new Error('install ImageMagick (magick) or ffmpeg to convert the screenshots');
  }
}
