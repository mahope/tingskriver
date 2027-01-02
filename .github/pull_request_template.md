## Description
What changed and why.

## Related issue
`Fixes #123` (or `Refs #123` if a criterion is not met).

## Type of change
- [ ] Bug fix
- [ ] New feature
- [ ] Documentation
- [ ] Performance
- [ ] Refactoring
- [ ] Other:

## Testing
Follow the [test policy](../docs/testing.md).
- [ ] A test for each fixed bug, data loss or recording/transcription race, and I saw it fail on the old code
- [ ] New tests name the regression they cover
- [ ] The checks for the changed components in the [AGENTS.md](../AGENTS.md) table are green
- [ ] Skipped checks are listed below with command and reason
- [ ] Manual test plan included for what needs Windows or a real device

Skipped checks (command and reason):

## Feature visibility
How to fill this in and who checks it: [CONTRIBUTING.md](../CONTRIBUTING.md#feature-visibility).

Not user-visible? Write the concrete reason here and delete the fields below ("refactor, same behaviour on every screen", not just "internal"):

- Delivered in (GPUI on `main` after this merge / Tauri only / core or host without UI):
- Screen and how the user gets there:
- Settings (name and default, or why there is none):
- Empty, loading and error states:
- Danish text (from `strings`):
- Keyboard and AccessKit names (what you tried, on which platform):
- Light and dark evidence (screenshot or golden files of this app):
- Help (README, `site/`, docs; existing promises still true):
- About / model information:
- Release note (one Danish sentence; put its substance in the PR title too):

## Components (GPUI app)
Reused or new component, and why (see docs/design.md; "No UI change" if none):

## Documentation and licences
- [ ] Docs updated, or none needed
- [ ] docs/design.md updated if a component's responsibility or an experience changed
- [ ] Copied code is recorded under "Porteret fra" in [NOTICE.md](../NOTICE.md), or none was copied
- [ ] No secrets, personal data or private paths

## Checklist
- [ ] Reviewed against [REVIEW.md](../REVIEW.md)
- [ ] Branch is up to date with `main`
- [ ] No merge conflicts
- [ ] New user text is Danish and comes from `strings`

## Screenshots (if the UI changed)

## Additional notes
