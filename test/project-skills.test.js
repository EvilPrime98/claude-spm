import { execFile } from "node:child_process";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { promisify } from "node:util";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

const exec = promisify(execFile);
const bin = path.resolve("bin/spm.js");

let root;
let project;
const spm = (...args) =>
  exec(process.execPath, [bin, ...args], {
    cwd: project,
    env: {
      ...process.env,
      SPM_GLOBAL_DIR: path.join(root, "global"),
      SPM_CLAUDE_DIR: path.join(root, "claude"),
      SPM_REPO: undefined,
    },
  });
const skill = async (dir, name, description = "d") => {
  await fs.mkdir(path.join(dir, name), { recursive: true });
  await fs.writeFile(
    path.join(dir, name, "SKILL.md"),
    `---\nname: ${name}\ndescription: ${description}\n---\n`,
  );
};
const overrides = async () =>
  JSON.parse(await fs.readFile(path.join(project, ".claude", "settings.json"), "utf8"))
    .skillOverrides ?? {};

beforeEach(async () => {
  root = await fs.mkdtemp(path.join(os.tmpdir(), "spm-project-"));
  project = path.join(root, "app");
  await fs.mkdir(path.join(root, ".git"));
  await fs.mkdir(project);
  await skill(path.join(root, "global"), "shared");
  await skill(path.join(root, "global"), "other");
  await skill(path.join(root, ".claude", "skills"), "parent");
});
afterEach(() => fs.rm(root, { recursive: true, force: true }));

describe("skills of a project", () => {
  it("turns skills on and off, one or all global ones", async () => {
    await spm("disable", "shared");
    expect(await overrides()).toEqual({ shared: "off" });
    await spm("disable", "--all");
    expect(await overrides()).toEqual({ shared: "off", other: "off" });
    await spm("enable", "--all");
    expect(await overrides()).toEqual({});
    await expect(spm("enable")).rejects.toThrow(/usage: spm enable/);
    await expect(spm("enable", "shared", "--all")).rejects.toThrow(/usage: spm enable/);
  });

  it("stops and restores inheritance", async () => {
    await spm("init", "--no-isolate", "--stop-inheritance");
    expect(await overrides()).toEqual({ parent: "off" });
    expect((await spm("list", "--all")).stdout).toContain("parent (off)");
    await spm("init", "--no-isolate", "--no-stop-inheritance");
    expect(await overrides()).toEqual({});
  });

  it("swaps the project copy for the global one with --use-global", async () => {
    await skill(path.join(project, ".claude", "skills"), "shared");
    await spm("init");
    expect(await overrides()).toEqual({ other: "off" });
    await spm("uninstall", "shared");
    expect(await overrides()).toEqual({ other: "off", shared: "off" });
    await skill(path.join(project, ".claude", "skills"), "shared");
    await spm("uninstall", "shared", "--use-global");
    expect(await overrides()).toEqual({ other: "off" });
  });

  it("says when no market skill is behind", async () => {
    expect((await spm("outdated")).stdout).toContain("No market skill is behind");
  });
});
