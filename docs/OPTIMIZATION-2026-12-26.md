# Passbook quality and usability pass - 2026-12-26

## Review context

This pass builds on the existing unified local vault (passwords, notes, files), category filtering, file content index and quick panel. The older research, roadmap and handoff describe v4.7-v4.10; the checkout reports v4.13.4 and contains in-progress Android updater and quick-panel changes. They were preserved. This is a source improvement pass, not a new packaged release.

## Implemented

- Local password lookup now searches all eligible in-memory records so one-word subsequence matches are not silently removed by the SQLite LIKE prefilter. The server-mode query contract is unchanged.
- Asynchronous password list reads and attachment-count refreshes use a generation guard; an older query cannot repaint a newer result.
- Note and file searches intersect the selected sidebar category. File text-index matches also honor the parsed filters, and displayed snippets use parsed terms.
- Support quoted category values in both assignment forms, URL searches and prototype-named category labels without prototype collisions.
- Consistent visible search-clear buttons, Escape clearing while not composing, focus return, live result count, compact layout and a distinct no-matches explanation across all three views.
- Refreshed PWA cache version so updated search assets are picked up together.
- Fixed test discovery on installed Node 24. The external integration test is skipped unless explicitly enabled; all default fixtures are offline/local-only. Removed its hardcoded test credential and an outdated plaintext signing passphrase from the handoff. Neither credential was rotated, and older Git history is unchanged.

## Verification

- Syntax checks passed for modified frontend JavaScript and integration test.
- npm test: 239 passed, zero failed, one optional external integration test skipped. Five new search workflow regression tests cover parsing, file-content filtering, stale results, category-and-text intersection and clear controls.
- Ran actual Windows Edge against localhost static UI with a fresh temporary profile, test-only local SQLite/IndexedDB, no AI configuration and synthetic records. Verified fuzzy lookup, no-result guidance, reset and focus return, category + note search, 390px layout, no uncaught exceptions.
- Actual Tauri/Android release builds, file storage bridge on device, external model integration and user data migration were not exercised.

## Optional live integration

Only run on a test service/account with synthetic fixtures. Set PASSBOOK_RUN_LIVE_TEST=1, PASSBOOK_TEST_BASE_URL, PASSBOOK_TEST_API_KEY, and PASSBOOK_TEST_MODEL privately in the environment and run npm run test:live. Do not save credentials in the repository. Review and rotate previously embedded test/signing credentials through their respective services if applicable; never publish a history containing a live secret.

## Next priorities

1. Finish native updater verification using a separate test installation; verify resume/cancel, package signature, retry and failure paths before release.
2. Consider a unified, privacy-preserving command palette across passwords, notes and files. Design explicit result-type boundaries and keyboard-first controls before adding features.
3. Run a desktop and Android release build and device smoke suite using an isolated profile; audit development-only debug surfaces before production packaging.
4. Benchmark large synthetic vaults to quantify fuzzy-search scalability. Consider an in-process indexed approach if needed rather than compromising search correctness.
