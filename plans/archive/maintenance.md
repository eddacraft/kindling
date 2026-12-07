# Historical maintenance log

Repository-hygiene work moved from the live plan index on 2026-12-07. These are
historical receipts, not a current backlog.

- **PR #106** (merged 2026-06-21) — dev-toolchain Dependabot sweep: cleared all 16 open alerts (vitest/vite/esbuild/rollup/postcss/minimatch/…) via targeted bumps + same-major `pnpm.overrides`. All dev-only; none ship in any published package (the thin client has no runtime deps). One `ajv` advisory (eslint-pinned, `$data` unused) accepted.
- **PR #107** — CodeQL `js/unnecessary-use-of-cat` (medium): the "no native modules" test read `package.json` by spawning `cat`; switched to `readFileSync`.
- **PR #108** — added `.github/secret_scanning.yml` ignoring `crates/kindling-service/tests/fixtures/**` so the redaction engine's synthetic test secrets stop tripping GitHub's generic (non-provider) secret scanning. True false positives — nothing to rotate.
- **v0.4.0 release prep** (2026-10-19) — bumps the Rust workspace and npm packages 0.3.0 → 0.4.0, adds the `CHANGELOG.md` section and `docs/releases/v0.4.0.md`. Found that no GitHub Release was ever published for v0.2.0 or v0.3.0, so npm `@eddacraft/kindling` `latest` is still the retired 0.1.2 TypeScript implementation and `install.sh` cannot resolve a latest release (ISS-003). Closed GitHub issues #137/#138/#139 (fixed by KINTEG-010/011/012) and #124 (PORT-011 landed).
- **PR #148** — CodeQL `rust/cleartext-logging` #11–#14: taint through `mask_secrets` / `mask_secrets_with_evidence` into `assert!` / CLI `println!`. All false positives after redaction (or used-in-tests). Disposition in `SECURITY.md`; CodeQL model pack at `.github/codeql/extensions/kindling-rust/`.
