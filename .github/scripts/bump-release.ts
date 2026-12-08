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

interface CompatibilityMetadata {
  t3codeMin: string;
  t3codeTested: string;
  jcodeMin: string;
  jcodeTested: string;
  agyMin: string;
  agyTested: string;
}

export function readCompatibilityMetadata(cargoTomlPath: string): CompatibilityMetadata {
  const content = fs.readFileSync(cargoTomlPath, "utf8");
  let inSection = false;
  const values: Record<string, string> = {};
  for (const line of content.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (trimmed.startsWith("[") && trimmed.endsWith("]")) {
      inSection = trimmed === "[package.metadata.compatibility]";
      continue;
    }
    if (inSection) {
      const m = trimmed.match(/^([a-z0-9_]+)\s*=\s*"([^"]+)"\s*(?:#.*)?$/);
      if (m) values[m[1]] = m[2];
    }
  }
  const required = [
    "t3code_min",
    "t3code_tested",
    "jcode_min",
    "jcode_tested",
    "agy_min",
    "agy_tested",
  ] as const;
  for (const key of required) {
    if (!values[key]) {
      throw new Error(`Missing [package.metadata.compatibility].${key} in ${cargoTomlPath}`);
    }
  }
  return {
    t3codeMin: values.t3code_min,
    t3codeTested: values.t3code_tested,
    jcodeMin: values.jcode_min,
    jcodeTested: values.jcode_tested,
    agyMin: values.agy_min,
    agyTested: values.agy_tested,
  };
}

export function formatCompatibilitySection(meta: CompatibilityMetadata): string {
  return [
    "### Compatibility",
    "",
    `- **T3 Code**: \`>= ${meta.t3codeMin}\` (tested \`v${meta.t3codeTested}\`)`,
    `- **J-Code**: \`>= ${meta.jcodeMin}\` (tested \`v${meta.jcodeTested}\`)`,
    `- **Antigravity (\`agy\`)**: \`>= ${meta.agyMin}\` *(optional, tested \`${meta.agyTested}\`)*`,
  ].join("\n");
}

export function injectCompatibilityIntoChangelog(
  changelogPath: string,
  tag: string,
  meta: CompatibilityMetadata
): void {
  const content = fs.readFileSync(changelogPath, "utf8");
  const normalizedTag = tag.startsWith("v") ? tag : `v${tag}`;
  const headingPrefix = `## [${normalizedTag}]`;
  const lines = content.split(/\r?\n/);
  const headingIdx = lines.findIndex((line) => line.startsWith(headingPrefix));
  if (headingIdx === -1) {
    throw new Error(`Could not find heading '${headingPrefix}' in ${changelogPath}`);
  }
  const nextHeadingIdx = lines.findIndex(
    (line, idx) => idx > headingIdx && line.startsWith("## [")
  );
  const sectionEnd = nextHeadingIdx === -1 ? lines.length : nextHeadingIdx;
  if (lines.slice(headingIdx, sectionEnd).some((l) => l.trim() === "### Compatibility")) {
    return;
  }
  const compatLines = ["", ...formatCompatibilitySection(meta).split("\n")];
  const updated = [
    ...lines.slice(0, headingIdx + 1),
    ...compatLines,
    ...lines.slice(headingIdx + 1),
  ];
  const eol = content.includes("\r\n") ? "\r\n" : "\n";
  fs.writeFileSync(changelogPath, updated.join(eol), "utf8");
}

export function collapseRolledUpPrereleaseSections(content: string, tag: string): string {
  const normalizedTag = tag.startsWith("v") ? tag : `v${tag}`;
  if (normalizedTag.includes("-")) {
    return content;
  }

  const headingPrefix = `## [${normalizedTag}]`;
  const lines = content.split(/\r?\n/);
  const headingIdx = lines.findIndex((line) => line.startsWith(headingPrefix));
  if (headingIdx === -1) {
    throw new Error(`Could not find heading '${headingPrefix}' in changelog`);
  }

  const firstNextIdx = lines.findIndex(
    (line, idx) => idx > headingIdx && line.startsWith("## [")
  );
  if (firstNextIdx === -1) {
    return content;
  }

  const prereleaseHeadingRe = /^## \[(v?\d+\.\d+\.\d+-[^\]]+)\]/;
  const prereleaseTags: string[] = [];
  let keepFromIdx = firstNextIdx;
  while (keepFromIdx < lines.length) {
    const match = lines[keepFromIdx].match(prereleaseHeadingRe);
    if (!match) break;
    prereleaseTags.push(match[1]);
    const nextIdx = lines.findIndex(
      (line, idx) => idx > keepFromIdx && line.startsWith("## [")
    );
    keepFromIdx = nextIdx === -1 ? lines.length : nextIdx;
  }

  if (prereleaseTags.length === 0) {
    return content;
  }

  const demotedLines: string[] = [];
  for (let i = firstNextIdx; i < keepFromIdx; i++) {
    const line = lines[i];
    if (i > firstNextIdx && prereleaseHeadingRe.test(line) && demotedLines.at(-1) !== "") {
      demotedLines.push("");
    }
    demotedLines.push(line.replace(/^(#{2,5})(\s+)/, "$1#$2"));
  }
  while (demotedLines.length > 0 && demotedLines.at(-1) === "") {
    demotedLines.pop();
  }

  const summaryLabel =
    prereleaseTags.length === 1
      ? `Pre-release (${prereleaseTags[0]})`
      : `Pre-releases (${prereleaseTags.join(", ")})`;

  const before = lines.slice(0, firstNextIdx);
  while (before.length > 0 && before.at(-1) === "") {
    before.pop();
  }

  const detailsBlock = [
    "",
    "<details>",
    `<summary>${summaryLabel}</summary>`,
    "",
    ...demotedLines,
    "",
    "</details>",
    "",
  ];

  const eol = content.includes("\r\n") ? "\r\n" : "\n";
  const updated = [...before, ...detailsBlock, ...lines.slice(keepFromIdx)];
  return updated.join(eol);
}

export function collapseRolledUpPrereleasesInFile(changelogPath: string, tag: string): void {
  const content = fs.readFileSync(changelogPath, "utf8");
  const updated = collapseRolledUpPrereleaseSections(content, tag);
  if (updated !== content) {
    fs.writeFileSync(changelogPath, updated, "utf8");
  }
}

interface ParsedArgs {
  bump?: BumpKind;
  channel: ReleaseChannel;
  dryRun: boolean;
  injectCompat?: string;
  collapsePrereleases?: string;
  printCompat: boolean;
  tag?: string;
}

function parseArgs(argv: string[]): ParsedArgs {
  let bumpRaw: string | undefined;
  let channelRaw = "stable";
  let dryRun = false;
  let injectCompat: string | undefined;
  let collapsePrereleases: string | undefined;
  let printCompat = false;
  let tag: string | undefined;

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--dry-run") {
      dryRun = true;
    } else if (arg === "--print-compat") {
      printCompat = true;
    } else if (arg === "--inject-compat" && argv[i + 1]) {
      injectCompat = argv[++i];
    } else if (arg.startsWith("--inject-compat=")) {
      injectCompat = arg.slice("--inject-compat=".length);
    } else if (arg === "--collapse-prereleases" && argv[i + 1]) {
      collapsePrereleases = argv[++i];
    } else if (arg.startsWith("--collapse-prereleases=")) {
      collapsePrereleases = arg.slice("--collapse-prereleases=".length);
    } else if (arg === "--tag" && argv[i + 1]) {
      tag = argv[++i];
    } else if (arg.startsWith("--tag=")) {
      tag = arg.slice("--tag=".length);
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
        "Usage: bun .github/scripts/bump-release.ts --bump <patch|minor|major> [--channel <stable|beta>] [--dry-run] | --inject-compat <CHANGELOG.md> --tag <vX.Y.Z> | --collapse-prereleases <CHANGELOG.md> --tag <vX.Y.Z> | --print-compat"
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }

  if (printCompat) {
    return { channel: "stable", dryRun, printCompat };
  }
  if (injectCompat) {
    if (!tag) {
      throw new Error("--inject-compat requires --tag <vX.Y.Z>");
    }
    return { channel: "stable", dryRun, injectCompat, printCompat, tag };
  }
  if (collapsePrereleases) {
    if (!tag) {
      throw new Error("--collapse-prereleases requires --tag <vX.Y.Z>");
    }
    return { channel: "stable", dryRun, collapsePrereleases, printCompat, tag };
  }

  if (bumpRaw !== "patch" && bumpRaw !== "minor" && bumpRaw !== "major") {
    throw new Error(`--bump must be patch | minor | major (got: ${bumpRaw ?? "missing"})`);
  }
  if (channelRaw !== "stable" && channelRaw !== "beta") {
    throw new Error(`--channel must be stable | beta (got: ${channelRaw})`);
  }

  return { bump: bumpRaw, channel: channelRaw, dryRun, printCompat };
}

function main(): void {
  const args = parseArgs(process.argv.slice(2));
  const scriptDir = path.dirname(fileURLToPath(import.meta.url));
  const rootDir = path.resolve(scriptDir, "..", "..");
  const cargoToml = path.join(rootDir, "Cargo.toml");

  if (args.printCompat) {
    const meta = readCompatibilityMetadata(cargoToml);
    console.log(formatCompatibilitySection(meta));
    return;
  }
  if (args.injectCompat && args.tag) {
    const meta = readCompatibilityMetadata(cargoToml);
    injectCompatibilityIntoChangelog(path.resolve(rootDir, args.injectCompat), args.tag, meta);
    return;
  }
  if (args.collapsePrereleases && args.tag) {
    collapseRolledUpPrereleasesInFile(path.resolve(rootDir, args.collapsePrereleases), args.tag);
    return;
  }

  const oldVersion = readCargoVersion(cargoToml);
  const newVersion = bumpSemver(oldVersion, args.bump!, args.channel);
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
