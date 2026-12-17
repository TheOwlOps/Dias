/**
 * Docs ↔ code agreement checks.
 *
 * The repository map in the root AGENTS.md and the documentation
 * under docs/ are how agents and new contributors find their way
 * around the tree — when they drift from the code, every reader is
 * quietly misled. These tests pin the two to each other:
 *
 *  (a) the AGENTS.md repository map and the tree agree BOTH ways —
 *      every path the map lists exists on disk, and every top-level
 *      area of the repo (plus every crate/app sub-area inside the
 *      containers the map enumerates, `apps/`, `braining/` and `plugins/`)
 *      is listed in the map;
 *  (b) every relative link in docs/**, the root README.md, the root
 *      AGENTS.md, and apps/desktop/README.md resolves to a real
 *      file. Anchors are NOT checked (only the file part of a link
 *      must exist) — heading text is free to be reworded without
 *      breaking this suite;
 *  (c) every path cited by the documentation index
 *      (docs/README.md) exists — the same rule as (b), asserted
 *      separately because the index is the entry point readers
 *      actually start from.
 *
 * When a check fails, fix the DOC (or add the missing map row) —
 * do not weaken the check to go green. Generated/vendor directories
 * (node_modules, target, dist, hidden dot-dirs) are never scanned.
 */
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

// This file lives at apps/desktop/src/lib/, so the repo root is
// four levels up.
const REPO_ROOT = fileURLToPath(new URL("../../../../", import.meta.url));

const IGNORED_DIRS = new Set(["node_modules", "target", "dist"]);

function isDir(path: string): boolean {
  try {
    return statSync(path).isDirectory();
  } catch {
    return false;
  }
}

/** Immediate child directories of `dir`, skipping hidden/vendor dirs. */
function childDirs(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true })
    .filter((e) => e.isDirectory() && !e.name.startsWith(".") && !IGNORED_DIRS.has(e.name))
    .map((e) => e.name)
    .sort();
}

/** All .md files under `dir`, recursively, skipping vendor dirs. */
function markdownFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (IGNORED_DIRS.has(entry.name)) continue;
    const full = join(dir, entry.name);
    if (entry.isDirectory()) out.push(...markdownFiles(full));
    else if (entry.isFile() && entry.name.endsWith(".md")) out.push(full);
  }
  return out.sort();
}

/** Paths listed in the first column of the AGENTS.md repository-map table. */
function repositoryMapPaths(): string[] {
  const text = readFileSync(join(REPO_ROOT, "AGENTS.md"), "utf-8");
  const section = text.split(/^## /m).find((s) => s.startsWith("Repository map"));
  expect(section, "AGENTS.md must have a Repository map section").toBeDefined();
  const paths: string[] = [];
  for (const line of section!.split("\n")) {
    const m = line.match(/^\|\s*`([^`]+)`/);
    if (m) paths.push(m[1]);
  }
  expect(paths.length, "repository map must list at least one path").toBeGreaterThan(0);
  return paths;
}

/**
 * Relative link targets cited by a markdown file: inline links and
 * images, reference-style definitions, and HTML src/href attributes.
 * External URLs, mailto/data links, and pure anchors are skipped;
 * the #fragment and ?query parts of a target are stripped (anchors
 * are not checked — see the file header).
 */
function relativeLinkTargets(file: string): string[] {
  const text = readFileSync(file, "utf-8");
  const raw: string[] = [];
  for (const m of text.matchAll(/!?\[[^\]]*\]\(([^)]+)\)/g)) raw.push(m[1]);
  for (const m of text.matchAll(/^\[[^\]]*\]:\s*(\S+)/gm)) raw.push(m[1]);
  for (const m of text.matchAll(/(?:src|href)="([^"]+)"/g)) raw.push(m[1]);
  const targets: string[] = [];
  for (const candidate of raw) {
    let target = candidate.trim();
    if (target.startsWith("<") && target.includes(">")) {
      target = target.slice(1, target.indexOf(">"));
    } else {
      // Drop an optional "title" after the path.
      target = target.split(/\s+/)[0];
    }
    if (!target) continue;
    if (/^(?:[a-z][a-z0-9+.-]*:)?\/\//i.test(target)) continue; // http(s)://, protocol-relative
    if (/^(?:mailto:|data:|tel:)/i.test(target)) continue;
    const pathPart = target.split("#")[0].split("?")[0];
    if (!pathPart) continue; // pure anchor
    targets.push(decodeURIComponent(pathPart));
  }
  return targets;
}

function brokenLinks(files: string[]): string[] {
  const broken: string[] = [];
  for (const file of files) {
    for (const target of relativeLinkTargets(file)) {
      if (!existsSync(join(dirname(file), target))) {
        broken.push(`${file.slice(REPO_ROOT.length)} -> ${target}`);
      }
    }
  }
  return broken.sort();
}

describe("docs ↔ code agreement: AGENTS.md repository map", () => {
  it("every path the map lists exists on disk", () => {
    const missing = repositoryMapPaths().filter((p) => !existsSync(join(REPO_ROOT, p)));
    expect(missing, "map paths that do not exist").toEqual([]);
  });

  it("every top-level area of the repo is listed in the map", () => {
    const listed = repositoryMapPaths().map((p) => p.replace(/\/$/, ""));
    const uncovered = childDirs(REPO_ROOT).filter(
      (dir) => !listed.some((p) => p === dir || p.startsWith(`${dir}/`)),
    );
    expect(uncovered, "top-level directories missing from the AGENTS.md map").toEqual([]);
  });

  it("every sub-area of the enumerated containers (apps/, braining/, plugins/) is listed", () => {
    const listed = repositoryMapPaths().map((p) => p.replace(/\/$/, ""));
    const uncovered: string[] = [];
    for (const container of ["apps", "braining", "plugins"]) {
      for (const child of childDirs(join(REPO_ROOT, container))) {
        if (!listed.includes(`${container}/${child}`)) uncovered.push(`${container}/${child}/`);
      }
    }
    expect(uncovered, "crate/app sub-areas missing from the AGENTS.md map").toEqual([]);
  });
});

describe("docs ↔ code agreement: relative links resolve", () => {
  it("every relative link in docs/**, README.md, AGENTS.md, apps/desktop/README.md resolves", () => {
    const files = [
      ...markdownFiles(join(REPO_ROOT, "docs")),
      join(REPO_ROOT, "README.md"),
      join(REPO_ROOT, "AGENTS.md"),
      join(REPO_ROOT, "apps", "desktop", "README.md"),
    ];
    expect(brokenLinks(files), "broken relative links").toEqual([]);
  });

  it("every path cited in the docs index (docs/README.md) exists", () => {
    const index = join(REPO_ROOT, "docs", "README.md");
    expect(brokenLinks([index]), "broken links in docs/README.md").toEqual([]);
  });
});
