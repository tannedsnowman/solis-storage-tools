---
name: next-chunk
description: Do the next unfinished package from docs/PLAN.md (build, test, commit, mark it done), then stop and report.
---

# Next chunk of the plan

1. Read `AGENTS.md`, `docs/PLAN.md` and `docs/HANDOFF.md`. Read the protocol notes in `docs/protocol/` that the package needs.
2. Find the **first** package in `docs/PLAN.md` whose heading has no `Done` status line under it. That is the only package to do now.
3. Read the code it touches (`src/`, `ui/`, `tests/fixtures/`), then build it as the plan says.
   - Protocol code stays in library modules (`src/lib.rs`), with no Tauri types, and gets unit tests. Use the real replies in `tests/fixtures/` as test data.
   - Match the existing names and style (whole words, units in names).
4. Battery safety (AGENTS.md):
   - Reading from the pack on COM7 is fine (for example `cargo run --example probe -- COM7`).
   - **Stop and ask the owner before anything that writes to a battery**, and say which battery is connected.
   - If the package can't be finished without a write, build and test everything else, then ask.
5. Check: `cargo test`, then `cargo build --release`. The exe must stay under 5 MB.
6. Under the package heading in `docs/PLAN.md`, add `**Status: Done YYYY-MM-DD.**` with one or two lines on what was tested and what still needs a battery test. Update `docs/HANDOFF.md` if what works today has changed.
7. Commit with the message `Package N: <what it adds>`.
8. Stop. Reply in a few lines: what was done, what was tested, anything the owner must decide or test.
