# Folder File Browser: Port Onto `origin/main`

The feature was built as 20 commits on the local `main` of the shared checkout (`06fe362c..be3dd0ef`, version 0.1.181). Local `main` and `origin/main` have diverged, so the commits were cherry-picked onto `origin/main` at `53859e25` (0.1.191) in the worktree `.tmp-fb-release`, branch `release/file-browser`. No version bump, push or tag.

## Commit List

`git log --oneline origin/main..HEAD`. Each commit keeps its original subject; this file adds one more commit on top.

```
fca1139c file-browser card 6b: handoff
ce6ad7da file-browser card 6b: switcher on shared MenuButton, stale-switch guard, review fixes
24109de1 file-browser card 7: handoff
574fd0a8 file-browser card 7: live updates (lease lifecycle, reconcile, frames, pause, indicator)
0a41be6c file-browser card 6: handoff
25daff58 file-browser card 6: worktree switcher, banner, Changed by Git, Compare With Main, git state
337f27f1 file-browser card 5: review handoff
4651742a file-browser card 5: review fixes (archive note, preview Copy Path)
65b0d0b0 file-browser card 5: handoff
9cd70402 file-browser card 5: preview pane and viewers
80b94b6a file-browser card 4: handoff
fe6aacc1 file-browser card 4: route, shell, listing, slot stubs
c4212ca2 file-browser card 3: handoff review note
1dbb3e32 file-browser card 3: review fix: renewal re-resolves native watches moved by an ancestor rename
e8e368ce file-browser card 3: handoff
5cb9f6e4 file-browser card 3: lease registry, inotify/polling watcher, coalesced push, lease topics in ws handler
0679014d file-browser card 2: handoff
64ad24af file-browser card 2: bounded git runner, trees and changes routes, git status markers
05ab66ed file-browser card 1: handoff
833f4bbc file-browser card 1: jail, discovery, list/read routes, media grants, stubs
```

`06fe362c` ("Ignore the nested release-testing plugin repository") is the range's lower bound, not a feature commit, and was not ported.

## Conflicts and Resolutions

There was one conflict, in card 1 (`833f4bbc`):

- `tests/mcp_hub_confirmation.rs`: modify/delete. `origin/main` deleted the file, and card 1 had added one `folder_watch` line to its `AppState` literal. Resolved by keeping the deletion (`git rm`), so the change was dropped as the task asked.

Everything else merged automatically. Each automatic merge was checked against `origin/main`:

- `Cargo.toml`: origin's version `0.1.191` and all of origin's dependencies are kept. The only addition is the feature's `[target.'cfg(target_os = "linux")'.dependencies] inotify = "0.11"` table, and origin had no such table before. Cargo didn't need to change `Cargo.lock` after the merge. The merged lock adds only `inotify 0.11.5`, `inotify-sys 0.1.8` and the `inotify` entry in peckboard's dependency list, and it stayed unchanged through clippy, test and release builds.
- `web/package.json`: origin's entries plus `pdfjs-dist ^6.5.438`. `web/package-lock.json` was regenerated: origin's lockfile was restored, then `npm install` was run in the worktree's `web/`. The result is byte-identical to the automatically merged lockfile in `fe6aacc1`/`9cd70402`, so no extra commit was needed. `npm ci` succeeds with it.
- `src/routes/mod.rs`, `src/service/mod.rs`, `src/state.rs`, `src/server.rs`, `src/auth/middleware.rs`, `src/routes/shared_files.rs`, `src/ws/handler.rs`, `web/src/App.tsx`, `web/src/App.css`, `web/src/components/ManageFoldersModal.tsx`, `web/src/components/Dropdown.tsx` and `web/src/store/ws.ts` contain only the feature's hunks on top of origin. `git diff --stat` for `ws/handler.rs` and `store/ws.ts` matches the original feature diff exactly.
- `tests/*.rs`: the feature's one-line `folder_watch` additions applied to every test file that still exists on `origin/main`. `cargo clippy --all-targets` compiles every integration test target. No `origin/main` test file was missing the field, so none needed adding.

Size check: `git diff --shortstat origin/main HEAD` gives 145 files, +26 459 / −17. The original `06fe362c..be3dd0ef` gives 146 files, +26 460 / −17. The only difference is the dropped line in the deleted test file.

## Adaptations to `origin/main`

None were needed. Every API the feature uses exists on `origin/main` in the same shape. That includes `MenuButton` / `Dropdown` `className` in `Dropdown.tsx`, `may_stream_session` and the `ServerFrame` variants in `ws/handler.rs`, `inline_content_type` and `parse_range`, the `AppState` fields, the e2e harness login and the folder "⋯" menu. No `file-browser port:` fix commits were made.

## Card 4 Guide Paragraph (Step 3)

Skipped. `docs/agent-guides/` does not exist on `origin/main` (`git ls-tree origin/main docs/` lists no `agent-guides`), so `docs/agent-guides/frontend.md` is not there. The paragraph ("Deliberate exception — the folder file browser's grid and list …") exists only on disk in the main checkout, which is untracked there. It should be carried over whenever that guide directory is first committed.

## Check Results (In the Worktree)

| Check                                                                                                                                                                                                                             | Result                                                                                                                                                                                                                                                                                                                                                       |
| --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `npm ci` (web)                                                                                                                                                                                                                    | ok, 491 packages                                                                                                                                                                                                                                                                                                                                             |
| `npx tsc -b`                                                                                                                                                                                                                      | clean                                                                                                                                                                                                                                                                                                                                                        |
| `npx eslint` on feature files and touched shared files (`src/components/files`, `lib/filesUtil.ts`, `lib/folderFiles.ts`, `store/filesPrefs.ts`, `store/ws.ts`, `App.tsx`, `Dropdown.tsx`, `ManageFoldersModal.tsx`, the 5 specs) | 0 errors, 2 warnings: `react-hooks/incompatible-library` on `useVirtualizer` in `FilesGrid.tsx:169` and `FilesList.tsx:58`, the expected React Compiler notice for TanStack Virtual                                                                                                                                                                          |
| `npx prettier --check` (same files plus the 4 `file-browser*.css` files, `App.css`, `package.json`)                                                                                                                               | all formatted                                                                                                                                                                                                                                                                                                                                                |
| `npm run build`                                                                                                                                                                                                                   | ok (only Vite's usual "chunks larger than 500 kB" notice)                                                                                                                                                                                                                                                                                                    |
| `cargo fmt --check`                                                                                                                                                                                                               | clean                                                                                                                                                                                                                                                                                                                                                        |
| `cargo clippy --all-targets --no-deps`                                                                                                                                                                                            | exit 0. No warnings in `folder_files` or in any line the feature added. The warnings in touched files are origin/main's own code: `ws/handler.rs:40` (`empty_line_after_doc_comments` on `heartbeat_expired`), `state.rs:133` (`manual_contains`) and `service/shared_files.rs:271` (`result_unit_err` on `parse_range`, a file the feature does not change) |
| `cargo test --lib -- folder_files ws::handler`                                                                                                                                                                                    | **89 passed**, 0 failed, 1617 filtered out                                                                                                                                                                                                                                                                                                                   |
| `scripts/e2e-shards.sh 1` with the 5 specs (`PECKBOARD_E2E_PORT_BASE=24310`)                                                                                                                                                      | **39 passed**, 0 failed (1.6 min): files-util 10, file-browser 5, file-browser-viewers 6, file-browser-worktrees 6, file-browser-live 12                                                                                                                                                                                                                     |
| `cargo test --lib` (whole suite, run by hand after the commit adding this file)                                                                                                                                                   | **1706 passed**, 0 failed                                                                                                                                                                                                                                                                                                                                    |
| Pre-commit hook on the commit adding this file                                                                                                                                                                                    | passed, but it ran only lint-staged's `prettier --check` (the hook runs `cargo test` only when `.rs` files are staged)                                                                                                                                                                                                                                       |

## Not Done or Not Checked

- The 20 cherry-picks ran without the pre-commit hook (`git cherry-pick` does not run it). The whole lib suite was run by hand instead (1706 passed, see above).
- `scripts/verify.sh` (full or `--changed`) and the rest of the e2e suite were not run. The coordinator owns those.
- No integration tests (`cargo test --tests`) were run, only compiled through clippy.
- No manual browser check of the ported build.
- Non-Linux builds were not compiled (no cross target), same as on the original cards.
- `docs/agent-guides/frontend.md` paragraph: not ported (see above).
- `design/file-browser/BUILD-PLAN.md` and the mockups are untracked in the main checkout and were never part of the feature commits, so they are not on this branch. `HANDOFF.md` still names the original local-`main` SHAs.
