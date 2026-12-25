import fs from "node:fs/promises";
import path from "node:path";
import { claudeHome, globalSkillsDir, projectPaths } from "./paths.js";
import { getMarket, markets, parseMarketRef } from "./markets/index.js";
import { entrySpec, loadPool, pickCandidate, remoteHead, repoKey, repoSpecs } from "./repo.js";
import { buildReport, disableGlobal, formatReport, usageCounts } from "./doctor.js";
import { confirm, formatReview, inspectSkill } from "./review.js";
import {
  listSkills,
  describe,
  hashDir,
  copySkill,
  readManifest,
  writeManifest,
  readState,
  writeState,
  exists,
  syncOverrides,
  removeOverrides,
  assertSafeName,
  compareNames,
  readOverrides,
  setOverride,
  listGlobals,
  listInherited,
  syncInherited,
  restoreInherited,
} from "./store.js";

const HELP = `spm - install Claude skills from GitHub repos into a project

Usage:
  spm init [owner/repo[#ref]]   create spm.json, add the repo to the pool, and hide global
                                skills in this project (only project skills stay)
  spm repo add <owner/repo>     add a skills repo to the pool (spm.json "repos")
  spm repo rm <owner/repo>      remove a repo from the pool (--force if skills use it)
  spm repo list                 repos in the pool (alias: ls)
  spm install <skill...>        add skills to spm.json and copy them into ./.claude/skills
                                from the first repo that has them (alias: i, add)
  spm install                   recreate .claude/skills from spm.json (like npm install)
  spm uninstall <skill...>      remove skills from the project (alias: rm, remove)
  spm enable <skill...>         turn skills on for this project (--all: every global skill)
  spm disable <skill...>        turn skills off for this project (--all: every global skill)
  spm install <market>:<skill>  review and install a skill found on a market (e.g. skillsmp:author/name);
                                it is pinned to the reviewed commit in spm.json
  spm update [skill...]         re-copy installed skills from the repo (market skills stay on
                                their pinned commit unless --latest)
  spm list                      skills installed in this project (alias: ls); --all adds the
                                global and inherited ones
  spm outdated                  market skills whose repo has moved past the pinned commit
  spm available [filter]        skills available in the pool
  spm search <term>             search the skill markets (${Object.keys(markets).join(", ")})
  spm doctor                    report what the skills Claude sees cost in context, then offer to
                                remove the unused or overlapping ones

Options:
  -f, --force      overwrite a skill that already exists locally
  --from <repo>    with install: take the skills from this repo of the pool, or from a market id
  --market <id>    with search: only query this market
  --all            with list, enable and disable: see above
  --use-global     with uninstall: also turn the global skill of that name back on
  --stop-inheritance, --no-stop-inheritance
                   with init: hide (or show again) the skills of parent folders
  --latest         with update: move market skills to the newest commit (asks to review it)
  -g, --global     with install: copy the skills into the global skills folder (no spm.json,
                   nothing recorded; spm-isolated projects still hide them)
  -y, --yes        skip the review confirmation of market installs and updates; with doctor,
                   remove every flagged skill without asking
  --days <n>       with doctor: usage window in days (default 60)
  --json           with doctor: print the report as JSON and change nothing
  --no-isolate     with init: don't hide global skills (and stop doing so if previously on)
  -h, --help       show this help
  -v, --version    print the spm version

Env:
  SPM_REPO         single skills repo (owner/repo[#ref], git URL or path); replaces the pool
  SPM_CACHE_DIR    where repos are cloned (default: ~/.cache/spm)
  SPM_GLOBAL_DIR   global skills folder hidden by isolation (default: ~/.claude/skills)
  SKILLSMP_API_KEY optional SkillsMP API key (anonymous search is limited to 50 requests a day)
`;

async function load(p) {
  return { manifest: await readManifest(p.manifest), state: await readState(p.state) };
}

/** The arguments of the inheritance functions for a project. */
const inheritance = (p) => ({
  project: path.dirname(p.manifest),
  settingsFile: p.settings,
  globalDir: globalSkillsDir(),
  claudeDir: claudeHome(),
  localDir: p.skillsDir,
});

async function save(p, { manifest, state }) {
  await writeManifest(p.manifest, manifest);
  await writeState(p.state, state);
  if (manifest.isolate) {
    await syncOverrides({
      settingsFile: p.settings,
      globalDir: globalSkillsDir(),
      localDir: p.skillsDir,
    });
  }
  if (manifest.stopInheritance) await syncInherited(inheritance(p));
}

async function init(p, { isolate, stopInheritance, repo } = {}) {
  await fs.mkdir(p.skillsDir, { recursive: true });
  const cfg = await load(p);
  if (repo) cfg.manifest.repos = withRepo(cfg.manifest.repos, repo);
  if (isolate !== undefined) cfg.manifest.isolate = isolate;
  if (stopInheritance !== undefined) cfg.manifest.stopInheritance = stopInheritance;
  await save(p, cfg);
  if (stopInheritance === false) await restoreInherited(inheritance(p));
  if (isolate === false) await removeOverrides(p.settings, globalSkillsDir());
  return cfg.manifest;
}

/** Adds a repo spec to the pool unless an equivalent one is already there. */
function withRepo(repos, spec) {
  const key = repoKey(spec);
  return repos.some((r) => repoKey(r) === key) ? repos : [...repos, spec];
}

/** Finds the pool entry equivalent to `spec`. */
function findRepo(repos, spec) {
  const key = repoKey(spec);
  return repos.find((r) => repoKey(r) === key);
}

/** The repo spec a skill is pinned to in the manifest; `SPM_REPO` overrides pins. */
function pinnedRepo(manifest, name, opts) {
  return process.env.SPM_REPO ? undefined : entrySpec(manifest.skills[name], opts);
}

/** Market installs are recorded as `{repo, ref, market}`; pool installs as the repo string. */
const isMarketEntry = (entry) => Boolean(entry) && typeof entry === "object";

/**
 * Repos to fetch for `names`: those the skills are pinned to, or the whole pool when any is unpinned.
 *
 * Market entries carry their own repo, so a project made only of them needs no pool.
 */
function reposFor(manifest, names, opts) {
  if (process.env.SPM_REPO) return repoSpecs(manifest);
  const pins = names.map((n) => {
    const entry = manifest.skills[n];
    return isMarketEntry(entry) ? entrySpec(entry, opts) : entry && findRepo(manifest.repos, entry);
  });
  if (pins.some((pin) => !pin)) return repoSpecs(manifest);
  return [...new Set(pins)];
}

/** Shows the review screen for a market skill; `false` when it is refused or the user declines. */
async function approve(info, src, yes) {
  const report = await inspectSkill(src);
  if (report.symlinks.length) {
    console.error(
      `✗ ${info.name}: contains symlinks (${report.symlinks.join(", ")}), not installing`,
    );
    process.exitCode = 1;
    return false;
  }
  console.log(formatReview(info, report));
  if (yes || (await confirm(`Install ${info.name}?`))) return true;
  console.log(`• ${info.name}: skipped`);
  return false;
}

/** The clone is shared; makes sure what is copied is what was shown. */
async function assertReviewed(name, src, hash) {
  if ((await hashDir(src)) !== hash) {
    throw new Error(`✗ ${name}: changed since it was reviewed, not installing`);
  }
}

async function installFromMarket(p, cfg, { market, id }, { force, yes }) {
  const { manifest, state } = cfg;
  const hit = await getMarket(market).resolve(id);
  const pool = await loadPool([hit.repo]);
  const entry = pool.has(hit.name)
    ? [hit.name, pool.get(hit.name)]
    : pool.size === 1
      ? [...pool][0]
      : null;
  if (!entry) throw new Error(`${hit.name} not found in ${hit.repo}`);
  const [name, [found]] = entry;
  assertSafeName(name);
  const dest = path.join(p.skillsDir, name);
  if ((await exists(dest)) && !force) {
    return console.log(`• ${name}: already installed (use --force to overwrite)`);
  }
  const hash = await hashDir(found.src);
  const info = { name, repo: hit.repo, sha: found.sha, hash, market };
  if (!(await approve(info, found.src, yes))) return;
  await assertReviewed(name, found.src, hash);
  await fs.mkdir(p.skillsDir, { recursive: true });
  await copySkill(found.src, dest);
  // A global install has no project whose overrides could hide the skill.
  if (p.settings) await restoreInherited(inheritance(p), name);
  manifest.skills[name] = { repo: hit.repo, ref: found.sha, market };
  state.skills[name] = { hash, sha: found.sha };
  console.log(`✓ ${name}`);
}

async function install(allNames, { force, from, yes }) {
  const p = projectPaths();
  const cfg = await load(p);
  const { manifest, state } = cfg;

  const viaMarket = from && Object.hasOwn(markets, from) ? from : undefined;
  if (viaMarket) from = undefined;
  const refs = allNames.map(
    (n) => parseMarketRef(n) ?? (viaMarket && { market: viaMarket, id: n }),
  );
  for (const ref of refs.filter(Boolean)) {
    try {
      await installFromMarket(p, cfg, ref, { force, yes });
    } catch (e) {
      console.error(`✗ ${ref.market}:${ref.id}: ${e.message}`);
      process.exitCode = 1;
    }
  }
  const names = allNames.filter((_, i) => !refs[i]);
  names.forEach(assertSafeName);
  if (allNames.length && !names.length) return save(p, cfg);

  const targets = names.length ? names : Object.keys(manifest.skills);
  if (!targets.length) return console.log("Nothing to install. Usage: spm install <skill>");

  // A project made only of market installs has no pool, and does not need one to reinstall.
  const specs = names.length || from || process.env.SPM_REPO ? repoSpecs(manifest) : manifest.repos;
  const source = from && findRepo(specs, from);
  if (from && !source) {
    throw new Error(`${from} is not in the repo pool. Run: spm repo add ${from}`);
  }
  let fetchSpecs = specs;
  if (source) fetchSpecs = [source];
  else if (!names.length) fetchSpecs = reposFor(manifest, targets);
  const pool = await loadPool(fetchSpecs);
  const available = [...pool.keys()].sort();
  await fs.mkdir(p.skillsDir, { recursive: true });

  for (const name of targets) {
    const candidates = pool.get(name);
    // Reinstalling from spm.json keeps the repo each skill came from.
    const wanted = source ?? (names.length ? undefined : pinnedRepo(manifest, name));
    const found = pickCandidate(candidates, wanted);
    const dest = path.join(p.skillsDir, name);
    if (!found) {
      console.error(
        `✗ ${name}: not found in ${wanted ?? specs.join(", ")}${suggest(name, available)}`,
      );
      process.exitCode = 1;
      continue;
    }
    if (!wanted && candidates.length > 1) {
      const others = candidates
        .slice(1)
        .map((c) => c.repo)
        .join(", ");
      console.error(`! ${name}: also in ${others}; using ${found.repo} (--from to choose)`);
    }
    const current = manifest.skills[name];
    if (process.env.SPM_REPO) manifest.skills[name] = current ?? null;
    // Reinstalling from spm.json keeps a market install's pinned entry; naming the skill replaces it.
    else if (names.length || !isMarketEntry(current)) manifest.skills[name] = found.repo;
    if ((await exists(dest)) && !force) {
      console.log(`• ${name}: already installed (use --force to overwrite)`);
      state.skills[name] ??= { hash: await hashDir(dest), sha: found.sha };
      continue;
    }
    await copySkill(found.src, dest);
    state.skills[name] = { hash: await hashDir(dest), sha: found.sha };
    await restoreInherited(inheritance(p), name);
    console.log(`✓ ${name}`);
  }
  await save(p, cfg);
}

/**
 * Copies skills into the global skills folder without recording anything.
 *
 * The project manifest is only read, for its repo pool; nothing is written back.
 */
async function installGlobal(allNames, { force, from, yes }) {
  if (!allNames.length) throw new Error("usage: spm install -g <skill...>");
  const p = { skillsDir: globalSkillsDir() };
  const cfg = {
    manifest: await readManifest(projectPaths().manifest),
    state: { skills: {} },
  };

  const viaMarket = from && Object.hasOwn(markets, from) ? from : undefined;
  if (viaMarket) from = undefined;
  const refs = allNames.map(
    (n) => parseMarketRef(n) ?? (viaMarket && { market: viaMarket, id: n }),
  );
  for (const ref of refs.filter(Boolean)) {
    try {
      await installFromMarket(p, cfg, ref, { force, yes });
    } catch (e) {
      console.error(`✗ ${ref.market}:${ref.id}: ${e.message}`);
      process.exitCode = 1;
    }
  }
  const names = allNames.filter((_, i) => !refs[i]);
  names.forEach(assertSafeName);
  if (!names.length) return;

  const specs = repoSpecs(cfg.manifest);
  const source = from && findRepo(specs, from);
  if (from && !source) {
    throw new Error(`${from} is not in the repo pool. Run: spm repo add ${from}`);
  }
  const pool = await loadPool(source ? [source] : specs);
  const available = [...pool.keys()].sort();
  await fs.mkdir(p.skillsDir, { recursive: true });

  for (const name of names) {
    const candidates = pool.get(name);
    const found = pickCandidate(candidates, source);
    if (!found) {
      console.error(
        `✗ ${name}: not found in ${source ?? specs.join(", ")}${suggest(name, available)}`,
      );
      process.exitCode = 1;
      continue;
    }
    if (!source && candidates.length > 1) {
      const others = candidates
        .slice(1)
        .map((c) => c.repo)
        .join(", ");
      console.error(`! ${name}: also in ${others}; using ${found.repo} (--from to choose)`);
    }
    const dest = path.join(p.skillsDir, name);
    if ((await exists(dest)) && !force) {
      console.log(`• ${name}: already installed (use --force to overwrite)`);
      continue;
    }
    await copySkill(found.src, dest);
    console.log(`✓ ${name}`);
  }
}

async function uninstall(names, { useGlobal } = {}) {
  if (!names.length) throw new Error("usage: spm uninstall <skill...>");
  names.forEach(assertSafeName);
  const p = projectPaths();
  const cfg = await load(p);
  const { manifest, state } = cfg;
  for (const name of names) {
    const dest = path.join(p.skillsDir, name);
    if (!(await exists(dest)) && !(name in manifest.skills)) {
      console.error(`✗ ${name}: not installed`);
      process.exitCode = 1;
      continue;
    }
    await fs.rm(dest, { recursive: true, force: true });
    delete manifest.skills[name];
    delete state.skills[name];
    console.log(`✓ removed ${name}`);
  }
  await save(p, cfg);
  if (!useGlobal) return;
  for (const name of names) {
    if (!(await exists(path.join(p.skillsDir, name)))) await setOverride(p.settings, name, false);
  }
}

/**
 * Reports the context cost of every skill Claude sees here, then offers to prune the flagged ones.
 *
 * Project skills are removed like `spm uninstall`; global skills are turned off for this project.
 * Without a terminal and without `--yes` the report is printed and nothing is asked.
 */
async function doctor({ days, json, yes }) {
  const p = projectPaths();
  const { manifest } = await load(p);
  const { counts, files } = await usageCounts(process.cwd(), { days });
  const report = await buildReport({
    manifest,
    skillsDir: p.skillsDir,
    globalDir: globalSkillsDir(),
    overrides: await readOverrides(p.settings),
    counts,
    hasUsage: files > 0,
  });
  if (json) return console.log(JSON.stringify({ days, transcripts: files, ...report }, null, 2));
  console.log(formatReport(report, { days, files }));

  const flagged = report.skills.filter((s) => s.flagged);
  if (!flagged.length || (!yes && !process.stdin.isTTY)) return;
  const chosen = [];
  console.log("");
  for (const s of flagged) {
    const action = s.source === "global" ? "turn off for this project" : "remove";
    if (yes || (await confirm(`${s.name} (${s.reasons.join(", ")}): ${action}?`))) chosen.push(s);
  }
  const globals = chosen.filter((s) => s.source === "global");
  const projectNames = chosen.filter((s) => s.source !== "global").map((s) => s.name);
  if (projectNames.length) await uninstall(projectNames);
  if (globals.length) {
    await disableGlobal(
      p.settings,
      globals.flatMap((s) => [...s.names]),
    );
    console.log(`✓ turned off ${globals.map((s) => s.name).join(", ")}`);
  }
}

async function update(names, { latest, yes }) {
  names.forEach(assertSafeName);
  const p = projectPaths();
  const cfg = await load(p);
  const { manifest, state } = cfg;
  const targets = names.length ? names : Object.keys(manifest.skills);
  if (!targets.length) return console.log("No skills installed in this project.");
  const installed = targets.filter((n) => n in manifest.skills);
  const opts = { latest };
  const pool = installed.length ? await loadPool(reposFor(manifest, installed, opts)) : new Map();
  for (const name of targets) {
    const dest = path.join(p.skillsDir, name);
    if (!(name in manifest.skills)) {
      console.error(`✗ ${name}: not installed`);
      process.exitCode = 1;
      continue;
    }
    const wanted = pinnedRepo(manifest, name, opts);
    const found = pickCandidate(pool.get(name), wanted);
    if (!found) {
      console.error(`✗ ${name}: no longer in the repo${wanted ? ` (${wanted})` : " pool"}`);
      process.exitCode = 1;
      continue;
    }
    const entry = manifest.skills[name];
    const market = isMarketEntry(entry);
    if (!process.env.SPM_REPO && !market) manifest.skills[name] = found.repo;
    const repoHash = await hashDir(found.src);
    const localHash = (await exists(dest)) ? await hashDir(dest) : null;
    const moved = market && latest && found.sha !== entry.ref;
    // Nothing newer exists, so nothing is worth overwriting the edits for.
    if (market && latest && !moved && localHash && repoHash !== localHash) {
      console.log(`• ${name}: already at the latest commit, local edits kept`);
      continue;
    }
    if (repoHash === localHash) {
      if (moved) entry.ref = found.sha;
      state.skills[name] = { hash: repoHash, sha: found.sha };
      console.log(`• ${name}: up to date`);
      continue;
    }
    if (moved) {
      const info = { name, repo: entry.repo, sha: found.sha, hash: repoHash, market: entry.market };
      if (!(await approve({ ...info, from: entry.ref }, found.src, yes))) continue;
      await assertReviewed(name, found.src, repoHash);
      entry.ref = found.sha;
    }
    const edited = localHash && localHash !== state.skills[name]?.hash;
    await copySkill(found.src, dest);
    state.skills[name] = { hash: repoHash, sha: found.sha };
    console.log(`✓ ${name}: updated${edited ? " (local edits overwritten)" : ""}`);
  }
  await save(p, cfg);
}

async function list({ all }) {
  const p = projectPaths();
  const local = await listSkills(p.skillsDir);
  if (!local.length) console.log("No skills installed in this project.");
  const { state } = await load(p);
  for (const name of local) {
    const tracked = state.skills[name];
    const flag = !tracked
      ? " (untracked)"
      : tracked.hash !== (await hashDir(path.join(p.skillsDir, name)))
        ? " (modified)"
        : "";
    console.log(`${name}${flag}`);
  }
  if (!all) return;
  const off = (enabled) => (enabled ? "" : " (off)");
  const globals = await listGlobals({
    settingsFile: p.settings,
    globalDir: globalSkillsDir(),
    localDir: p.skillsDir,
  });
  if (globals.length) console.log("\nGlobal:");
  for (const { name, enabled } of globals) console.log(`${name}${off(enabled)}`);
  const inherited = await listInherited(inheritance(p));
  if (inherited.length) console.log("\nInherited:");
  for (const { name, enabled, source } of inherited) {
    console.log(`${name}${off(enabled)}  from ${source}`);
  }
}

/** Turns skills on or off through the project's `skillOverrides`. */
async function setEnabled(names, enabled, { all }) {
  const verb = enabled ? "enable" : "disable";
  if (!names.length === !all) throw new Error(`usage: spm ${verb} <skill...> | --all`);
  const p = projectPaths();
  const { manifest } = await load(p);
  const targets = all
    ? (
        await listGlobals({
          settingsFile: p.settings,
          globalDir: globalSkillsDir(),
          localDir: p.skillsDir,
        })
      ).map((g) => g.name)
    : names;
  for (const name of targets) {
    await setOverride(p.settings, name, !enabled);
    console.log(`✓ ${verb}d ${name}`);
  }
  if (manifest.stopInheritance) await syncInherited(inheritance(p));
}

async function outdated() {
  const { manifest } = await load(projectPaths());
  const heads = new Map();
  let behind = 0;
  for (const [name, entry] of Object.entries(manifest.skills)) {
    if (!isMarketEntry(entry) || !entry.repo || !entry.ref) continue;
    if (!heads.has(entry.repo)) {
      const head = remoteHead(entry.repo).catch((e) => {
        console.error(`! update check for ${entry.repo} failed: ${e.message}`);
      });
      heads.set(entry.repo, await head);
    }
    const head = heads.get(entry.repo);
    if (head && head !== entry.ref.toLowerCase()) {
      behind++;
      console.log(name);
    }
  }
  if (!behind) console.log("No market skill is behind its repo.");
}

async function available(filter) {
  const p = projectPaths();
  const specs = repoSpecs((await load(p)).manifest);
  const pool = await loadPool(specs);
  const rows = [...pool]
    .sort(([a], [b]) => compareNames(a, b))
    .filter(([n]) => !filter || n.includes(filter.toLowerCase()))
    .flatMap(([name, candidates]) => candidates.map((c) => ({ name, ...c })));
  if (!rows.length) {
    const where = specs.join(", ");
    return console.log(`No skills found in ${where}${filter ? ` matching "${filter}"` : ""}.`);
  }
  const width = Math.max(...rows.map((r) => r.name.length));
  const repoWidth = Math.max(...rows.map((r) => r.repo.length));
  for (const { name, repo, src } of rows) {
    const desc = (await describe(src)).slice(0, 80);
    const origin = specs.length > 1 ? `${repo.padEnd(repoWidth)}  ` : "";
    console.log(`${name.padEnd(width)}  ${origin}${desc}`);
  }
}

async function repo(args, { force }) {
  const [sub, spec] = args;
  const p = projectPaths();
  const cfg = await load(p);
  const { manifest } = cfg;
  switch (sub) {
    case "add": {
      if (!spec) throw new Error("usage: spm repo add <owner/repo[#ref]>");
      if (findRepo(manifest.repos, spec)) return console.log(`• ${spec}: already in the pool`);
      const count = (await loadPool([spec])).size;
      manifest.repos = withRepo(manifest.repos, spec);
      await save(p, cfg);
      return console.log(`✓ added ${spec} (${count} skills)`);
    }
    case "remove":
    case "rm": {
      if (!spec) throw new Error("usage: spm repo rm <owner/repo[#ref]>");
      const existing = findRepo(manifest.repos, spec);
      if (!existing) throw new Error(`${spec} is not in the repo pool`);
      const users = Object.keys(manifest.skills).filter((n) => manifest.skills[n] === existing);
      if (users.length && !force) {
        throw new Error(
          `${existing} is used by ${users.join(", ")} (use --force to remove anyway)`,
        );
      }
      for (const n of users) manifest.skills[n] = null;
      manifest.repos = manifest.repos.filter((r) => r !== existing);
      await save(p, cfg);
      return console.log(`✓ removed ${existing}`);
    }
    case "list":
    case "ls": {
      if (!manifest.repos.length) {
        return console.log("No repos in the pool. Run: spm repo add <owner/repo>");
      }
      for (const r of manifest.repos) {
        const n = Object.values(manifest.skills).filter((v) => v === r).length;
        console.log(`${r}  (${n} installed)`);
      }
      return;
    }
    default:
      throw new Error("usage: spm repo <add|rm|list> [owner/repo]");
  }
}

async function search(term, { market }) {
  if (!term) throw new Error("usage: spm search <term> [--market <id>]");
  const ids = market ? [getMarket(market).id] : Object.keys(markets);
  const rows = [];
  for (const id of ids) {
    try {
      for (const hit of await markets[id].search(term)) {
        rows.push({ ref: `${id}:${hit.author ? `${hit.author}/` : ""}${hit.name}`, ...hit });
      }
    } catch (e) {
      console.error(`✗ ${id}: ${e.message}`);
      process.exitCode = 1;
    }
  }
  if (!rows.length) {
    if (!process.exitCode) console.log(`No skills found on ${ids.join(", ")} matching "${term}".`);
    return;
  }
  const width = Math.max(...rows.map((r) => r.ref.length));
  for (const { ref, stars, description } of rows) {
    const rating = stars === undefined ? "" : `★${stars}`.padEnd(8);
    console.log(`${ref.padEnd(width)}  ${rating}${description.slice(0, 80)}`);
  }
  console.log("\nInstall one with: spm install <ref> (you review it before anything is copied)");
}

/** Pulls `--flag <value>` (or `--flag=<value>`) options out of argv; `needs` maps each flag to what it expects. */
function takeOptions(argv, needs) {
  const args = [];
  const values = {};
  for (let i = 0; i < argv.length; i++) {
    const eq = argv[i].indexOf("=");
    const flag = eq === -1 ? argv[i] : argv[i].slice(0, eq);
    if (!Object.hasOwn(needs, flag)) {
      args.push(argv[i]);
      continue;
    }
    const value = eq === -1 ? argv[++i] : argv[i].slice(eq + 1);
    if (!value || value.startsWith("-")) throw new Error(`${flag} needs ${needs[flag]}`);
    values[flag.slice(2)] = value;
  }
  return { args, values };
}

function suggest(name, available) {
  const close = available.filter((a) => a.includes(name) || name.includes(a)).slice(0, 3);
  return close.length ? `\n  did you mean: ${close.join(", ")}?` : "";
}

async function version() {
  const pkg = new URL("../package.json", import.meta.url);
  return JSON.parse(await fs.readFile(pkg, "utf8")).version;
}

/**
 * Runs the spm CLI.
 *
 * Flags (`-f`/`--force`, `-y`/`--yes`, `--latest`, `-v`/`--version`, `-h`/`--help`, `--no-isolate`, `--json`, `--days <n>`, `--from <repo|market>`, `--market <id>`) may appear anywhere; the first non-flag argument is the command.
 *
 * @param {string[]} argv Command-line arguments, without the node and script paths.
 * @returns {Promise<void>}
 * @throws {Error} If the command is unknown or the command fails.
 */
export async function run(argv) {
  const { args, values } = takeOptions(argv, {
    "--from": "a repo or market id",
    "--market": "a market id",
    "--days": "a number of days",
  });
  const { from, market } = values;
  const days = values.days === undefined ? 60 : Number(values.days);
  if (!Number.isFinite(days) || days <= 0) throw new Error("--days needs a positive number");
  const flags = new Set(args.filter((a) => a.startsWith("-")));
  const [cmd, ...rest] = args.filter((a) => !a.startsWith("-"));
  const force = flags.has("-f") || flags.has("--force");
  const yes = flags.has("-y") || flags.has("--yes");
  const latest = flags.has("--latest");
  const global = flags.has("-g") || flags.has("--global");

  if (global && !["install", "i", "add"].includes(cmd)) {
    throw new Error("-g only works with install");
  }

  if (flags.has("-v") || flags.has("--version")) return console.log(await version());

  if (!cmd || flags.has("-h") || flags.has("--help") || cmd === "help") return console.log(HELP);

  switch (cmd) {
    case "init": {
      const isolate = !flags.has("--no-isolate");
      const stopInheritance = flags.has("--stop-inheritance")
        ? true
        : flags.has("--no-stop-inheritance")
          ? false
          : undefined;
      const p = projectPaths();
      const { repos } = await init(p, { isolate, stopInheritance, repo: rest[0] });
      if (!repos.length && !process.env.SPM_REPO) {
        console.log("Tip: set the skills repo with `spm init <owner/repo>`");
      }
      return console.log(
        isolate
          ? "Initialized spm.json and .claude/skills; global skills are hidden for this project (.claude/settings.json)"
          : "Initialized spm.json and .claude/skills",
      );
    }
    case "install":
    case "i":
    case "add":
      return global
        ? installGlobal(rest, { force, from, yes })
        : install(rest, { force, from, yes });
    case "uninstall":
    case "remove":
    case "rm":
      return uninstall(rest, { useGlobal: flags.has("--use-global") });
    case "enable":
    case "disable":
      return setEnabled(rest, cmd === "enable", { all: flags.has("--all") });
    case "outdated":
      return outdated();
    case "update":
    case "up":
      return update(rest, { latest, yes });
    case "list":
    case "ls":
      return list({ all: flags.has("--all") });
    case "repo":
    case "repos":
      return repo(rest, { force });
    case "available":
      return available(rest[0]);
    case "doctor":
      return doctor({ days, json: flags.has("--json"), yes });
    case "search":
      return search(rest.join(" "), { market });
    default:
      throw new Error(`unknown command "${cmd}". Run spm --help`);
  }
}
