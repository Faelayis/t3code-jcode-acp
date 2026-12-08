import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

type BumpKind = "patch" | "minor" | "major";
type ReleaseChannel = "stable" | "beta";

const PKG_NAME = "t3code-jcode-acp";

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

interface ParsedSemver {
  major: number;
  minor: number;
  patch: number;
  prerelease?: string;
}

function parseSemver(version: string): ParsedSemver {
  const withoutBuild = version.split("+", 1)[0];
  const dashIdx = withoutBuild.indexOf("-");
  const base = dashIdx === -1 ? withoutBuild : withoutBuild.slice(0, dashIdx);
  const prerelease = dashIdx === -1 ? undefined : withoutBuild.slice(dashIdx + 1);
  const parts = base.split(".");
  if (parts.length !== 3 || !parts.every((p) => /^\d+$/.test(p))) {
    throw new Error(`Unsupported Cargo version format: ${version}`);
  }
  const [major, minor, patch] = parts.map((p) => Number.parseInt(p, 10));
  return { major, minor, patch, prerelease };
}

function nextBetaNumber(prerelease: string | undefined): number {
  if (!prerelease) return 1;
  const m = prerelease.match(/^beta\.(\d+)$/);
  return m ? Number.parseInt(m[1], 10) + 1 : 1;
}

export function bumpSemver(
  current: string,
  kind: BumpKind,
  channel: ReleaseChannel = "stable"
): string {
  const { major, minor, patch, prerelease } = parseSemver(current);

  if (channel === "stable") {
    if (prerelease) {
      // Graduate an existing prerelease when the requested bump stays on or below
      // the current prerelease target; otherwise advance to the higher target.
      if (kind === "patch") return `${major}.${minor}.${patch}`;
      if (kind === "minor") {
        return patch === 0 ? `${major}.${minor}.0` : `${major}.${minor + 1}.0`;
      }
      return minor === 0 && patch === 0 ? `${major}.0.0` : `${major + 1}.0.0`;
    }
    if (kind === "patch") return `${major}.${minor}.${patch + 1}`;
    if (kind === "minor") return `${major}.${minor + 1}.0`;
    return `${major + 1}.0.0`;
  }

  // channel === "beta"
  if (prerelease) {
    if (kind === "patch") {
      return `${major}.${minor}.${patch}-beta.${nextBetaNumber(prerelease)}`;
    }
    if (kind === "minor") {
      return patch === 0
        ? `${major}.${minor}.0-beta.${nextBetaNumber(prerelease)}`
        : `${major}.${minor + 1}.0-beta.1`;
    }
    return minor === 0 && patch === 0
      ? `${major}.0.0-beta.${nextBetaNumber(prerelease)}`
      : `${major + 1}.0.0-beta.1`;
  }

  if (kind === "patch") return `${major}.${minor}.${patch + 1}-beta.1`;
  if (kind === "minor") return `${major}.${minor + 1}.0-beta.1`;
  return `${major + 1}.0.0-beta.1`;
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

interface ParsedArgs {
  bump: BumpKind;
  channel: ReleaseChannel;
  dryRun: boolean;
}

function parseArgs(argv: string[]): ParsedArgs {
  let bumpRaw: string | undefined;
  let channelRaw = "stable";
  let dryRun = false;

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--dry-run") {
      dryRun = true;
    } else if (arg === "--bump" && argv[i + 1]) {
      bumpRaw = argv[++i];
    } else if (arg.startsWith("--bump=")) {
      bumpRaw = arg.slice("--bump=".length);
    } else if (arg === "--channel" && argv[i + 1]) {
      channelRaw = argv[++i];
    } else if (arg.startsWith("--channel=")) {
      channelRaw = arg.slice("--channel=".length);
    } else if (arg === "--help" || arg === "-h") {
      console.log(
        "Usage: bun .github/scripts/bump-release.ts --bump <patch|minor|major> [--channel <stable|beta>] [--dry-run]"
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }

  if (bumpRaw !== "patch" && bumpRaw !== "minor" && bumpRaw !== "major") {
    throw new Error(`--bump must be patch | minor | major (got: ${bumpRaw ?? "missing"})`);
  }
  if (channelRaw !== "stable" && channelRaw !== "beta") {
    throw new Error(`--channel must be stable | beta (got: ${channelRaw})`);
  }

  return { bump: bumpRaw, channel: channelRaw, dryRun };
}

function main(): void {
  const args = parseArgs(process.argv.slice(2));
  const scriptDir = path.dirname(fileURLToPath(import.meta.url));
  const rootDir = path.resolve(scriptDir, "..", "..");
  const cargoToml = path.join(rootDir, "Cargo.toml");

  const oldVersion = readCargoVersion(cargoToml);
  const newVersion = bumpSemver(oldVersion, args.bump, args.channel);
  const newTag = `v${newVersion}`;
  const prerelease = newVersion.includes("-");
  const npmTag = prerelease ? args.channel : "latest";

  if (!args.dryRun) {
    writeCargoVersion(cargoToml, newVersion);
    updateCargoLock(rootDir, newVersion);
  }

  console.log(`OLD_VERSION=${oldVersion}`);
  console.log(`NEW_VERSION=${newVersion}`);
  console.log(`NEW_TAG=${newTag}`);
  console.log(`PRERELEASE=${prerelease}`);
  console.log(`NPM_TAG=${npmTag}`);

  const githubOutput = process.env.GITHUB_OUTPUT;
  if (githubOutput) {
    fs.appendFileSync(
      githubOutput,
      `version=${newVersion}\ntag=${newTag}\nprerelease=${prerelease}\nnpm_tag=${npmTag}\n`,
      "utf8"
    );
  }
}

if (import.meta.main) {
  main();
}
