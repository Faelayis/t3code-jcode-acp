# Changelog

All notable changes to `t3code-jcode-acp` are documented in this file.

## [v0.7.0] - 2026-12-30

### Compatibility

- **T3 Code**: `>= 0.1.14` (tested `v0.1.18`)
- **J-Code**: `>= 1.4.0` (tested `v1.12.0`)
- **Antigravity (`agy`)**: `>= 1.5.22` *(optional, tested `1.6.6`)*

### Features

- [`d0a1c75`](https://github.com/Faelayis/t3code-jcode-acp/commit/d0a1c75ef63ba8bc346dbf98d2cc403cf6147aca) Add v0.1.18 and v1.12.0 upstream ref submodules (@Faelayis)

### Fixes

- [`8191b0b`](https://github.com/Faelayis/t3code-jcode-acp/commit/8191b0b91c5d896b33b38f22db300d431e3adefa) Fix ACP duplicate events, plan oscillation, and hot-path overhead (@Faelayis)
- [`7cd91ff`](https://github.com/Faelayis/t3code-jcode-acp/commit/7cd91ff0cf7609f94608ca4e57ede82bf8b6366f) Fix experiment gating, ASAR bounds, and server.asar patching (@Faelayis)

### Changed

- [`cdabd23`](https://github.com/Faelayis/t3code-jcode-acp/commit/cdabd238aeca0d448f0644b354241e3db9a63c05) Update upstream refs and agy 1.6.4 compatibility (@Faelayis)

### Documentation

- [`c8f6cf5`](https://github.com/Faelayis/t3code-jcode-acp/commit/c8f6cf5dfae8c93de71dd84acc34d2b9484df595) Update README and docs for v0.1.18, v1.12.0, and agy-shim parity (@Faelayis)

### Maintenance

- [`3eae61b`](https://github.com/Faelayis/t3code-jcode-acp/commit/3eae61b64bd6a8a27c1f91d17fa5a901481e75db) Harden MCP bridge concurrency, SSE decoding, and agy-shim isolation (@Faelayis)
- [`3aa6fac`](https://github.com/Faelayis/t3code-jcode-acp/commit/3aa6fac9fbc14761a1a1da27326a7ca222c41d80) Harden updater checksums and persist live quota caches (@Faelayis)
- [`1f8f272`](https://github.com/Faelayis/t3code-jcode-acp/commit/1f8f2723706436009ecefd454f040cf289494a2a) Harden MCP session re-initialization (@Faelayis)

**Full Changelog**: [`v0.6.0...v0.7.0`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.6.0...v0.7.0)
## [v0.6.0] - 2026-12-23

### Compatibility

- **T3 Code**: `>= 0.1.14` (tested `v0.1.17`)
- **J-Code**: `>= 1.4.0` (tested `v1.11.8`)
- **Antigravity (`agy`)**: `>= 1.5.22` *(optional, tested `1.6.2`)*

### Features

- [`dea5323`](https://github.com/Faelayis/t3code-jcode-acp/commit/dea53238f5a6cdee170ca40786af4e962c777694) Add MCP 2026-07-28 routing headers and Antigravity eager MCP (@Faelayis)
- [`02e1834`](https://github.com/Faelayis/t3code-jcode-acp/commit/02e18340d634edc0698010498524933c0bc7ab23) Support T3 0.1.17+ split-chunk server.asar patching (@Faelayis)

### Changed

- [`181ad5c`](https://github.com/Faelayis/t3code-jcode-acp/commit/181ad5c54243aa80df93e33712c59a70e678eebd) Update upstream refs and add milestone release submodules (@Faelayis)
- [`1ad236b`](https://github.com/Faelayis/t3code-jcode-acp/commit/1ad236bb701301b8841e7c9920df38b196618c59) Update upstream compatibility bounds and uncap models on T3 0.1.18+ (@Faelayis)

### Documentation

- [`5f9dfbb`](https://github.com/Faelayis/t3code-jcode-acp/commit/5f9dfbb567cbf765135805badbea4a478ba8730b) Update README and docs for T3 0.1.17+/0.1.18 and J-Code 1.11.8 (@Faelayis)

### Maintenance

- [`8d67aa3`](https://github.com/Faelayis/t3code-jcode-acp/commit/8d67aa3821ee7a572baca25e7fb028af314659c4) Gate unpatched experiment boot actions on explicit flag or env (@Faelayis)

**Full Changelog**: [`v0.5.1...v0.6.0`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.5.1...v0.6.0)
## [v0.5.1] - 2026-12-11

### Compatibility

- **T3 Code**: `>= 0.1.14` (tested `v0.1.15`)
- **J-Code**: `>= 1.4.0` (tested `v1.5.0`)
- **Antigravity (`agy`)**: `>= 1.5.22` *(optional, tested `1.5.25`)*

### Maintenance

- [`680d0ec`](https://github.com/Faelayis/t3code-jcode-acp/commit/680d0ec00f0e344bb756fa394070277418affe60) Heal mismatched provider route on session load (@Faelayis)

**Full Changelog**: [`v0.5.0...v0.5.1`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.5.0...v0.5.1)
## [v0.5.0] - 2026-12-11

### Compatibility

- **T3 Code**: `>= 0.1.14` (tested `v0.1.15`)
- **J-Code**: `>= 1.4.0` (tested `v1.5.0`)
- **Antigravity (`agy`)**: `>= 1.5.22` *(optional, tested `1.5.25`)*

### Features

- [`926415a`](https://github.com/Faelayis/t3code-jcode-acp/commit/926415a8bb5b186d9f1f9d19190104383354ff71) Support 0.1.16 ChatView account scope and update ref submodules (@Faelayis)
- [`64e49f6`](https://github.com/Faelayis/t3code-jcode-acp/commit/64e49f6f91568b77429b46949c6c3807ffd19e6a) Add selectable token footer styles with /tokens preview (@Faelayis)

### Fixes

- [`2714c83`](https://github.com/Faelayis/t3code-jcode-acp/commit/2714c830e90eb06b7fe669ba39679fc92b804eb9) Fix Antigravity token usage, context footer and post-compaction context (@Faelayis)

### Maintenance

- [`011ebbc`](https://github.com/Faelayis/t3code-jcode-acp/commit/011ebbc6db2b92cff5b82fa5135e7af14bc2a40d) Persist /tokens preference globally with write error reporting (@Faelayis)
- [`e7f7399`](https://github.com/Faelayis/t3code-jcode-acp/commit/e7f73996caf2c17a8466625bafe3d6601fa2332e) Render token footer previews with T3 HTML (@Faelayis)
- [`6163f2b`](https://github.com/Faelayis/t3code-jcode-acp/commit/6163f2bd65b72a08c88b14f3990aead713dd3935) Preserve account model families across fallback and refresh (@Faelayis)

**Full Changelog**: [`v0.4.9...v0.5.0`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.4.9...v0.5.0)
## [v0.4.9] - 2026-12-10

### Compatibility

- **T3 Code**: `>= 0.1.14` (tested `v0.1.15`)
- **J-Code**: `>= 1.4.0` (tested `v1.5.0`)
- **Antigravity (`agy`)**: `>= 1.5.22` *(optional, tested `1.5.25`)*

### Maintenance

- [`49e659c`](https://github.com/Faelayis/t3code-jcode-acp/commit/49e659cd97a16dc812531be2c77e7288a82986f7) Validate patched JavaScript syntax (@Faelayis)
- [`7eb7ce9`](https://github.com/Faelayis/t3code-jcode-acp/commit/7eb7ce95dae4af55a760e269d0563bf8aadd812d) Preserve Gemini names and hide grouped provider labels (@Faelayis)

**Full Changelog**: [`v0.4.8...v0.4.9`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.4.8...v0.4.9)
## [v0.4.8] - 2026-12-09

### Compatibility

- **T3 Code**: `>= 0.1.14` (tested `v0.1.15`)
- **J-Code**: `>= 1.4.0` (tested `v1.5.0`)
- **Antigravity (`agy`)**: `>= 1.5.22` *(optional, tested `1.5.25`)*

### Maintenance

- [`3940a97`](https://github.com/Faelayis/t3code-jcode-acp/commit/3940a973b1cb2dac2b6a5e1f1ba3aefdf26654dc) Preserve subproviders across accepted catalog refreshes (@Faelayis)

**Full Changelog**: [`v0.4.7...v0.4.8`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.4.7...v0.4.8)
## [v0.4.7] - 2026-12-09

### Compatibility

- **T3 Code**: `>= 0.1.14` (tested `v0.1.15`)
- **J-Code**: `>= 1.4.0` (tested `v1.5.0`)
- **Antigravity (`agy`)**: `>= 1.5.22` *(optional, tested `1.5.25`)*

### Maintenance

- [`32ff44f`](https://github.com/Faelayis/t3code-jcode-acp/commit/32ff44f4f790d335d7e44af039de62d7c57156e2) Report T3 argument experiments in doctor (@Faelayis)

**Full Changelog**: [`v0.4.6...v0.4.7`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.4.6...v0.4.7)
## [v0.4.6] - 2026-12-09

### Compatibility

- **T3 Code**: `>= 0.1.14` (tested `v0.1.15`)
- **J-Code**: `>= 1.4.0` (tested `v1.5.0`)
- **Antigravity (`agy`)**: `>= 1.5.22` *(optional, tested `1.5.25`)*

### Documentation

- [`10cd7b7`](https://github.com/Faelayis/t3code-jcode-acp/commit/10cd7b7ad45209dda6914f5d2e92cd629a627414) Document sidebar quota panel provider support (@Faelayis)

### Maintenance

- [`650680d`](https://github.com/Faelayis/t3code-jcode-acp/commit/650680d67565db2a5f2f48725652ff907b6c174a) Scope models and pooled usage limits in T3 runtime patches (@Faelayis)
- [`afab0fa`](https://github.com/Faelayis/t3code-jcode-acp/commit/afab0fac3ad3da0270bc1d3a3ec27b4e4982642b) Scope quota windows by model family and add per-account snapshots (@Faelayis)

**Full Changelog**: [`v0.4.5...v0.4.6`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.4.5...v0.4.6)
## [v0.4.5] - 2026-12-09

### Compatibility

- **T3 Code**: `>= 0.1.14` (tested `v0.1.15`)
- **J-Code**: `>= 1.4.0` (tested `v1.5.0`)
- **Antigravity (`agy`)**: `>= 1.5.22` *(optional, tested `1.5.25`)*

### Maintenance

- Maintenance and updates.

**Full Changelog**: [`v0.4.4...v0.4.5`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.4.4...v0.4.5)
## [v0.4.4] - 2026-12-09

### Compatibility

- **T3 Code**: `>= 0.1.14` (tested `v0.1.15`)
- **J-Code**: `>= 1.4.0` (tested `v1.5.0`)
- **Antigravity (`agy`)**: `>= 1.5.22` *(optional, tested `1.5.25`)*

### Maintenance

- [`ffa0b2a`](https://github.com/Faelayis/t3code-jcode-acp/commit/ffa0b2a98862aeae7640e44c02661149657f2c4b) Filter models and quota by active account (@Faelayis)

**Full Changelog**: [`v0.4.3...v0.4.4`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.4.3...v0.4.4)
## [v0.4.3] - 2026-12-09

### Compatibility

- **T3 Code**: `>= 0.1.14` (tested `v0.1.15`)
- **J-Code**: `>= 1.4.0` (tested `v1.5.0`)
- **Antigravity (`agy`)**: `>= 1.5.22` *(optional, tested `1.5.25`)*

### Features

- [`25018b4`](https://github.com/Faelayis/t3code-jcode-acp/commit/25018b4ac411cdff54a908409595ade8b708d379) Support T3 Provider update checks and isolate restart override (@Faelayis)

**Full Changelog**: [`v0.4.2...v0.4.3`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.4.2...v0.4.3)
## [v0.4.2] - 2026-12-09

### Compatibility

- **T3 Code**: `>= 0.1.14` (tested `v0.1.15`)
- **J-Code**: `>= 1.4.0` (tested `v1.5.0`)
- **Antigravity (`agy`)**: `>= 1.5.22` *(optional, tested `1.5.25`)*

### Changed

- [`e1b1255`](https://github.com/Faelayis/t3code-jcode-acp/commit/e1b1255af783ea0c3939353f66d4bf007639ad4f) Improve ACP provider recovery and child exit handling (@Faelayis)
- [`fc2475c`](https://github.com/Faelayis/t3code-jcode-acp/commit/fc2475cfec0644761b98d1d24a03daad65a2c470) Improve Antigravity ACP recovery, context guard, and usage telemetry (@Faelayis)

### Maintenance

- [`57a7851`](https://github.com/Faelayis/t3code-jcode-acp/commit/57a7851a8cb6b2e1e2929502dcb404bc052a1f01) Relaunch T3 Code outside its Windows job object (@Faelayis)
- [`65cc0c0`](https://github.com/Faelayis/t3code-jcode-acp/commit/65cc0c078cfe94bdb2b17fc15ce14b0b64d033fa) Find agent message chunks in ACP response (@Faelayis)

**Full Changelog**: [`v0.4.1...v0.4.2`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.4.1...v0.4.2)
## [v0.4.1] - 2026-12-09

### Compatibility

- **T3 Code**: `>= 0.1.14` (tested `v0.1.15`)
- **J-Code**: `>= 1.4.0` (tested `v1.5.0`)
- **Antigravity (`agy`)**: `>= 1.5.22` *(optional, tested `1.5.25`)*

### Maintenance

- [`971032a`](https://github.com/Faelayis/t3code-jcode-acp/commit/971032a50011ee9b9e11aac7097cb7203b80402d) Ignore agy ACP ports in T3 discovery (@Faelayis)

**Full Changelog**: [`v0.4.0...v0.4.1`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.4.0...v0.4.1)
## [v0.4.0] - 2026-12-08

### Compatibility

- **T3 Code**: `>= 0.1.14` (tested `v0.1.15`)
- **J-Code**: `>= 1.4.0` (tested `v1.5.0`)
- **Antigravity (`agy`)**: `>= 1.5.22` *(optional, tested `1.5.25`)*

### Maintenance

- [`1ab969c`](https://github.com/Faelayis/t3code-jcode-acp/commit/1ab969c043558586f9994962ac4fe5641ca268a1) Roll Up Prerelease Changelog Sections on Stable Releases (@Faelayis)

**Full Changelog**: [`v0.3.1...v0.4.0`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.3.1...v0.4.0)

<details>
<summary>Pre-releases (v0.4.0-beta.3, v0.4.0-beta.2, v0.4.0-beta.1)</summary>

### [v0.4.0-beta.3] - 2026-12-08

#### Compatibility

- **T3 Code**: `>= 0.1.14` (tested `v0.1.15`)
- **J-Code**: `>= 1.4.0` (tested `v1.5.0`)
- **Antigravity (`agy`)**: `>= 1.5.22` *(optional, tested `1.5.25`)*

#### Features

- [`41cc7a7`](https://github.com/Faelayis/t3code-jcode-acp/commit/41cc7a7b18f226ca48a82aa1ec4d37af1a09204c) Add opt-in automatic T3 restart for experiments (@Faelayis)

#### Maintenance

- [`71c5e47`](https://github.com/Faelayis/t3code-jcode-acp/commit/71c5e47f5474452caae58bd152a7e877b4ced834) Avoid ETXTBSY in parallel agy-shim tests (@Faelayis)

**Full Changelog**: [`v0.4.0-beta.2...v0.4.0-beta.3`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.4.0-beta.2...v0.4.0-beta.3)

### [v0.4.0-beta.2] - 2026-12-08

#### Compatibility

- **T3 Code**: `>= 0.1.14` (tested `v0.1.15`)
- **J-Code**: `>= 1.4.0` (tested `v1.5.0`)
- **Antigravity (`agy`)**: `>= 1.5.22` *(optional, tested `1.5.25`)*

#### Features

- [`d1b36f5`](https://github.com/Faelayis/t3code-jcode-acp/commit/d1b36f5d886ee028ca544f90e4ce31168e73ad9b) Add versioned upstream refs, release compatibility notes, and compat profiles (@Faelayis)

#### Fixes

- [`95e40fc`](https://github.com/Faelayis/t3code-jcode-acp/commit/95e40fc336e61c29cbf2885adede26be0075cc57) Handle MCP initialize inline before dispatching follow-up RPCs (@Faelayis)
- [`3fa4097`](https://github.com/Faelayis/t3code-jcode-acp/commit/3fa40972b14feac56c570d73e50bb22e2b910bcf) Fix Windows clippy warning, CI matrix/paths, and IPC/SEA docs (@Faelayis)

#### Maintenance

- [`4acd076`](https://github.com/Faelayis/t3code-jcode-acp/commit/4acd076eff3b2d9b68982827bc58c53b5660ed7e) Wait for initialize response in ask_question bridge test (@Faelayis)
- [`70bdef0`](https://github.com/Faelayis/t3code-jcode-acp/commit/70bdef0c29ada423d8d07ea985d584cb6451648a) Use Unix sockets for internal proxy IPC (@Faelayis)
- [`7447730`](https://github.com/Faelayis/t3code-jcode-acp/commit/7447730f58c86aa805eb2b0d995826e81ce1bda8) Reject unsupported T3 versions when patching standalone binaries (@Faelayis)
- [`e120093`](https://github.com/Faelayis/t3code-jcode-acp/commit/e120093d6bfc18aeba00cf79320f2f9e8e70fda4) Organize compat specs into per-version modules (@Faelayis)
- [`cdf4ea3`](https://github.com/Faelayis/t3code-jcode-acp/commit/cdf4ea35312e8667a07cdc4cf57ac78458066d4a) Patch standalone T3 SEA runtimes for experiments (@Faelayis)
- [`ceab837`](https://github.com/Faelayis/t3code-jcode-acp/commit/ceab837de28549fd8fda476169b00f1775fb272f) Restart T3 Code before patching and support all channels (@Faelayis)
- [`090fd9d`](https://github.com/Faelayis/t3code-jcode-acp/commit/090fd9d353d04b2ca611059864a62720f6995fbc) Avoid artifact download race in release host job (@Faelayis)

**Full Changelog**: [`v0.4.0-beta.1...v0.4.0-beta.2`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.4.0-beta.1...v0.4.0-beta.2)

### [v0.4.0-beta.1] - 2026-12-08

#### Features

- [`95ae1d7`](https://github.com/Faelayis/t3code-jcode-acp/commit/95ae1d70da73a9405b67eeccaef81479d35c0442) Add beta release channels and prerelease updates (@Faelayis)
- [`eb8113c`](https://github.com/Faelayis/t3code-jcode-acp/commit/eb8113c05cc1f90d3cf544b67d3aa203d8911908) Add experiment restart prompts and T3 restart support (@Faelayis)
- [`42370d0`](https://github.com/Faelayis/t3code-jcode-acp/commit/42370d03079914e33fd3844c002904b715722e68) Add per-workspace project skill isolation for experiments and update docs (@Faelayis)
- [`730068c`](https://github.com/Faelayis/t3code-jcode-acp/commit/730068cab8c903cac16609161cfaadb9552dc6f0) Add opt-in experiments with quota sidebar panel support (@Faelayis)

#### Changed

- [`ee21fdd`](https://github.com/Faelayis/t3code-jcode-acp/commit/ee21fddcd466b98004ed77e871e1509421710584) Remove zero-token phrasing from docs and tests and document concise-copy rule (@Faelayis)

#### Maintenance

- [`fbb6dba`](https://github.com/Faelayis/t3code-jcode-acp/commit/fbb6dba545c5e8b235af1dc448bd9dfaa7528436) Cache cargo-dist and Rust build artifacts (@Faelayis)
- [`7b9d5e4`](https://github.com/Faelayis/t3code-jcode-acp/commit/7b9d5e46762a051469b16a0eac04d73d46ce00a1) Gate experiments UI behind opt-in and document default-behavior invariant (@Faelayis)
- [`d8913e2`](https://github.com/Faelayis/t3code-jcode-acp/commit/d8913e23217e36b4031152bb7e0b522c258fccb1) Isolate non-experiment patches, fix session/load skill sync, and add memo-safe model icons (@Faelayis)

**Full Changelog**: [`v0.3.1...v0.4.0-beta.1`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.3.1...v0.4.0-beta.1)

</details>

## [v0.3.1] - 2026-12-08

### Features

- [`7735935`](https://github.com/Faelayis/t3code-jcode-acp/commit/773593515c59f87e712c26da1436ef241def724b) Add Antigravity swarm roster labels and live daemon todos sync (@Faelayis)

### Documentation

- [`61edb2d`](https://github.com/Faelayis/t3code-jcode-acp/commit/61edb2d2d52cea7efc1c00ffefbe350ee38cdeaf) Update README and compatibility docs for swarm and extended telemetry (@Faelayis)

**Full Changelog**: [`v0.3.0...v0.3.1`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.3.0...v0.3.1)
## [v0.3.0] - 2026-12-07

### Features

- [`6d26918`](https://github.com/Faelayis/t3code-jcode-acp/commit/6d2691831ff66060882cea10749cc1d866c6938b) Add interactive T3 Code elicitation relay and ask_question tool (@Faelayis)

### Documentation

- [`802c3f3`](https://github.com/Faelayis/t3code-jcode-acp/commit/802c3f3533db2ce71b704ff71f67b8d512ef7391) Update README and compatibility docs for sideband streaming and elicitation (@Faelayis)
- [`44088c3`](https://github.com/Faelayis/t3code-jcode-acp/commit/44088c37c995ee56e291906bab9657ca47236c36) Add feature compatibility guide and update README (@Faelayis)

### Maintenance

- [`c3b2443`](https://github.com/Faelayis/t3code-jcode-acp/commit/c3b24434a5d2272382b7a8d97d91851c82e5c4b8) Map J-Code swarm status and plan events to isolated ACP plan slots (@Faelayis)
- [`b5146a1`](https://github.com/Faelayis/t3code-jcode-acp/commit/b5146a12ac3a09e8b102507374bff020122c43dd) Enable extended J-Code ACP profile and KV cache telemetry (@Faelayis)
- [`0987db6`](https://github.com/Faelayis/t3code-jcode-acp/commit/0987db6ac2ec8da829d78f3a5f4a23c567262853) Stream Antigravity sideband updates and turn token footers (@Faelayis)
- [`76df5be`](https://github.com/Faelayis/t3code-jcode-acp/commit/76df5be52a04e6cdef4af37863fdcd3bb3af9159) Persist per-session Antigravity accounts and recover stale session loads (@Faelayis)
- [`08edc3b`](https://github.com/Faelayis/t3code-jcode-acp/commit/08edc3b0451dc2e44cb4661e7cc267be546d41fd) Use superscript links for README compatibility notes (@Faelayis)
- [`a638ee4`](https://github.com/Faelayis/t3code-jcode-acp/commit/a638ee4fcf10f95f4c19c0deec5716ea6a8b6855) Move README compatibility notes to docs and tighten table (@Faelayis)

**Full Changelog**: [`v0.2.1...v0.3.0`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.2.1...v0.3.0)
## [v0.2.1] - 2026-12-07

### Documentation

- [`36660ff`](https://github.com/Faelayis/t3code-jcode-acp/commit/36660ff809746e06f5f27edef963553d787d59f2) Update README links, multi-provider overview, and npm packaging (@Faelayis)

### Maintenance

- [`a036b6e`](https://github.com/Faelayis/t3code-jcode-acp/commit/a036b6e6f18cf0655612fcd16af021a80e436f22) Defer release commit and tag until publish succeeds (@Faelayis)
- [`c9faac5`](https://github.com/Faelayis/t3code-jcode-acp/commit/c9faac5b3023b417387e247848e5bcad7e4fec05) Split documentation into docs guides (@Faelayis)
- [`5b19ddc`](https://github.com/Faelayis/t3code-jcode-acp/commit/5b19ddcb454c1439aa5cf3603dae260cd21f3aa5) Retry Pages deploy after artifact propagation (@Faelayis)

**Full Changelog**: [`v0.2.0...v0.2.1`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.2.0...v0.2.1)
## [v0.2.0] - 2026-12-07

### Features

- [`e0a8695`](https://github.com/Faelayis/t3code-jcode-acp/commit/e0a8695dd11572c97da62bb225f0a9ce38088a68) Add uninstall scripts and hidden short URL aliases (@Faelayis)

### Fixes

- [`d56f42d`](https://github.com/Faelayis/t3code-jcode-acp/commit/d56f42da6273dbfee072285be3a972a33fe9f85c) Fix tilde backslash path assertion on POSIX (@Faelayis)

### Changed

- [`a891ac0`](https://github.com/Faelayis/t3code-jcode-acp/commit/a891ac0e7d3ef7b4dfaa50fff1e7dc6027709f3a) Remove accountSource setting and unify account discovery (@Faelayis)

### Documentation

- [`8d0c930`](https://github.com/Faelayis/t3code-jcode-acp/commit/8d0c93000f61381dd46edd8b71761101d859a5a9) Add animated T3 Code model picker demo to README (@Faelayis)
- [`ad47561`](https://github.com/Faelayis/t3code-jcode-acp/commit/ad475610f412f74a318f08e83b8e8c40b2be55b7) Add auto-setup short installers and expand README package managers (@Faelayis)

### Maintenance

- [`3762a7a`](https://github.com/Faelayis/t3code-jcode-acp/commit/3762a7a86bdfc2a18036657133b319d21f5e6d5f) Match OAuth Auto or Default menu option to J-Code pool failover (@Faelayis)
- [`44a6575`](https://github.com/Faelayis/t3code-jcode-acp/commit/44a6575b2565c66d3a2d06dfedc5b6b5330816c5) Fallback default model to highest-ranked provider (@Faelayis)
- [`f6f95ef`](https://github.com/Faelayis/t3code-jcode-acp/commit/f6f95ef12bd846d95bfaf12caf2f3a4fe18a021d) Use Jcode display name, sort by model name, and add OAuth account menu (@Faelayis)
- [`ee105ff`](https://github.com/Faelayis/t3code-jcode-acp/commit/ee105ff8fbb77a97b1946f8989cecca8b25fdbcb) Align with upstream refs, add PR tests, and document src modules (@Faelayis)

**Full Changelog**: [`v0.1.2...v0.2.0`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.1.2...v0.2.0)
## [v0.1.2] - 2026-12-07

### Maintenance

- [`9252d74`](https://github.com/Faelayis/t3code-jcode-acp/commit/9252d7410fa2169e9819c3fadfecea3f1cc43a8a) Trim non-npm sections from published npm README (@Faelayis)
- [`038f86d`](https://github.com/Faelayis/t3code-jcode-acp/commit/038f86df95cbf3e5ddf4688b4251308a3b493be7) Use v-prefixed release notes and npm OIDC (@Faelayis)
- [`285bca2`](https://github.com/Faelayis/t3code-jcode-acp/commit/285bca200727198e6e7048c0e520ea763beea30a) Publish release installers via GitHub Pages (@Faelayis)

**Full Changelog**: [`v0.1.1...v0.1.2`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.1.1...v0.1.2)
## [v0.1.1] - 2026-12-07

### Features

- [`ac01e75`](https://github.com/Faelayis/t3code-jcode-acp/commit/ac01e7573703a632380963fce22c16857fd2447d) Add git-cliff changelog pipeline and compatibility matrix (@Faelayis)
- [`803a8ae`](https://github.com/Faelayis/t3code-jcode-acp/commit/803a8ae3ea91868302f01d9d84a2105b8f7184a9) Add optional t3code and jcode reference submodules (@Faelayis)
- [`8d3ca32`](https://github.com/Faelayis/t3code-jcode-acp/commit/8d3ca327be84bb75bbf7ee3caacc694c9d40b882) Add release dispatch workflow, GitHub Packages, changelog, and harness benchmark (@Faelayis)
- [`9e42465`](https://github.com/Faelayis/t3code-jcode-acp/commit/9e42465ee7444f62a9eee4e9e776d4914204b30e) Add npm publish config and curl/irm install scripts (@Faelayis)

### Changed

- [`924c96e`](https://github.com/Faelayis/t3code-jcode-acp/commit/924c96e6e2a4eb2220a6a107337a0ffc374c5281) Clean up repository root layout (@Faelayis)

**Full Changelog**: [`v0.1.0...v0.1.1`](https://github.com/Faelayis/t3code-jcode-acp/compare/v0.1.0...v0.1.1)

## [v0.1.0] - 2026-12-07

### Features

- [`9f8ed92`](https://github.com/Faelayis/t3code-jcode-acp/commit/9f8ed92cf5182cdb716b215b21dca372d1195a8a) Native Rust multi-call binary (`t3code-jcode-acp`) replacing the TypeScript/Bun wrapper with zero runtime dependencies (@Faelayis)
- [`9f8ed92`](https://github.com/Faelayis/t3code-jcode-acp/commit/9f8ed92cf5182cdb716b215b21dca372d1195a8a) Unified multi-provider ACP model catalog, per-model `Provider` and `Account` menus, `$skill` rewrite, `plan_update`, and token tracking (@Faelayis)
- [`9f8ed92`](https://github.com/Faelayis/t3code-jcode-acp/commit/9f8ed92cf5182cdb716b215b21dca372d1195a8a) Streamable HTTP/SSE + stdio MCP multiplexer (`mcp-bridge`) and isolated `agy-shim` profile wrapper (@Faelayis)
- [`9f8ed92`](https://github.com/Faelayis/t3code-jcode-acp/commit/9f8ed92cf5182cdb716b215b21dca372d1195a8a) Cross-platform binary releases via `cargo-dist` (`x86_64-pc-windows-msvc`, `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-gnu`, `aarch64-apple-darwin`, `x86_64-apple-darwin`) with shell and PowerShell installers (@Faelayis)
