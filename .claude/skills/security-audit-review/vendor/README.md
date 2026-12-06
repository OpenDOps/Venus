# Vendored security skills and rule guides

Local copies of upstream security skills and SAST guides bundled for `security-audit-review` so audits read them from disk with zero network fetches. Downloaded 2026-12-04; tests and eval datasets were omitted.

| Folder | Upstream repository | Commit | License | Contents |
| --- | --- | --- | --- | --- |
| [`trailofbits/`](./trailofbits/) | [trailofbits/skills](https://github.com/trailofbits/skills) | `149d7b2` | [CC BY-SA 4.0](./trailofbits/LICENSE) | 17 security plugins (`audit-context-building`, `entry-point-analyzer`, `spec-to-code-compliance`, `trailmark`, `sharp-edges`, `insecure-defaults`, `rust-review`, `property-based-testing`, `static-analysis`, `semgrep-rule-creator`, `semgrep-rule-variant-creator`, `variant-analysis`, `differential-review`, `fp-check`, `cvss-scoring`, `supply-chain-risk-auditor`, `vulnerability-triage-brocards`) |
| [`cloudflare/`](./cloudflare/) | [cloudflare/security-audit-skill](https://github.com/cloudflare/security-audit-skill) | `c1c8a8c` | [MIT](./cloudflare/LICENSE) | `security-audit/` 6-phase workflow, attack-class companions, `report-schema.json`, and `validate-findings.cjs` / `validate-coverage-ledger.cjs` |
| [`cisco-ai-deep-sast/`](./cisco-ai-deep-sast/) | [cisco-open/ai-deep-sast](https://github.com/cisco-open/ai-deep-sast) | `741a9e0` | [Apache-2.0](./cisco-ai-deep-sast/LICENSE) (ASVS 5.0 JSON is CC BY-SA 4.0; see [`THIRD-PARTY-NOTICES.txt`](./cisco-ai-deep-sast/THIRD-PARTY-NOTICES.txt)) | `README.md`, `DETECTION_COVERAGE.md`, `config/asvs/asvs_5.0.0.json`, `config/codeguard/`, and Semgrep rules (`custom-secrets.yaml`, `custom-zipslip.yaml`, `scanner_config.yaml`) |

## Licensing note

Each vendored directory retains its upstream `LICENSE` file and attribution. Do not re-license vendored content; project review outputs written from `../design-code-review/templates/review-template.md` stay in this repository's own format.

## Refreshing

Re-clone the three repositories at `--depth 1` into a temp directory and copy the same subsets over `vendor/`, updating the commit SHAs in the table above.
