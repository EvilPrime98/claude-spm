import crypto from "node:crypto";
import { readFileSync } from "node:fs";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { buildReport } from "../src/doctor.js";
import { parseRepo } from "../src/repo.js";
import {
  compareNames,
  hashDir,
  listInherited,
  readManifest,
  readOverrides,
  restoreInherited,
  syncInherited,
  removeOverrides,
  syncOverrides,
  writeManifest,
} from "../src/store.js";

const fixture = (name) =>
  JSON.parse(readFileSync(new URL(`../fixtures/${name}.json`, import.meta.url), "utf8"));

let root;
beforeEach(async () => {
  root = await fs.mkdtemp(path.join(os.tmpdir(), "spm-fixtures-"));
});
afterEach(() => fs.rm(root, { recursive: true, force: true }));

const write = async (tree) => {
  for (const [rel, text] of Object.entries(tree)) {
    await fs.mkdir(path.dirname(path.join(root, rel)), { recursive: true });
    await fs.writeFile(path.join(root, rel), text);
  }
};
const at = (...parts) => path.join(root, ...parts);

describe("shared fixtures", () => {
  it.each(fixture("specs"))("parses $spec", ({ spec, error, ...expected }) => {
    if (error) return expect(() => parseRepo(spec)).toThrow();
    const { url, ref = null, subdir = null } = parseRepo(spec);
    expect({ url, ref, subdir }).toEqual(expected);
  });

  it.each(fixture("cache-folders"))("names the clone of $spec", ({ spec, folder }) => {
    const { url, ref } = parseRepo(spec);
    const id = crypto
      .createHash("sha1")
      .update(`${url}#${ref ?? ""}`)
      .digest("hex");
    expect(folder.endsWith(`-${id.slice(0, 8)}`)).toBe(true);
  });

  it("orders names", () => {
    const { sorted } = fixture("order");
    expect([...sorted].reverse().sort(compareNames)).toEqual(sorted);
  });

  it.each(fixture("hashes"))("hashes $name", async ({ tree, hash }) => {
    await write(tree);
    expect(await hashDir(root)).toBe(hash);
  });

  it.each(fixture("manifests"))("rewrites a manifest: $name", async ({ input, written }) => {
    await write({ "spm.json": JSON.stringify(input) });
    await writeManifest(at("spm.json"), await readManifest(at("spm.json")));
    expect(await fs.readFile(at("spm.json"), "utf8")).toBe(written);
  });

  it.each(fixture("overrides"))("overrides: $name", async (c) => {
    await write({ ...c.tree, "project/.claude/settings.json": JSON.stringify(c.settings) });
    const settingsFile = at("project", ".claude", "settings.json");
    const globalDir = at("global");
    await syncOverrides({ settingsFile, globalDir, localDir: at("project", ".claude", "skills") });
    expect(await fs.readFile(settingsFile, "utf8")).toBe(c.isolated);
    await removeOverrides(settingsFile, globalDir);
    expect(await fs.readFile(settingsFile, "utf8")).toBe(c.restored);
  });

  it.each(fixture("inheritance"))("inheritance: $name", async (c) => {
    const project = at(c.project);
    const settingsFile = path.join(project, ".claude", "settings.json");
    await write({ ...c.tree, [`${c.project}/.claude/settings.json`]: JSON.stringify(c.settings) });
    const options = {
      project,
      settingsFile,
      globalDir: at("global"),
      claudeDir: at("claude"),
      localDir: path.join(project, ".claude", "skills"),
    };
    const listed = (await listInherited(options)).map((s) => ({
      ...s,
      source: path.relative(root, s.source).replaceAll("\\", "/"),
    }));
    expect(listed).toEqual(c.listed);
    await syncInherited(options);
    expect(await readOverrides(settingsFile)).toEqual(c.stopped);
    await restoreInherited(options);
    expect(await readOverrides(settingsFile)).toEqual(c.restored);
  });

  it.each(fixture("doctor"))("doctor: $name", async (c) => {
    await write(c.tree);
    const report = await buildReport({
      manifest: c.manifest,
      skillsDir: at("project", ".claude", "skills"),
      globalDir: at("global"),
      overrides: c.overrides,
      counts: new Map(Object.entries(c.counts)),
      hasUsage: c.hasUsage,
    });
    expect({
      skills: report.skills.map(
        ({ name, source, descriptionTokens, bodyTokens, uses, reasons }) => ({
          name,
          source,
          descriptionTokens,
          bodyTokens,
          uses,
          reasons,
        }),
      ),
      advised: report.advice.length > 0,
    }).toEqual(c.expected);
  });
});
