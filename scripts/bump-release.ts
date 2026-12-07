import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

type BumpKind = "patch" | "minor" | "major";
type Category = "Added" | "Changed" | "Fixed" | "Documentation" | "Maintenance";

const CATEGORY_ORDER: readonly Category[] = [
  "Added",
  "Changed",
  "Fixed",
  "Documentation",
  "Maintenance",
];
const PKG_NAME = "t3code-jcode-acp";

function runGit(
  args: string[],
  cwd: string
): { ok: boolean; stdout: string; stderr: string } {
  try {
    const stdout = execFileSync("git", args, {
      cwd,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    });
    return { ok: true, stdout, stderr: "" };
  } catch (err) {
    const e = err as { stdout?: string | Buffer; stderr?: string | Buffer };
    return {
      ok: false,
      stdout: e.stdout ? String(e.stdout) : "",
      stderr: e.stderr ? String(e.stderr) : "",
    };
  }
}

function readCargoVersion(cargoTomlPath: string): string {
  const content = fs.readFileSync(cargoTomlPath, "utf8");
  let inPackage = false;
  for (const line of content.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (trimmed.startsWith("[") && trimmed.endsWith("]")) {
      inPackage = trimmed === "[package]";
      continue;
    }
    if (inPackage) {
      const m = trimmed.match(/^version\s*=\s*"([^"]+)"\s*(?:#.*)?$/);
      if (m) return m[1];
    }
  }
  throw new Error(`Could not find [package] version in ${cargoTomlPath}`);
}

function bumpSemver(current: string, kind: BumpKind): string {
  const base = current.split("-", 1)[0].split("+", 1)[0];
  const parts = base.split(".");
  if (parts.length !== 3 || !parts.every((p) => /^\d+$/.test(p))) {
    throw new Error(`Unsupported Cargo version format: ${current}`);
  }
  const [major, minor, patch] = parts.map((p) => Number.parseInt(p, 10));
  if (kind === "patch") return `${major}.${minor}.${patch + 1}`;
  if (kind === "minor") return `${major}.${minor + 1}.0`;
  return `${major + 1}.0.0`;
}

function writeCargoVersion(cargoTomlPath: string, newVersion: string): void {
  const content = fs.readFileSync(cargoTomlPath, "utf8");
  const lines = content.split(/(?<=\n)/);
  let inPackage = false;
  let replaced = false;
  const out = lines.map((line) => {
    const trimmed = line.trim();
    if (trimmed.startsWith("[") && trimmed.endsWith("]")) {
      inPackage = trimmed === "[package]";
      return line;
    }
    if (inPackage && !replaced) {
      const eol = line.endsWith("\r\n") ? "\r\n" : line.endsWith("\n") ? "\n" : "";
      const body = line.replace(/\r?\n$/, "");
      const m = body.match(/^(\s*version\s*=\s*)"[^"]+"(.*)$/);
      if (m) {
        replaced = true;
        return `${m[1]}"${newVersion}"${m[2]}${eol}`;
      }
    }
    return line;
  });
  if (!replaced) {
    throw new Error(`Failed to update [package] version in ${cargoTomlPath}`);
  }
  fs.writeFileSync(cargoTomlPath, out.join(""), "utf8");
}

function updateCargoLock(rootDir: string, newVersion: string): void {
  try {
    execFileSync("cargo", ["update", "-p", PKG_NAME, "--offline"], {
      cwd: rootDir,
      stdio: ["ignore", "pipe", "pipe"],
    });
    return;
  } catch {
    // Fallback below if cargo is unavailable on PATH.
  }

  const lockPath = path.join(rootDir, "Cargo.lock");
  if (!fs.existsSync(lockPath)) return;
  const lines = fs.readFileSync(lockPath, "utf8").split(/(?<=\n)/);
  let inPkg = false;
  let isTarget = false;
  let replaced = false;
  const out = lines.map((line) => {
    const trimmed = line.trim();
    if (trimmed === "[[package]]") {
      inPkg = true;
      isTarget = false;
      return line;
    }
    if (trimmed.startsWith("[") && trimmed !== "[[package]]") {
      inPkg = false;
      isTarget = false;
      return line;
    }
    if (inPkg && trimmed === `name = "${PKG_NAME}"`) {
      isTarget = true;
      return line;
    }
    if (isTarget && !replaced && trimmed.startsWith('version = "')) {
      const eol = line.endsWith("\r\n") ? "\r\n" : line.endsWith("\n") ? "\n" : "";
      replaced = true;
      return `version = "${newVersion}"${eol}`;
    }
    return line;
  });
  if (replaced) {
    fs.writeFileSync(lockPath, out.join(""), "utf8");
  }
}

function latestSemverTag(rootDir: string): string | null {
  const res = runGit(["describe", "--tags", "--abbrev=0", "--match", "v*.*.*"], rootDir);
  if (!res.ok) return null;
  const tag = res.stdout.trim();
  return tag || null;
}

function categorizeCommit(subject: string): Category | null {
  const trimmed = subject.trim();
  if (!trimmed) return null;
  if (
    /^chore\(release\):/i.test(trimmed) ||
    /^release\s+v?\d/i.test(trimmed) ||
    /^bump version\b/i.test(trimmed) ||
    /^merge\s/i.test(trimmed)
  ) {
    return null;
  }
  if (
    /^docs(?:\([^)]*\))?:/i.test(trimmed) ||
    /^(?:document|update readme|add .*readme)\b/i.test(trimmed)
  ) {
    return "Documentation";
  }
  if (
    /^fix(?:\([^)]*\))?:/i.test(trimmed) ||
    /^(?:fix|handle|guard|prevent|resolve|correct)\b/i.test(trimmed)
  ) {
    return "Fixed";
  }
  if (
    /^feat(?:\([^)]*\))?:/i.test(trimmed) ||
    /^(?:add|introduce|implement|support|create|initial)\b/i.test(trimmed)
  ) {
    return "Added";
  }
  if (
    /^(?:refactor|perf)(?:\([^)]*\))?:/i.test(trimmed) ||
    /^(?:update|improve|upgrade|reorganize|migrate|shorten|expand|format|remove|prefer|include|show|clean)\b/i.test(
      trimmed
    )
  ) {
    return "Changed";
  }
  return "Maintenance";
}

interface CommitEntry {
  shortSha: string;
  subject: string;
}

function collectCommits(rootDir: string, sinceTag: string | null): CommitEntry[] {
  const range = sinceTag ? `${sinceTag}..HEAD` : "HEAD";
  const res = runGit(["log", range, "--format=%h%x1f%s"], rootDir);
  if (!res.ok) return [];
  const entries: CommitEntry[] = [];
  for (const raw of res.stdout.split(/\r?\n/)) {
    const idx = raw.indexOf("\x1f");
    if (idx === -1) continue;
    entries.push({
      shortSha: raw.slice(0, idx).trim(),
      subject: raw.slice(idx + 1).trim(),
    });
  }
  return entries;
}

function renderSection(params: {
  newVersion: string;
  releaseDate: string;
  repo: string;
  sinceTag: string | null;
  commits: CommitEntry[];
}): string {
  const grouped = new Map<Category, CommitEntry[]>(
    CATEGORY_ORDER.map((c) => [c, []])
  );
  for (const commit of params.commits) {
    const cat = categorizeCommit(commit.subject);
    if (cat) grouped.get(cat)?.push(commit);
  }

  const lines: string[] = [`## [${params.newVersion}] - ${params.releaseDate}`, ""];
  let anyEntry = false;
  for (const cat of CATEGORY_ORDER) {
    const items = grouped.get(cat) ?? [];
    if (items.length === 0) continue;
    anyEntry = true;
    lines.push(`### ${cat}`, "");
    for (const item of items) {
      lines.push(`- ${item.subject} (${item.shortSha})`);
    }
    lines.push("");
  }

  if (!anyEntry) {
    lines.push("### Maintenance", "", "- Maintenance and updates.", "");
  }

  if (params.sinceTag && params.repo) {
    lines.push(
      `**Full Changelog**: https://github.com/${params.repo}/compare/${params.sinceTag}...v${params.newVersion}`,
      ""
    );
  }

  return lines.join("\n");
}

function escapeRegExp(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function updateChangelog(
  changelogPath: string,
  newVersion: string,
  sectionText: string
): void {
  const raw = fs.existsSync(changelogPath)
    ? fs.readFileSync(changelogPath, "utf8").replace(/\r\n/g, "\n")
    : "# Changelog\n\nAll notable changes to `t3code-jcode-acp` are documented in this file.\n";

  const existingRe = new RegExp(
    `^## \\[${escapeRegExp(newVersion)}\\][^\\n]*\\n[\\s\\S]*?(?=^## \\[|(?![\\s\\S]))`,
    "m"
  );
  let updated: string;
  if (existingRe.test(raw)) {
    updated = raw.replace(existingRe, `${sectionText.trimEnd()}\n\n`);
  } else {
    const firstHeading = raw.match(/^## \[/m);
    if (firstHeading && firstHeading.index !== undefined) {
      const idx = firstHeading.index;
      const head = raw.slice(0, idx).trimEnd();
      const tail = raw.slice(idx).replace(/^\n+/, "");
      updated = `${head}\n\n${sectionText.trimEnd()}\n\n${tail}`;
    } else {
      updated = `${raw.trimEnd()}\n\n${sectionText.trimEnd()}\n`;
    }
  }

  fs.writeFileSync(changelogPath, `${updated.trimEnd()}\n`, "utf8");
}

interface ParsedArgs {
  bump: BumpKind;
  repo: string;
  date: string;
  dryRun: boolean;
}

function parseArgs(argv: string[]): ParsedArgs {
  let bumpRaw: string | undefined;
  let repo = "Faelayis/t3code-jcode-acp";
  let date = new Date().toISOString().slice(0, 10);
  let dryRun = false;

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--dry-run") {
      dryRun = true;
    } else if (arg === "--bump" && argv[i + 1]) {
      bumpRaw = argv[++i];
    } else if (arg.startsWith("--bump=")) {
      bumpRaw = arg.slice("--bump=".length);
    } else if (arg === "--repo" && argv[i + 1]) {
      repo = argv[++i];
    } else if (arg.startsWith("--repo=")) {
      repo = arg.slice("--repo=".length);
    } else if (arg === "--date" && argv[i + 1]) {
      date = argv[++i];
    } else if (arg.startsWith("--date=")) {
      date = arg.slice("--date=".length);
    } else if (arg === "--help" || arg === "-h") {
      console.log(
        "Usage: bun scripts/bump-release.ts --bump <patch|minor|major> [--repo owner/name] [--date YYYY-MM-DD] [--dry-run]"
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }

  if (bumpRaw !== "patch" && bumpRaw !== "minor" && bumpRaw !== "major") {
    throw new Error(`--bump must be patch | minor | major (got: ${bumpRaw ?? "missing"})`);
  }

  return { bump: bumpRaw, repo, date, dryRun };
}

function main(): void {
  const args = parseArgs(process.argv.slice(2));
  const scriptDir = path.dirname(fileURLToPath(import.meta.url));
  const rootDir = path.resolve(scriptDir, "..");
  const cargoToml = path.join(rootDir, "Cargo.toml");
  const changelogPath = path.join(rootDir, "CHANGELOG.md");

  const oldVersion = readCargoVersion(cargoToml);
  const newVersion = bumpSemver(oldVersion, args.bump);
  const newTag = `v${newVersion}`;
  const sinceTag = latestSemverTag(rootDir);
  const commits = collectCommits(rootDir, sinceTag);
  const section = renderSection({
    newVersion,
    releaseDate: args.date,
    repo: args.repo,
    sinceTag,
    commits,
  });

  if (!args.dryRun) {
    writeCargoVersion(cargoToml, newVersion);
    updateCargoLock(rootDir, newVersion);
    updateChangelog(changelogPath, newVersion, section);
  }

  console.log(`OLD_VERSION=${oldVersion}`);
  console.log(`NEW_VERSION=${newVersion}`);
  console.log(`NEW_TAG=${newTag}`);
  if (args.dryRun) {
    console.log("--- CHANGELOG PREVIEW ---");
    console.log(section.trimEnd());
  }

  const githubOutput = process.env.GITHUB_OUTPUT;
  if (githubOutput) {
    fs.appendFileSync(
      githubOutput,
      `version=${newVersion}\ntag=${newTag}\n`,
      "utf8"
    );
  }
}

main();
