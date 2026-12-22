# CI security and quality

All new tools are CI-only; they add no runtime components to Sendwerk or its
minimal build. Use standard GitHub-hosted runners and keep artifacts short-lived.

## Checks

- **quality**: Actionlint, redacted Gitleaks commit-range scans (full history on
  schedule), GitHub Dependency Review (high/critical), and npm audit (high/critical).
  Gitleaks findings must be investigated and real credentials rotated; do not
  add broad allowlists to make a run green. GitHub Secret Scanning is independent.
- **codeql**: Rust, browser JavaScript/TypeScript, and Actions, with the
  security-extended query suite. Review new results in Security and quality.
  A completed analysis job alone is not a guarantee of zero alerts.
- **fuzz**: isolated nightly cargo-fuzz workspace and bounded chunk arithmetic,
  ID and SAML metadata inputs. Save crash inputs briefly to reproduce failures.
  The separate fuzz lockfile is generated in CI; the production Cargo.lock and
  release build are unchanged.
- **checks**: independent Authentik and Keycloak browser tests; performance
  baseline/candidate measurements alternate for three pairs on the same runner.
  Fail only if every pair shows a throughput loss above 25%, or a memory
  increase above 25% **and** 8 MiB. Keep the 8 MiB full and 5 MiB minimal size
  caps, plus a full-binary regression guard (max 64 KiB or 1%).
  PR #90 alone, against the original main base `0bc4775`, has an approved
  one-time full-binary ceiling of 8,020,000 bytes for the new features. All
  subsequent PRs use the normal relative guard; absolute and performance caps
  are unchanged.
- **release**: scan both locally loaded native runtime images before either is
  pushed; only publish the tested images. Trivy blocks fixable high/critical
  findings. Review unfixed findings separately and update the underlying base
  images through Dependabot when patches exist.
- **Dependabot**: now also checks the browser test dependencies and Dockerfile.

The Authentik fixture version is 2026.11.1; the disposable database uses the
upstream PostgreSQL 16 Alpine tag. Fixture images are not part of the production
release. The fixture uses no repository or production credentials and is removed
after each run.

## GitHub repository settings (owner/admin)

After first successful runs, review the existing main ruleset and retain its
required checks. Add the always-present `musl-arm64`, `coverage`, `dockerfile`,
`database-format`, `sbom`, `script`, `authentik`, `actionlint`, `gitleaks`,
`npm-audit`, and `dependency-review` checks, plus CodeQL matrix check names once
registered. Keep strict up-to-date branches. Do not require path-filtered jobs
such as fuzz or security.yml universally; otherwise unaffected PRs can hang.
Use GitHub's code-scanning merge protection where available to gate high or
critical findings after initial triage, not merely completion of analysis.
The `CodeRabbit verdict` check (workflow `coderabbit-gate.yml`) is required:
for every non-draft PR it requests `@coderabbitai review` once per head commit
using the repository secret `CODERABBIT_TRIGGER_TOKEN` (a human account's
fine-grained token with Issues and Pull requests write; CodeRabbit ignores bot
comments),
waits up to 90 minutes for a review of that exact commit (the free OSS plan
allows roughly one review per hour per repository), passes on a clean
review or only minor/nitpick findings and fails for major/critical, unclassified
findings or a missing review. For bot-authored PRs (Dependabot and similar)
CodeRabbit answers "Review skipped."; the gate accepts that explicit answer as
complete while the normal CI checks still gate the change. It is a finding gate,
not an AI approval; do not
require CodeRabbit's own status check (it reports success even with findings).

In Settings → Security and quality, verify that Secret Scanning alerts and push
protection are enabled for this public repository. If CodeQL default setup is
already enabled, disable default setup before switching to the checked-in
advanced workflow to avoid duplicate analysis. No production secrets need to be
added to Actions.

## Optional advisory CodeRabbit integration

Install the official GitHub App from https://github.com/apps/coderabbitai and
give it access to **only** sebastianhochreiter/sendwerk. Use the public-repository
OSS offer; do not activate any paid plan. The checked-in .coderabbit.yaml guides
review scope and does not request changes or authorize merging. Depending on the
current OSS limits, a public repository with fewer than ten stars needs a manual
`@coderabbitai review` comment or the review button on each PR.

Provider instructions: https://www.coderabbit.ai/oss
