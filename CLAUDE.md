# RWF — Project Guide for AI Assistants

**RWF** (Reactive Worker Filemanager) is a non-blocking Rust TUI file manager.
Mental model: `Input -> Transition -> State Update -> UI Projection`.
No side-effects in the UI thread; all I/O runs as `Job`s in the worker pool.

- Workspace: `rwf-lib` (state machine, jobs, backends) + `rwf-bin` (bin `rwf`; rendering, terminal)
  + `rwf-winmenu` (native Windows Explorer context menu, bound to `_`; port of `panzoux/win_ctxmenu`)
  + `rwf-7zlib` (7-Zip's `7z.dll` / `7z.so` loaded at run time for reading RAR, LZH, … — plan/8.11)
  + `rwf-cmigemo` (C/Migemo's `migemo.dll` / `libmigemo.so.1` loaded at run time; built-in `rustmigemo` is the fallback — plan/8.10).
- Roadmap / phase status: `plan/ROADMAP.md` (Japanese) is the source of truth.
  What is being worked on *right now* lives on the Kanban board — see *Task management* below.
- Architecture details: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/DEVELOPER_GUIDE.md](docs/DEVELOPER_GUIDE.md)
- Testing guide: [docs/TESTING.md](docs/TESTING.md)
- Diagnostic bundles: [docs/DIAGNOSTIC_BUNDLES.md](docs/DIAGNOSTIC_BUNDLES.md) — `F12` records a
  session (events, logs, screen/state snapshots) into one folder. **If the user hands you a
  `diagnostics/<session>/` folder, read that document first.**
- Recipes: [docs/recipes/](docs/recipes/) — [add-a-dialog.md](docs/recipes/add-a-dialog.md), [add-a-transition.md](docs/recipes/add-a-transition.md)
- **Cross-cutting rules a new feature can silently break**:
  [docs/IMPLICIT_CONTRACTS.md](docs/IMPLICIT_CONTRACTS.md) — read this before adding a
  CLI flag, a `.gitignore` entry, a config field, an external-process spawn, or anything
  that writes to stdout or touches terminal mode.

## Task management (Kanban)

Current work is tracked with [`kanban-md`](https://github.com/antopolskiy/kanban-md) in `kanban/`
(**local only** — `/kanban/` is gitignored). The binary is `C:\Users\user\go\bin\kanban-md.exe`,
which is **not on the agent shell's PATH** — call it by that full path.

**Who updates the board: the orchestrating (main) session, never subagents.** Move the card to
`in-progress` when dispatching the work, and to `done` only after you have verified the
subagent's result. Subagent prompts must not ask them to run `kanban-md`: parallel agents would
race on the same files, and a worktree outside this repo cannot find the board (it is found by
walking up from the cwd; pass `--dir <repo>/kanban` if you must run it from elsewhere).
Record "what the subagent found" in the card body only as a one-line `次アクション` update.
Columns: `backlog` (ideas, not decided) → `todo` (decided, ready) → `in-progress` → `done`
(`archived` exists only for `kanban-md archive` when Done gets long). Do not add `review`
or other statuses until the need is clear.

- Overview: `kanban-md board`, `kanban-md list --compact --status todo`.
- Start work: `kanban-md pick --claim <name> --status todo --move in-progress`.
  **Always pass `--status todo`** — without it `pick` also takes Backlog cards.
- Never start a Backlog card directly; moving it to `todo` is the decision to do it (ask the user).
- New ideas / unsorted work go to Backlog first (`kanban-md create "<title>"`, default status).
- Finish: `kanban-md move <id> done` only after the completion condition is verified (evidence rule).
- Cards are **Japanese**, one topic each, short title, body of `- 現状:` / `- 次アクション:` /
  `- ブロック:` (only if blocked) / `- 完了条件:` (only if needed) / `- 詳細: <doc path>`.
  Pass the body via a quoted heredoc — `$'...'` turns `\r` in `%APPDATA%\rwf\` into a CR.
- Cards are not a knowledge base. Details go to project documents:

| Role | Where |
|---|---|
| Goals, milestones, plan (`plan.md` role) | `plan/ROADMAP.md` (one line per item + link) |
| Design decisions and reasons (`decisions.md` role) | each item's `plan/<番号>.<名前>.md` + ROADMAP *不採用* section |
| Found problems, open questions, investigations (`issues.md` role) | `plan/issues.md` |
| What is being done now, and its state | Kanban |

When a ROADMAP item changes state, update its card too (and vice versa).

## Build / Test / Verify

```sh
cargo build                                        # build
cargo fmt --all -- --check                         # formatting (CI-enforced)
cargo clippy --all-targets -- -D warnings          # lints (CI-enforced)
cargo test -p rwf -- --test-threads=1              # rwf-bin tests (356, ~1.5 min) — incl. repo-wide contract guards
cargo test -p rwf-lib -- --test-threads=1          # rwf-lib tests (1460, ~5 min)
cargo test -p rwf-lib <filter> -- --test-threads=1 # filtered subset during development
```

- Always `--test-threads=1` — tests share real filesystem state (see docs/TESTING.md).
- Prefer per-package runs (`-p rwf-lib` / `-p rwf`); workspace-wide parallel `cargo test` has hit OOM.
- After refactors that remove/rename methods, also run `cargo test -p rwf --no-run` —
  stale references in rwf-bin UI tests have broken the whole workspace test build before.
- `/project:check` runs the full verification pipeline.
- Tiers (inner loop / pre-commit / pre-push / phase close) are in
  [docs/TESTING.md](docs/TESTING.md). **132 property tests are about half the runtime**
  (~153s of 291s, 2026-09-15); `--skip propert` cuts a full run to ~2.3 min. Before blaming the
  machine, read *Where the time actually goes* there — antivirus exclusions were
  worth 7.5x and proptest depth is the other big lever.
- **CI is the gate.** It runs the full suite on every push in ~4 min; a red run blocks
  the next commit. Check `gh run list --limit 1` after pushing.

## Quality rules (enforced since Phase M)

1. **No `unwrap()` in non-test code.** `clippy::unwrap_used` is `deny` workspace-wide
   (tests are exempt via `clippy.toml`). The M6 ratchet finished: there are **zero**
   `#![allow(clippy::unwrap_used)]` escapes left in the tree — do not add one.
2. **`unsafe_code` is `deny`** (`rwf-lib/src/volume_info.rs`, `rwf-winmenu/src/imp.rs` and the `rwf-7zlib` / `rwf-cmigemo` crates are the only scoped allows; every
   unsafe block needs a `// SAFETY:` comment).
3. **Tests use shared fixtures** from `rwf-lib/src/test_utils.rs`
   (`test_state()`, `FileEntryBuilder`, `AppStateBuilder`, `state_with_temp_dirs()`, …).
   Do not re-declare per-file `create_test_*` helpers unless the setup is intentionally
   different from the shared defaults.
4. **Dialog rendering goes through `rwf-bin/src/ui/dialog/common.rs`**
   (style constants, `titled_block`) **and `frame.rs`** (`render_dialog_frame`,
   `render_dialog_buttons`, `centered_rect_abs`). No new inline
   `Style::default().fg(..).bg(..)` chains in dialog code.
   Dialog input tests bundle their mutable state in `test_support::ConflictInputHarness`.

## Architectural mandates

- **State purity**: never mutate state in rendering/input layers; go through `Transition`
  and `update_state`. Transitions that change visible state must signal `with_ui_change()`.
- **Marking is per-pane** (`PaneModel.marking`).
- **Dialog stack** (`AppState.dialogs`): when a sub-action completes, pop *all* related
  dialogs — ghost dialogs and focus traps are a known failure mode.
- **Async jobs**: a Transition that starts a `ReadDirectory` job must set `active_job_id`
  on the pane, and dialog-confirm handlers must forward `jobs_to_start` — missing either
  causes a permanent `is_loading` state.
- **Serialization**: config JSON uses **PascalCase** (TWF compatibility). Use
  `#[serde(rename = "FieldName")]` and always provide `#[serde(default)]`.
  Both are guarded by `rwf-bin/tests/config_contracts.rs`.
- **CJK/Unicode**: never slice strings by byte index; use the width-aware utilities in
  `rwf-bin/src/ui/unicode_utils.rs`.
- **External commands**: spawn binaries directly with args (no `cmd /C` wrappers unless
  required); when cmd.exe *is* required it must be `cmd /D /C`. In config macros prefer
  `${VAR}`/`$env:VAR` — bare `$VAR` collides with single-letter RWF macros ($P, $O, $R, …).
- **stdout is reserved** for the exit directory the shell `cd` wrappers capture. Use
  `eprintln!`/`tracing` for everything else. See
  [docs/IMPLICIT_CONTRACTS.md](docs/IMPLICIT_CONTRACTS.md).

## Repo conventions

- Line endings are **LF**. `*.rs`/`*.toml` are pinned by `.gitattributes` and guarded by
  `rwf-bin/tests/repo_contracts.rs`; other file types still rely on `autocrlf=false`.
  On Windows, edit files with tools that preserve LF (PowerShell `Set-Content`/`Out-File`
  rewrite whole files as CRLF).
- `.gitignore` directory patterns must be **anchored** (`/logs/`, not `logs/`) — an
  unanchored pattern also matches `rwf-lib/src/logs/` and silently hides a source module.
- Phase M (quality overhaul) is complete as of 2026-07-13 — feature development is unfrozen.
  See `plan/quality_overhaul.md` for the completion summary and `plan/ROADMAP.md` for current phase status.
- Machine-specific notes (real config paths, local pitfalls) live in `.claude/CLAUDE.local.md`.
