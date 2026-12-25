import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { run } from "../src/cli.js";
import { findSkills, isSafeName, readManifest } from "../src/store.js";

const UNSAFE = ["", ".", "..", "...", "a/b", "a\\b", "../x", "C:x", "name.", "name "];

let tmp;
let cwd;
beforeEach(async () => {
  tmp = await fs.mkdtemp(path.join(os.tmpdir(), "spm-names-"));
  cwd = process.cwd();
});
afterEach(async () => {
  process.chdir(cwd);
  await fs.rm(tmp, { recursive: true, force: true });
});

describe("unsafe skill names", () => {
  it("are told apart from ordinary ones", () => {
    for (const name of UNSAFE) expect(isSafeName(name), name).toBe(false);
    for (const name of ["a", "my-skill", "v1.2", ".hidden", "notes 2"]) {
      expect(isSafeName(name), name).toBe(true);
    }
  });

  it("are not taken from front matter", async () => {
    await fs.writeFile(path.join(tmp, "SKILL.md"), "---\nname: ..\n---\n");
    expect([...(await findSkills(tmp, "repo")).keys()]).toEqual(["repo"]);
    expect((await findSkills(tmp, "..")).size).toBe(0);
  });

  it("are refused in spm.json", async () => {
    const file = path.join(tmp, "spm.json");
    await fs.writeFile(file, JSON.stringify({ skills: { "..": "o/r" } }));
    await expect(readManifest(file)).rejects.toThrow(/not a valid skill name/);
  });

  it("are refused as arguments before anything is deleted", async () => {
    const project = path.join(tmp, "project");
    const outside = path.join(tmp, "outside");
    await fs.mkdir(project);
    await fs.mkdir(outside);
    process.chdir(project);
    for (const cmd of ["uninstall", "install", "update"]) {
      await expect(run([cmd, "../../../outside"])).rejects.toThrow(/not a valid skill name/);
    }
    await fs.access(outside);
  });
});
