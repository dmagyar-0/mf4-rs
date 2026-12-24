# DOCS, CI AND PACKAGING findings (v6.0.0, 43ebfe7)

Work folder: `$S/work/docs` (`$S` = scratchpad). `rel/` holds the two Python steps extracted verbatim from release.yml and run in throw-away git repos.

## DOC-1 `pip install mf4-rs` does not install numpy; the first `read()`/`values()` then panics
**Severity medium · effort S · reproduced** — `pyproject.toml` (no `dependencies`), README.md:264ff, python_examples/README.md
- The package metadata has no `Requires-Dist`, and neither README says numpy is needed. CI installs numpy explicitly and the wheel with `--no-deps`, so it cannot notice.
- Repro: `sys.modules['numpy']=None; import mf4_rs; m=mf4_rs.Mdf.from_file(f); m.values('Speed')` (numpy hidden, same as absent) →
  `pyo3_runtime.PanicException: Failed to access NumPy array API capsule: … ModuleNotFoundError`. `PanicException` derives from `BaseException`, so `except Exception` / `except MdfException` miss it. Metadata calls and `write_record` work.
- Fix: `dependencies = ["numpy"]` in `[project]`, plus `[project.optional-dependencies] pandas = ["pandas"]` for `to_series()`; state both in the README.
- Impact: installs numpy where absent. No API change. No lower bound was tested; do not invent one.
- Test: CI step that installs the wheel **with** dependencies into an empty venv and calls `values()`.

## DOC-2 A failure after the tag push leaves a version that can never be published by the workflow
**Severity medium · effort S/M · reproduced (git part, simulated), read (job graph)** — release.yml `bump-and-tag`, README "Manual triggers and recovery"
- `gh release create` is the last step of `bump-and-tag`, after `git push main` and `git push tag`. All wheel/publish jobs `needs: bump-and-tag`, so one API error there skips every registry.
- Simulated with a bare repo: (1) re-running the job: both pushes are rejected (`Updates were rejected … behind its remote counterpart`, `tag already exists in the remote`); (2) `workflow_dispatch` on the new main: `Bump: none … skipping release`. Only deleting the tag/resetting by hand, or burning a new version, helps.
- README is wrong about it: it says a dispatch "can re-run a release" and that "if the tag already exists, bump-and-tag will fail". In fact dispatch is a green no-op. "Re-run failed jobs" of the original run does work, but only for failures in the publish jobs.
- main and tag are pushed separately; if only the second fails, the next release skips a version (base = max(tag, Cargo.toml)).
- Fix: `git push --atomic origin HEAD:main "$new"`; move the GitHub Release to its own job that nothing needs (make it idempotent: `gh release view || create`); add an optional `tag` input to `workflow_dispatch` that skips compute/bump and publishes that tag. crates.io and npm steps need an "already published" check for that path (PyPI has `skip-existing`). Correct the README.
- Impact: release process only.

## DOC-3 `BREAKING CHANGE:` in the PR body turns the API check off but need not reach the version bump
**Severity medium · effort S · read (repo setting inferred from history)** — semver.yml "Compare with the base branch", release.yml bump step, CLAUDE.md table, README table
- semver.yml skips when the **PR body** has the footer. release.yml only looks at the **commit** message. History shows squash bodies are the concatenated commit messages, GitHub's default for multi-commit PRs (8a27eb7 #111, 64146a9 #110: `* feat: … * fix: …`), not the PR body.
- So title `fix: rename x`, footer only in the PR body → check is green, commit has no footer → release is a **patch** with a breaking API change. The documents promise "major". #114 was safe because its title had `!`.
- Fix (either): set the repository's squash message to "Pull request title and description"; or, independent of settings, make semver.yml accept only `!` in the title (then the title really is the single source of truth) and change the CLAUDE.md/README wording to "`!` is required". The second is preferred.
- Open: the repo setting itself could not be read here.

## DOC-4 Bump computation: prose can publish a major, one odd tag stops all releases
**Severity medium · effort S · reproduced** — release.yml `Determine next version`
- `BREAKING_FOOTER` is `re.I` and matches any line. Commit `docs: explain` with a body line `Breaking change: none in this PR.` → `Bump: major, New version: 7.0.0`, published irrevocably to three registries. semver.yml is case-insensitive too (`grep -qiE`), so that text also disables the API check.
- Any tag matching `v*` that is not X.Y.Z (e.g. `v7.0.0-rc1`) → `ValueError: invalid literal for int() with base 10: '0-rc1'`; every later run fails until the tag is removed.
- `Revert "feat: …"` and any non-conventional subject give `none` silently (reproduced); a merged revert of a fix is therefore not released. pr-title.yml would reject such a title, so this needs a red check or direct push.
- Fix: case-sensitive `^BREAKING[ -]CHANGE: ` (Conventional Commits requires capitals) in both workflows; keep only tags matching `^v\d+\.\d+\.\d+$`; `::warning::` for unmatched subjects. Move the script to a file with a small unit test, since it decides what gets published.

## DOC-5 A break announced only by a footer is missing from the changelog; the changelog header is buried
**Severity low · effort S · reproduced** — release.yml `Generate changelog entry`, CHANGELOG.md:293
- `fix: rename` + `BREAKING CHANGE: Foo is removed` → version 7.0.0 whose entry is only `### Fixes - rename`: the step reads `%s`, never the body. Even v6.0.0 lists only the title, not the removed items its footer names.
- New sections are put before the whole file, so `# Changelog` and its intro are at line 293. README says "appended".
- Fix: read `%B`, add footer text under BREAKING CHANGES; insert the section after the header; move the header to the top once.

## DOC-6 `http` compiles OpenSSL from source on Windows and macOS, where it is not used
**Severity medium · effort S · reproduced (dependency graph); Windows/macOS builds not run** — Cargo.toml `openssl` dependency
- native-tls uses SChannel / Security.framework there. The direct `openssl = { features=["vendored"] }` is unconditional: `cargo tree --features http --target x86_64-pc-windows-msvc -i openssl-src` (and `aarch64-apple-darwin`) shows openssl-src reached **only** through `openssl → mf4-rs`. This makes every Rust user of `http`, sdist install and Windows/macOS wheel build compile OpenSSL, which needs perl (and usually NASM on Windows).
- `src/` never uses the `openssl` crate, and `native-tls/vendored` already turns on `openssl/vendored` on Linux.
- Fix: delete the dependency and `"dep:openssl"` from `http`. Checked in a copy: gone from the Windows and macOS graphs, still vendored on Linux, `cargo check --features http` passes.
- Impact: none on behaviour; the binary drops unused code. Release-note only if someone names the implicit feature (it is `dep:`, so no feature exists).
- Test: build-wheels.yml already covers all targets when Cargo.toml changes.

## DOC-7 README promises Intel-Mac wheels that are not built
**Severity medium · effort S · reproduced** — README.md:380, 401
- "macOS (x86_64, aarch64)", "x86_64 on 13, aarch64 on 14". Both workflows build only `macos-15 / aarch64`. Intel-Mac users get the sdist and need Rust + perl.
- Fix: correct the text (and add the x86_64 cross-target to both matrices if wanted: cross-compiling from the arm runner becomes easy after DOC-6).

## DOC-8 Windows, macOS and older Pythons ship untested
**Severity medium · effort M · read** — tests.yml, build-wheels.yml
- Every test job is ubuntu-latest + Python 3.12. Wheels for Windows, macOS arm64 and Linux aarch64 are built but never even imported before PyPI upload, though memory maps and "write temp file, rename over the output" (which may be an input) behave differently per OS. The wheel claims 3.8+; only 3.12 is run.
- Fix: `os: [ubuntu, windows, macos]` for `cargo test --features http`; after each native wheel build install it and run `tests/test_api_contract.py`; one job on the oldest Python.

## DOC-9 MSRV 1.88 is declared but no job builds with it
**Severity low · effort S · read** — Cargo.toml `rust-version`, all workflows use `dtolnay/rust-toolchain@stable`
- clippy's `incompatible_msrv` catches newer std APIs, but not dependencies or language features. By metadata, every locked crate is fine except `ordered-float 5.5.1` (needs 1.90, only via `stubs`). I did not install 1.88, so an actual build is unverified.
- Fix: a `cargo +1.88 check --locked --features http` job. The no-feature build (what `cargo add mf4-rs` gives) is not in CI either; it passes today: add `cargo check`.

## DOC-10 Release jobs hold more rights and less fixed tools than needed
**Severity medium · effort S · read** — release.yml
- `permissions: contents: write` is workflow-wide: wheel/sdist/crates jobs run third-party actions and build scripts with a token that can push to main (checkout also persists it). Only `bump-and-tag` needs it.
- All 60-odd `uses:` are mutable tags/branches (`release/v1`, `@stable`, `@v1`). The npm job, with `id-token: write`, pipes an unversioned `curl | sh` and `npm i -g npm@latest`; CI python deps are unpinned as well.
- `publish-crates`: token is passed on the command line although cargo reads the environment variable; `--allow-dirty` on the dry run hides what the real publish would refuse.
- Fix: top-level `contents: read`, `contents: write` only on `bump-and-tag`; `persist-credentials: false` elsewhere; pin third-party actions in the release path to SHAs (Dependabot for updates); pin the wasm-pack and npm versions.

## DOC-11 The three registries are published independently
**Severity low · effort S · read** — release.yml `publish-crates`, `publish-npm`
- crates.io publishes right after the tag, while wheels still build and the npm test run has not started. A wheel or npm failure leaves a version on one registry only, contrary to "released together".
- Fix: split build and publish; let all three publish jobs need every build (wheels, sdist, npm pack + test, cargo dry run).

## DOC-12 asammdf comparison: file size claim is false, sources mixed
**Severity low · effort S · measured** — docs/asammdf-comparison.md "File size", performance section
- "~2.5x smaller … 32-bit floats". 100k records, time + 4 f64: mf4-rs 4,001,608 bytes, asammdf 8.8.35 4,001,744 bytes. The table itself says the default is 64-bit now.
- The heading says asammdf 8.7.2, the benchmark `review/bench.py` says 8.8; the Rust numbers show `write_records` slower than a `write_record` loop (0.013 vs 0.008 s) while README "Performance" tells users to prefer `write_records`. Not re-measured here.
- Fix: drop the size row (or "about equal"), name the versions per table, recommend `write_columns` in README.

## DOC-13 Stale or contradictory statements
**Severity low · effort S · reproduced (grep/run)**
- README "rewrites any **uncompressed** MDF 4 file" (column section) and js/README "any (uncompressed)": compressed input works, as README itself says a few paragraphs later.
- js/README "API surface" and python_examples/README omit `readMany`/`read_many` and attachments entirely (0 hits), though both are in the contract (#102, #106).
- python_examples/README "conversions are pre-resolved into the index, so no extra requests are needed": true for an index built with `from_file`, false for `from_url` (`src/index/build.rs:359` defers them; README and API.md say +1 request), which is the remote case the sentence is about.
- README Dependencies: `miniz_oxide`, `md-5` missing; `pyo3` listed with `pyo3-stub-gen` (moved to feature `stubs`); `abi3` and `stubs` features not listed.
- `examples/column_oriented.rs` needs two arguments; README gives no usage.
- `.claude/rules/wasm-typescript.md` uses `src/web.ts` etc. for `js/src/web.ts` (ambiguous with the crate's `src/`).

## DOC-14 Package metadata
**Severity low · effort S · reproduced**
- PyPI shows author `David <david@example.com>` (placeholder) and "3 - Alpha" at 6.0.0; no 3.14 classifier.
- PyPI does not resolve relative links: README's `docs/API.md` (the specification), `js/`, `CHANGELOG.md` are dead there. Use absolute GitHub URLs or `[project.urls]` entries for docs and changelog.
- npm tarball has no top-level LICENSE (only inside `pkg-node/`, `pkg-web/`).
- The fuzz crate and `examples/wasm-smoke` are compiled by no workflow; both compile today. A `cargo check` of each would keep them alive.

## Checked and fine
- **Snippets:** all 7 Rust snippets (README, API.md) compile; those with local files run. All Python snippets run (URLs replaced by files; the first README one is a fragment without its import). All 14 TypeScript snippets type-check with `--strict` against the built package (the first README one failed only on my own duplicate `mdf` shim declaration); Node read/index paths run.
- **Examples:** 5 Python scripts and 6 of 7 Rust examples run, exit 0 (the 7th prints its usage).
- **Links and names:** no dead relative links or anchors in any tracked Markdown; every identifier in backticks in API.md, js/README and CLAUDE.md exists in the code.
- `cargo doc --no-deps --features http`: no warnings. `cargo package --list`: src, examples, API.md, README, CHANGELOG, LICENSE only; sdist complete (python/, stubs, lockfile).
- **PR-title injection:** none. semver.yml passes title/body by `env`, release.yml reads messages in Python, interpolated values are computed digits. No `pull_request_target`.
- `lint` skipped in releases is intended and `github.workflow == 'Tests'` is correct when called from release.yml; release concurrency and the no-op after `chore(release)` are right.
- build-wheels.yml equals the release.yml matrix (duplicated about 110 lines, no drift).
- Feature sizes (crates in the normal tree): default 30, wasm 46, http 84, pyo3 102. Duplicates only under `stubs`. No unused dependency besides `openssl`.
- WASM_FEASIBILITY.md is clearly marked historical.
- `cargo audit` (0.23.0, current database): exit 0, no vulnerabilities; 7 allowed warnings.
