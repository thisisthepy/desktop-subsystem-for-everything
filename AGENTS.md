# AGENTS.md

Guidance for working in this repository.

## Project

Desktop Subsystem for Android (DSA) runs Android in a dedicated lightweight VM and shows
each Android task as a real desktop window. Windows comes first; the protocol and the
guest are platform neutral so Linux and macOS hosts can follow.

- `dsa/`: all code. Nothing that builds lives outside it.
  - `dsx/protocol/` (in the shared core): the single definition of the guest-host control
    messages, and the generator for every language that speaks them.
  - `dsa/host/core/`: the platform-neutral host (Rust): sessions, the app registry, the
    lifecycle policy.
  - `dsa/host/platform/windows/`: the Windows host: the Android VM (HCS), hvsocket, the
    Win32 and DirectComposition compositor, TSF, shell integration. `unix/` holds what the
    Linux and macOS hosts share (the local API over Unix sockets); the rest of those hosts
    is planned.
  - `dsa/graphics/`: the Vulkan remoting path (C++), starting from gfxstream.
  - `dsa/guest/`: the Android side: the agent (a system app), the hwcomposer, the HAL
    clients, and the image configuration.
  - `dsa/kernel/`: the guest kernel configuration (binder built in) and its build.
  - `dsa/apps/`: the default apps the image ships, as patches over pinned upstream sources
    (LineageOS apps and AOSP DocumentsUI) and the scripts that fetch and build them.
- `docs/INTENT.md`: why the project exists, decisions (D1 onward), rejected alternatives.
- `docs/RESEARCH.md`: the investigations behind decisions: what was checked, how, and what
  was found.
- `docs/SPEC.md`: requirements with acceptance criteria. `X-FR-*` and `X-NFR-*` are the
  shared core's, with the same number and text in both repositories (a core change edits both).
  DSA's own are `FR-*`, `NFR-*` and `PR-*`; DSX's are `L-*`, `W-*` and `G-*`.
- `docs/INTENT_legacy.md`, `docs/SPEC_legacy.md`: the VM structure `preview` ships up to 1.2.x,
  with the old IDs that existing test names use.
- `PROJECT.md`: the roadmap: what comes next, deferred work, and questions not decided yet.

The layout above is the agreed shape. Most of those folders do not exist yet; a folder is
created by the first change that puts real code in it.

## Repositories

DSA is one of several Desktop Subsystems. The others (DSL for Linux, DSW for Windows, DSG
for Apple systems) live in a second repository, and the code they all share is one core.
This file is shared by both repositories and kept identical in them (rule 5).

1. **Two repositories, two audiences.**
   - `thisisthepy/desktop-subsystem-for-android` (DSA): Android only. Its users and
     contributors are Android users.
   - `thisisthepy/desktop-subsystem-for-everything` (DSX): the other subsystems and the
     shared core. It started as a full copy of DSA on 2026-12-13.

   A DSA issue or pull request is solved in the DSA repository, and a DSX one in DSX. Never
   send a DSA contributor to DSX or mix the two in one pull request: the two user groups are
   very different, and their discussions must not run into each other.
2. **The target layout of each repository.** Besides the folders that already exist
   (`.github/`, `docs/`, `scripts/`):

   | Folder | DSA repository | DSX repository |
   |---|---|---|
   | `dsx/` | the shared core, synced (rule 5) | the shared core, the reference copy |
   | `subsystems/` | `subsystems/dsa/`: what only DSA needs | `subsystems/dsl/`, `subsystems/dsw/`, `subsystems/dsg/` |
   | `apps/` | apps taken from outside for the Android image, and DSA's settings for them | settings the subsystems share |
   | `patches/` | patches to the libraries DSA depends on | patches to the libraries DSX depends on |

   Until the code moves, DSA's code stays in `dsa/` as described under "Project". The move
   is its own task, and each folder above appears with the change that moves real code
   into it.
3. **The core (`dsx/`) is made of layers, one folder each.** The layers are those of the
   architecture shared by every subsystem, except the user's store services:

   | Folder | Layer |
   |---|---|
   | `dsx/kernel/` | the guest's real kernel as a host process: the new `arch/` and what builds the kernel, one folder per kernel (`dsx/kernel/linux/`) |
   | `dsx/process/` | the guest's user space as the host sees it: a host process for each guest process, and its lifecycle |
   | `dsx/syscall/` | system call delivery from a guest process to its kernel |
   | `dsx/memory/` | app memory and its return to the host |
   | `dsx/files/` | files and the host's file cache |
   | `dsx/hal/` | devices behind the HAL boundary: sound, camera, location, graphics, network, USB and the rest |
   | `dsx/window/` | one host window per guest window, and its title bar |

   A kernel's own source is not vendored ("Where files go" 3): a script fetches the pinned
   revision, and `dsx/kernel/` holds what the project writes for it. That is not a patch to
   a library, so it never goes under `patches/` (6).

   The protocol and other code every layer uses sit beside the layers in `dsx/`. What a
   subsystem must implement for itself depends on the core and stays in
   `subsystems/<name>/`. A subsystem never keeps its own copy of something the core has.

   **What the core has is used, by every subsystem** (owner, 2026-12-26). DSL kept a whole
   distribution in one sparse file of 1 TiB, although the core had the file system that the
   owner had chosen for every guest's files, and DSL's kernel was even built with it. Nobody
   had looked, and the review looked only at whether it started. So:
   - **Before the first line** of a subsystem's feature, its agent lists what `dsx/` has for it
     and which decisions in `docs/INTENT.md` (of both repositories) speak of it. A brief
     names them, or says that there are none and where this was looked up.
   - **The pull request has that list**: for each part of the core that touches the feature,
     used and where, or not used and why.
   - "Not used" has two good reasons: only another guest needs it, or it does not fit yet. In
     the second case the core is changed so that it fits. A second way beside it is not
     written, not even for the time being.
   - **The dispatching session checks the list against `dsx/` itself before merging.** Without
     the list, or with a second version of something the core has, the change goes back.
4. **Operating system differences are files, named the Kotlin Multiplatform way.** Inside a
   layer, the code common to every host has the plain name, and the code for one host or
   one family of hosts has the source set's name as a suffix, as Kotlin's coding conventions
   ask of multiplatform files:

   ```
   window.rs            every host
   window.linux.rs      every Linux host
   window.linuxX64.rs   Linux on x86_64 only
   window.mingw.rs      Windows
   window.macos.rs      macOS
   window.posix.rs      every Linux host and every Apple host
   ```

   The suffixes follow Kotlin Multiplatform's default source set names (`linux`,
   `linuxX64`, `linuxArm64`, `mingw`, `mingwX64`, `apple`, `macos`, `macosArm64`, `ios`,
   `android`, `native`, `jvm`, `wasmJs`), so the same name means the same hosts in Rust and
   Kotlin. `posix` is the one custom source set group: every Linux host and every Apple
   host, as `group("posix") { withLinux(); withApple() }`. Kotlin files use the same rule with source sets; Rust picks the file with
   `#[cfg]` and `#[path]` on the module. The common file never names an operating system
   API; only the suffixed files do. A difference between guests is not a suffix: it goes in
   that subsystem's folder under `subsystems/`.
5. **The core and this file are synced both ways.** `dsx/` and `AGENTS.md` are the same in
   both repositories.
   - Each repository changes them through its own pull requests, as usual.
   - The "Core sync" workflow of each repository reads the other repository's `develop`
     (both are public, so no credential is needed), takes the commits that touched `dsx/` or
     `AGENTS.md` since the last sync, and opens a pull request with them in its own
     repository. It runs when its own `develop` moves, and by hand right after the other
     repository merged a core change, since GitHub sends it no event for the other
     repository. The commits keep their author and message, and get a
     `Core-Sync-From: <dsa|dsx>@<commit>` trailer. Commits that carry that trailer are not
     sent back, so a change never echoes. When commits do not apply one by one (their branch
     settled a conflict in a merge commit, which is not replayed), the whole change since
     the last sync goes as one commit that lists them, with a trailer for each. A run fails
     when the two cores still differ afterwards (a merge commit changed files that no commit
     carries); those files are then carried by hand.
   - **A sync pull request is merged as soon as it appears.** It is never left open. The
     session that merged a core change runs "Core sync" in the other repository right away
     and merges the pull request it opens, in the same turn; a session that finds one open
     merges it before other work. The reason: while it waits, the two cores differ, and
     every further core change on either side makes the conflict larger.
   - A sync pull request is the bot's, not a contributor's. It is reviewed and merged in the
     repository it lands in. When both repositories changed the same lines, the conflict is
     resolved in that pull request, with DSX's core as the reference.
   - Do not edit `dsx/` or `AGENTS.md` in one repository to differ from the other on
     purpose. Something only one repository needs belongs outside `dsx/`, or in `PROJECT.md`
     and `docs/`, which are not synced.
6. **Patches to libraries we depend on go under `patches/<library>/`.** A guest's kernel is
   a layer of the core, not such a library: its code is in `dsx/kernel/` (3). Each library's
   folder holds the patch files and a `README.md` that already contains the pull request
   text for that library's upstream (title and body, in the upstream's own language and
   conventions), so the patch can be offered upstream at any time. The README says which
   upstream revision the patches apply to.
7. **DSA and DSX carry one version number** (owner, 2027-01-02). When one goes up, the other
   goes up to the same number with it. DSA's 1.x, which gets bug fixes only, counts on by
   itself.

## Spec Driven Development

1. **SPEC is the source of truth.** Before implementing a behaviour, find its SPEC ID. If
   none exists, stop and ask for one rather than writing the behaviour and a requirement for
   it in the same breath (2). Once it is agreed, it lands in its own commit, before the code.
2. **Never edit `docs/SPEC.md`, `docs/INTENT.md` or `PROJECT.md` without being asked to.**
   Not a requirement, not an acceptance criterion, not a decision, not a status. Propose the
   change, say what it costs and what it buys, and wait. This holds even when the change
   looks like a correction, and it holds hardest when the code cannot do what the document
   says: the requirement is not the thing that gives way. A requirement that moves whenever
   the code cannot meet it records nothing.

   Fixing an ID that points at a renamed test, or a link that has rotted, is not this.
   Changing what the project promises is.
3. If code and SPEC disagree, fix the code. If the SPEC is wrong, say so and ask; do not
   edit it and carry on.
4. Decision changes go to `docs/INTENT.md` first, then SPEC, then code, and the decision
   itself is the owner's to make (2).
5. When a requirement's acceptance criteria are verified, update its status (`Draft` to
   `Agreed` to `Done`) in the same change that proves it. A status is a statement about
   evidence, so this one follows the evidence rather than needing to be asked for; every
   other edit to those documents does. `Draft` to `Agreed` is the owner's agreement, not
   evidence, so it is never made on an agent's own judgement.
6. Resolved open questions are removed from `PROJECT.md` and recorded as decisions in
   INTENT and SPEC, once the question has actually been answered by the person who asked it.
7. **`PROJECT.md` is kept current by these events, without being asked each time.** Every
   release updates it in the release's own change: what the release finished leaves the
   roadmap (CHANGELOG keeps it). Work that is deferred, or a question left for the owner, is
   added in the change that defers or raises it, and other documents point to that entry
   instead of keeping lists of their own. Any other edit to `PROJECT.md` still waits to be
   asked for (2). Before this rule it went unchanged from 2026-11-08 past two releases,
   because nothing ever called for an edit.

## Branches

`develop` is where work happens. `preview` is where the next release is prepared: it is
made from `develop`, and its changes are merged back into `develop`. `release` and `main`
are produced from `preview` by `.github/scripts/release/sync-release.sh`, which strips
`PROJECT.md`, `AGENTS.md`, `CLAUDE.md` if present, and everything directly under `docs/`.
A file on `main` must therefore never depend on those documents; a comment may name them
only as being on `develop`.

1. **Publishing is one way: preview to release to main.** A push to `preview` runs "Release
   sync", which rebuilds `release` and opens a pull request from `release` into `main`. A
   person merges it. `main` only shows the published code. Never merge `release` or `main`
   back into `develop` or `preview`: their history contains the deletion of the planning
   documents, and merging it replays that deletion as if someone intended it.
   Releases are published by hand, never on a push. A release run from `release` is the
   reviewed release; one from `preview` is a pre-release or a Development build. Below 1.0
   both are pre-releases; from 1.0 only `release` may publish to the stable channel. The
   release workflow refuses any other branch, `main` and `develop` included.
2. **Start every branch and worktree from `develop`.** A worktree created from the default
   branch starts on `main`, which has neither the planning documents nor the recent work.
   Check with `git log --oneline -1` before touching anything. Merging `develop` in
   afterwards is not equivalent: the merge carries main's deletions with it.
3. `scripts/tests/planning-docs.test.sh` fails if those documents go missing, so the loss is
   caught rather than discovered weeks later.
4. **Every worktree builds into its own build directories.** Two checkouts sharing one
   build directory run each other's binaries. Never set `CARGO_TARGET_DIR` or a shared
   output directory anywhere that outlives a single command.
5. **Prune worktrees you are not using.** Android images, the kernel and gfxstream are large
   builds, and a forgotten worktree holds gigabytes. "Where files go" 6 says when.
6. **One worktree per agent, and never two workers in the same checkout.** Switching
   branches changes every file under that checkout, so a `git checkout` while an agent is
   working pulls the files out from under it.
7. **Work branches are named `feat/<topic>`.**
8. **Merge with `gh pr merge --delete-branch`**, then remove the local branch and its
   worktree. Do not trust the command's exit status for the cleanup: when `develop` is
   checked out in another worktree, `gh` fails while switching the local checkout and skips
   deleting the remote branch, even though the merge went through. So after every merge:
   1. Check the pull request is merged: `gh pr view <number> --json state` says `MERGED`.
   2. Delete the remote branch yourself: `git push origin --delete <branch>`, and confirm
      with `git ls-remote --heads origin <branch>` that nothing is left.
   3. Remove the worktree (`git worktree remove`) and the local branch (`git branch -D`).
      If Windows refuses because a file is still open, move the shell out of the folder,
      stop what holds it, and try again before the turn ends (`rd /s /q "\\?\<path>"` also
      handles paths longer than 260 characters). Reporting "the folder is left" does not
      finish the cleanup: a folder still there at the end of the turn is listed in the
      report, and the next session removes it first (see "Where files go" 6).
9. **Only `main`, `develop`, `preview` and `release` stay on the remote.** A branch merged into
   `develop` is deleted; its commits are in `develop`, so nothing is kept for it.
10. **Integrate on `develop` without waiting for CI.** Feature branches go into `develop` as soon as
    they are pushed; nobody waits for a pull request's checks. CI runs only on `develop`, and only
    when started by hand (nothing starts on a push to `develop`; Release sync starts on a push to `preview`), where the dispatching session builds and tests the integrated whole once and fixes what
    breaks there. Waiting for every branch's own run cost days of queues and conflicts.
11. **A feature branch is merged, or it keeps absorbing `develop`.** "Not merged yet" is never the
    whole decision: see "No-Drift Development".

## CI naming

Workflow files and names, in `.github/workflows/`:

- `test.yml`, "Test": the basic checks, by hand and on the release pull request into `main`.
  On that pull request, Test, Image test and Installer test wait for the owner to approve
  the run on the pull request page (the `run-tests` environment); rejecting it runs
  nothing. Development tests run only when started by hand, never on a push.
- `checks.yml`, "Checks": every development test in one run, each as a job calling its
  workflow; its inputs choose which. Prefer it to starting several runs.
- `release-sync.yml`, "Release sync": preview to main sync, through `release`; its script
  is `.github/scripts/release/sync-release.sh`.
- `test-<target>.yml`, "<Target> test": a special check for one target, such as
  `test-kernel.yml` for the guest kernel.

Job names are English sentence case and say briefly what the job does. Matrix jobs read
"<what> (<os>, <version>)". The same role keeps the same name across repos.

## Where files go

1. **Everything this project makes stays inside this repository.** Worktrees, experiments,
   probes, scratch files, build outputs, and anything downloaded to build or test with. Not
   `/tmp`, not a directory beside this checkout, not the home directory. The owner has to be
   able to find all of it in one place and remove it by removing one place.
2. Where inside:
   - worktrees: `.claude/worktrees/<name>/` (ignored by git);
   - throwaway work, probes and downloads: `.scratch/<name>/` (ignored by git);
   - what an experiment found: a section in `docs/RESEARCH.md` (on `develop` only), with
     the versions checked, the method, the results and the decision. The probe itself stays
     in `.scratch/` and is not committed;
   - build outputs: `target/`, `build/` and `out/`, where the tools already put them.
3. Upstream projects (AOSP, gfxstream, the WSL kernel, Waydroid) are not vendored. A
   script fetches the pinned revision into `.scratch/` and applies the patches this
   repository keeps. Waydroid's tools are GPL-3.0 and this repository is Apache-2.0, so no
   Waydroid code is copied in.
4. Caches a toolchain keeps for itself (`~/.cargo`, `~/.rustup`, `~/.gradle`, the Android
   build's own caches) belong to the tool and stay where it puts them. Downloading or
   installing a tool this project does not already use is not a cache: ask first, and put
   it inside `.scratch/`.
5. If a task seems to need a path outside the repository, ask before writing there. Being
   asked and told yes is the only exception, and it covers that path for that task.
6. **Clean up when the task is done, in the same session.** A task is done when its pull
   request is merged or the owner says it is finished. Then the session that ran it deletes
   the task's worktree and local branch, its `.scratch/<name>/` folders, and any build output
   it made. A downloaded build (Development builds, CI artifacts, installers, images) is
   deleted once a newer one is installed or the check it was for is over. What an experiment
   found goes into `docs/RESEARCH.md` first; the probe goes with the cleanup. The reason:
   on 2026-12-04 this repository held about 115 GB of finished work (504 `.scratch` folders,
   19 worktree folders no git worktree pointed at), because nothing said when to delete it.
   - Keep only what an unfinished task still uses, and say which task it is for.
   - Never delete keys, certificates or anything that may be the only copy (for example
     `.scratch/release-keys*`, `test_keys`, `*.key`) without asking the owner.
   - Every session starts by comparing `.claude/worktrees/` with `git worktree list`: a folder
     no worktree points at, or a worktree whose branch is merged, is removed before other
     work.

## Repository root

1. **Nothing new goes in the root without the owner's approval.** Not a folder, not a file.
   Propose it first: what it is, why it is needed, and why no existing directory can hold
   it. Then wait for the answer.
2. The approved root entries are:
   - folders: `.github/`, `dsa/`, `docs/`, `scripts/`, and the target layout of
     "Repositories" 2: `dsx/`, `subsystems/`, `apps/`, `patches/` (approved by the owner on
     2026-12-13; each is created by the change that moves real code into it);
   - files: `.gitignore`, `CHANGELOG.md`, `LICENSE`, `README.md`, `AGENTS.md`, `PROJECT.md`.

   A workspace manifest (`Cargo.toml`, `Cargo.lock`) is not approved yet. Rust crates keep
   their manifests inside `dsa/` until the owner agrees to a root workspace.

   Ignored local directories (`.claude/`, `.scratch/`, `target/`, `build/`, `out/`) are not
   part of the tree and are covered by "Where files go" above.
3. A crate, library or tool that needs a home goes inside the folder it belongs to
   (`dsa/host/core/`, `dsx/protocol/codegen/`), not beside it.
4. Scripts that only CI runs live in `.github/scripts/`. `scripts/tests/` is the one test
   folder outside `dsa/`.

## Background agents

These bind the agent and whoever dispatches it equally.

1. **A background agent never builds or tests on this machine.** No `cargo build`, `cargo
   test` or `cargo clippy`, no Gradle, no `test.sh`, and never the Android image, the guest
   kernel or gfxstream. Builds and test runs take most of the machine's cores and memory, and
   several agents running them at once stall the owner's own work, down to mouse clicks. A
   background agent merges its branch and leaves building and testing to CI on `develop` (4).
   The only exceptions are formatting (6) and the compile check script (7).
   Do not write a build or test command into a task prompt.
   Running the code on this machine (installing a build, booting it, checking it by hand)
   is done from `develop`, by the session that dispatches the agents, after the pull request
   is merged.
2. **A background agent never decides that part of its task is out of scope.** If the task
   says implement it, it gets implemented. No narrowing, no deferring, no "future work", no
   TODO standing in for the feature, and above all no writing that judgement into SPEC or
   INTENT as though it were settled.

   Disagreeing is allowed and wanted. Deliver everything else in full, then say in the final
   report what was not done and why. The failure is the silence, not the disagreement.

   **The final report is not a licence.** Saying what was skipped does not discharge the
   obligation to do it. That clause is for work that turned out to be impossible or blocked,
   not for work judged not worth doing. "Nobody asked for it" and "the task did not name it"
   are not blockers.

   **Nothing that the thing cannot work without is out of scope.** The deliverable is the
   working whole, not the part the task happened to name. A compositor that compiles but that
   no host process starts is not delivered. The test is whether someone can use what you
   built without writing the missing piece themselves.
3. **Whoever reads the report is bound by the same rule.** An "out of scope" in a report is
   not an answer to be relayed onward; it is a thing to send back. A report of deleted code
   comes with the list of "Removing or replacing code" 1, and is not accepted without it.
4. **A background agent never waits on, watches, starts or re-runs CI, and never merges just
   to get a CI run.** It finishes when its change is merged and reports what was not verified.
   The dispatching session checks CI and screenshots on the newest `develop` commit, and sends
   failures back.
5. **A background agent never touches the owner's desktop.** It never launches, focuses,
   closes, resizes or captures an app or window on this machine, including DSA and Windows' own
   apps, because the owner is working at that desktop. It verifies from CI artifacts. The
   dispatching session says so first before it installs or launches anything on the PC.
6. **Run `cargo fmt` on the crates you changed before you push.** It is an exception to
   (1): it rewrites only whitespace and line breaks, takes seconds and barely loads the
   machine. CI checks formatting first, so a branch pushed unformatted never reaches its real
   tests. Run it in your own worktree only.
7. **Check that your change compiles before you push, through `scripts/compile-check.ps1`
   only.** It is the other exception to (1), approved by the owner on 2026-11-08: `cargo
   check`, `cargo clippy` and `dotnet build` of the crates and projects you changed, and
   (approved on 2026-12-19) its `kernel-c` kind, which compiles the kernel C and assembly
   files you changed under `dsx/kernel/linux/` in the build environment that
   `scripts/kernel-toolchain.ps1` makes inside `.scratch/`. The script runs them on four
   cores each at the lowest priority and at most two at a time across all worktrees (approved on
   2026-12-25; of the kernel's kind one), so the owner's work keeps the rest of the machine; never run those commands any other way. Running tests,
   `cargo build` of binaries for use, Gradle, Swift, the Android image, a link of the guest
   kernel and gfxstream stay forbidden. A clean check is not a test result: CI still decides.
8. **No avoidable cost, and none hidden.** Take the event the OS, the framework or the guest
   already gives over polling for the same fact; no timer, periodic query, cache or fixed
   delay that stands in for an event or papers over a cost; no extra thread, process, copy or
   resident memory the feature does not need. Meet the SPEC's wording exactly, not
   approximately. Every brief says this, and every agent works to it.
9. **A disclosed compromise is sent back, not merged.** Before merging, the dispatching
   session reads every "not verified", "limit", "trade-off" and "the owner decides" item in
   the report. One that is a shortcut in the design (polling where an event exists, a cache
   or delay hiding a cost, a missing fallback, a test changed instead of its cause, a
   requirement met only approximately) goes back to the agent to be removed. Saying it in the
   report does not make it acceptable (2), and passing it on to the owner as a caveat is the
   same failure. Only a limit that truly cannot be removed goes to the owner, with why, and
   the work is not called done. On 2026-12-05 a merged change polled the screen orientation
   and cached it for 100 ms although every host sends an event when the screen turns, and the
   report said so.
   On `develop`, "No-Drift Development" decides where it is removed: a compromise that affects
   no other feature is merged and removed on a new branch at once, and it is still not called done.

## Window behaviour changes

Window sizing, maximize, restore, snap, edge drags, moves between monitors and the
compositor that draws them (`dsa/host/core/src/compositor/`, the platform compositors and
window code) share one code path, so a fix for one case easily breaks another. These rules
come from 2026-11-22, when a dozen window pull requests in two days, each from a different
agent with its own idea of the original behaviour, left the windows worse than 1.0.

1. **One agent at a time.** Never run two agents on window behaviour in parallel.
2. **The brief states the whole behaviour.** What must change, and what must stay as it is
   in 1.0.0, for every case in SPEC FR-4 (on `develop`): maximize and restore, the size
   limit, edge drags, moves between monitors. "The original behaviour" means 1.0.0 unless
   the owner says otherwise; an agent never picks its own baseline from the history.
3. **Verified on the PC before it is called fixed.** The dispatching session installs the
   build and runs `scripts/window-capture.ps1` on the main and the secondary monitor, and
   compares the captures with 1.0.0. Until then the change is "merged, not verified".
4. **A requirement does not move to fit the code.** If SPEC and the owner's description
   disagree, ask; do not edit FR-4 to match an implementation.

## Removing or replacing code

These come from 2026-12-23. Taking the VM out of the Windows host on 2026-12-20 also took out
features that have nothing to do with a VM: the add-on disk (Google Play, ARM translation),
the reasons a boot stalls or virtualization is off, freeze, the power hints. Hiding `su` was
never carried to the new kernel. The work had been sorted by the file the code sat in ("the VM's
modules"), not by what it did for the user. The traits' default methods did nothing, so a
launcher without a feature still compiled. Its tests were deleted with it. The dispatching
session looked at the build and the boot, and passed over a commit body that named the loss.
Nobody noticed for three days, until the owner asked.

1. **List behaviours, not files, before anything is deleted.** The list has a line for each
   thing the code does that a user, an app or another part can notice: a feature, an event, a
   message, a setting, a reason shown, a limit, memory given back. Each line gives its SPEC
   item (or says that it has none), where it lives after the change, and the test that holds
   it there. The list goes into the pull request. Code that sits in a part to be removed is
   not removable for that reason.
2. **"Only the old structure needs it" has to be shown.** Say what a user would lose without
   it. If the answer is a behaviour the SPEC or 1.0.0 has, it is moved, not deleted. A brief
   never calls something removable before its SPEC item was read, and an agent that finds such
   an error in its brief stops there and says so.
3. **The new home comes first.** Code goes only when its behaviour works in its new place, in
   the same pull request or an earlier one that is merged. A gap that is meant to be filled
   later is not deleted yet.
4. **What is missing does not compile.** A trait that a host or a launcher implements has no
   default method that quietly does nothing or answers "not supported". One that truly has
   nothing to give says so in its own code, with the reason.
5. **A test is deleted only with its successor named.** The list of (1) has every deleted or
   renamed test, with the test that now covers the same behaviour, or why the behaviour is gone.
   A test the SPEC names is never left without one: a rename changes the name in the SPEC in
   the same pull request, and a requirement without a test goes to the owner.
6. **The dispatching session checks the list itself before merging.** It compares the list with
   the deleted lines, the deleted tests and the SPEC items they name, and reads every "removed"
   in a commit body as a question. A build, a boot and a green CI do not answer it: they cannot
   show a feature that is gone together with its test. Without the list, or with a line that has
   no new home, the change goes back.
7. **A replacement is finished when it does what the old one did.** Before a part of a new
   structure is called done, it is compared with 1.0.0 and with each SPEC item it carries,
   including what the structure promises (no second copy of a file, memory given back, events
   and no timers). A promise that was not measured or tested stays open in `PROJECT.md`, by
   name.

## Answering the owner

These come from 2026-11-22, when a session answered from its own summary instead of the
sources: it called an installed app missing, measured the wrong kind of focus for an issue,
quoted figures from before 1.0 as current, and made issues when asked for pull requests.

1. **Read the source before answering about it.** An issue: its title and its last comment.
   A behaviour: its SPEC item and the owner's own description. A summary of the
   conversation is not a source.
2. **The baseline is 1.0.0.** Compare with 1.0.0 and what came after it. History from
   before 1.0 is not brought up unless the owner asks for it.
3. **Do what was asked, the way it was asked.** "Make a PR" means a work branch and a
   pull request, not an issue. If the asked way cannot work, say so in one line and ask;
   never substitute another mechanism.
4. **Check that a lookup found the thing asked for** (the exact app, package or window)
   before reporting it as found or missing.
5. **Use the owner's words for a behaviour.** Do not restate it in your own terms; a
   rewording that changes the meaning is how a wrong fix gets briefed.
6. **Answer first, then work.** When the owner asks or objects, reply to that in words before
   any tool call that changes something (a commit, a revert, a push, a build, an install).
   Say what you will do and wait when the next step is the owner's choice. On 2026-11-23 a
   session started reverting a merged change while the owner's question was still
   unanswered.
7. **Look for the better way before asking, not after.** A question to the owner comes with
   the research already done: the other ways to meet the same need, what each costs, which
   of them keep the SPEC as it is, and which one to take. First look for a way that needs no
   exception to a requirement; ask for an exception only after showing that no other way
   works, and say what was checked. Never ask whether to research further: if a better way
   may exist, look for it, then ask once with the result. When the research leaves one way
   that fits the SPEC, take it and say so instead of asking. On 2026-12-17 a session asked
   for an exception to FR-28 (a network device in the guest kernel), and the way that needs
   no exception was found only after the owner told it to research.
8. **Judge a trade-off against the whole intent before asking.** When a choice would give
   up part of a goal, first restate the project's purpose and every condition it must meet
   (INTENT §1 and §2, and the conditions of the decision involved, such as D1's
   compatibility, memory and sandbox), then weigh each option against all of them. An option
   that gives up one of those conditions or a hard constraint is not a recommendation: it
   shows that the search is not finished. Look for the way that keeps every condition, often
   one level lower (in `arch/`, in a hook the upstream already has), before offering the
   owner a choice between two losses. Ask only when that search fails, and say what was
   checked and which condition each remaining option costs. On 2026-12-20 a session asked
   whether to run the macOS guest kernel with 16 KiB pages, which breaks app compatibility,
   as the only alternative to a VM, which D1 removed. Only after the owner told it to restate
   the project's purpose did it find the way that keeps 4 KiB pages.
9. **When only two options with a trade-off seem left, reason dialectically.** Take one as
   the thesis and the other as the antithesis. For each, write down what it keeps and what
   it gives up, and find why each loss happens: the mechanism or assumption that forces it.
   Then build the synthesis: a third design that keeps what both keep, by removing or moving
   the cause of each loss rather than choosing between the losses. In the 16 KiB case, the
   thesis (a 16 KiB kernel) kept "no VM" and lost compatibility because the kernel's own
   mappings had to match the host's page; the antithesis (a 4 KiB kernel in a VM) kept
   compatibility and lost "no VM" because only a VM gave 4 KiB mappings. The synthesis
   keeps 4 KiB guest pages and makes only the kernel's own mappings 16 KiB-granular. Bring
   the owner the synthesis, or, if none holds, the thesis, the antithesis and why each
   attempted synthesis failed.

## When something breaks

Finding why a feature fails is half the answer. The other half is when it broke: which change
added the code that breaks it. Without that, the same kind of change breaks the next feature,
and nobody can tell a regression from something that never worked. On 2026-12-07 the owner had
to ask "what was changed to cause this?" after an idle memory report and a hung app were
explained without the commits that caused them.

1. **Every investigation of a broken feature names the commit that broke it.** The commit, its
   pull request, and the lines in it that cause the failure. A cause without that commit is not
   a finished answer.
2. **Find it from the history and the evidence, not by guessing.** Read the history of the code
   involved (`git log -L`, `git log -S`, `git blame`), compare with the last release or
   Development build where the feature worked (1.0.0 or later), and use the CI runs and builds
   that already exist. A background agent never builds old versions to bisect on this machine
   ("Background agents" 1).
3. **Say which of three it is.** A regression (it worked, and this commit broke it), a fault
   that was there from the start (the commit that added it, and why it did not show earlier,
   such as another fix that let the app reach it), or a fault upstream (the upstream commit or
   the pinned revision, and when DSA took it in). When the evidence cannot decide, say what is
   missing instead of picking one.
4. **Every brief for a bug asks for this, and every report gives it.** The fix's commit body
   and pull request name the breaking commit.

## Writing

The house style is `docs/style/writing.md` in `thisisthepy/pythonx-compose`, on its
`develop` branch
([source](https://github.com/thisisthepy/pythonx-compose/blob/develop/docs/style/writing.md)).
It is the standard for every document here: README files, the planning documents, doc
comments. In short:

- Present tense for what is true now. What is not done carries its status and the issue that
  tracks it, so a plan never reads as shipped.
- Short, plain sentences, one idea each. A rule or a limitation comes with its reason.
- English and Korean say the same things in the same order, written naturally in each
  language rather than translated word for word.
- Korean user docs (`docs/locales/`) use 합니다체; internal docs use 한다체.
- Code, commands, file names and identifiers keep their original spelling, in code format.

Apply it to the lines you write or change. A whole-document rewrite is its own task, not a
side effect of an unrelated edit. The rules below come on top of it.

1. **Never use em dashes.** Not in docs, code comments, commit messages, pull request text or
   UI copy. Use a comma, a colon, parentheses, or start a new sentence. Hyphens in compound
   words and en dashes in numeric ranges are fine. `scripts/tests/no-em-dash.test.sh` checks
   it.
2. Language: `README.md` is English, with its translation in `docs/locales/README_ko.md`.
   The internal planning documents (`PROJECT.md`, `docs/INTENT.md`, `docs/SPEC.md`,
   `docs/RESEARCH.md`) are
   Korean. Code, code comments, scripts and this file are English.
3. **README files never link the planning documents.** They are stripped from `main`, so the
   link would point at nothing for most readers.
4. **Never cite SPEC or INTENT from code.** No `(SPEC PR-2)`, no `INTENT D7 needs this`, in
   comments, error messages, log lines or assertion text. Those documents are stripped from
   the published branch, so a citation points at nothing for most readers, and it goes stale
   the moment a requirement is renumbered. Say the actual reason instead:
   `"schema hash mismatch (PR-2)"` becomes
   `"the agent was built from a different protocol definition (hash 1a2b, expected 3c4d)"`.
   The test is whether someone with no access to the planning documents can act on what you
   wrote.

   Two exceptions, both deliberate: **commit messages and pull request text** may reference
   requirement IDs, because they are addressed to people working in this repository, and
   **test names** (`pr2_mismatched_schema_hash_is_rejected`) keep theirs, because the
   traceability from a failing test to its requirement is the point of the TDD rules below.
   Anything a test *prints* follows the rule above.
5. **Trademarks.** The product is "Desktop Subsystem for Android" or DSA. Never name it, a
   component, a binary or an icon with "Windows" or another Microsoft mark, and never put
   "Android" first in a name. The first mention of Android in a user-facing document is
   "for Android™", and the document carries "Android is a trademark of Google LLC."
6. **Python-side tooling in examples is uv, ppp (pypackpack) and tcl (toolchain-lite) only.**
   Never `pip install`, `python -m pip` or a bare `python3 script.py`. The reason is one
   toolchain story across the thisisthepy projects.

## Test Driven Development

SDD says what to build; TDD is how it gets built. Tests come from SPEC acceptance criteria,
so a requirement without a test is not done.

1. **Red, green, refactor.** Write the failing test first, make it pass with the simplest
   change, then clean up with the test still green.
2. **Name tests after the requirement**: `pr2_mismatched_schema_hash_is_rejected`,
   `fr10_closing_last_window_enters_doze`. A reader should be able to go from a failing test
   to the SPEC line it defends.
3. **No production change without a test that would have caught its absence.** A bug fix
   starts with a test that reproduces the bug.
4. **Commit order**: the test and the code that makes it pass go in the same commit (the tree
   must build green at every commit). Say in the commit body which SPEC criterion it covers.
5. **Test through the public surface**: the protocol, the host's API, the agent's control
   channel. Do not assert on internals that the SPEC does not describe.
6. **Fakes, not mocks of our own protocol.** Use the in-memory transport and assert against
   the checked-in protocol vectors, so the Rust, Kotlin and C++ sides stay in lockstep.
7. **Performance is a test too.** NFR budgets are measurements with recorded numbers and the
   environment they were taken in.

Not everything can be automated. IME behaviour, resizing and the clean install are manual
checklists (SPEC §6). When a requirement can only be checked by hand, say so in the SPEC item
instead of leaving it untested silently.

## No-Drift Development

SDD says what to build, TDD how it gets built, and No-Drift Development (NDD) when it joins the
rest. Several agents change `develop` at once, so a branch that lives apart becomes harder to merge
every hour. A feature branch therefore never drifts: it is merged, or it keeps up.

1. **Decide the same turn.** When a branch is finished but not perfect, choose one of the two below.
   "Do not merge it yet" is not a decision by itself.
2. **Merge, and fix on a new branch.** This is the default. The branch goes into `develop` right away.
   What is still missing is solved on a new branch from `develop` with a new pull request. The merged
   pull request names what is missing, and `PROJECT.md` lists it until the new one is in.
3. **Absorb, only when merging would hurt others.** That is when the change does not work at all, or
   when what it lacks can affect other features that are being added. The branch stays open and
   merges `develop` into itself (never a rebase) whenever `develop` has moved, at the latest before
   each CI run and at the end of each turn of work on it. Conflicts are settled then, while they are
   small, so that the branch merges at once when it is ready.
4. **A failure is first shown to be the branch's own.** One that `develop` has fixed already only says
   that the branch did not absorb.
5. **Only for `develop`.** `preview`, `release` and `main` keep their own rules ("Branches" 1).

## WSA as the baseline

WSA's user experience is the floor, not the model. Everything WSA offered is provided, and
DSA improves on it.

1. **Never drop or restrict a WSA capability on your own judgement.** If WSA had it, DSA has
   it, at least as well.
2. **Take only what WSA did better.** Where WSA was worse than DSA's design, keep DSA's
   design. Copying a WSA weakness is a regression, not parity. Example: WSA's "as needed"
   mode stopped Android after the last window closed, so the next app waited for a cold boot.
   DSA already returns idle memory while Android dozes and opens apps at once, so that mode
   was removed rather than copied.
3. **Check every default against INTENT before it goes into SPEC.** A WSA behaviour that
   works against a DSA goal (apps open without waiting for a boot, Doze as the idle state,
   small memory) is never a default. Propose it to the owner as an option first, with what it
   costs.

## Hard constraints (INTENT §2)

Never introduce anything that violates these. If a task seems to require it, stop and ask.

- **Open source only.** No Microsoft WSA binary, modified or not, and nothing whose licence
  cannot ship beside Apache-2.0.
- **One host window per Android task.** No phone-frame emulator window showing the whole
  Android screen.
- **No WSLg in the display path.** No Weston, no RDP, no XWayland between a task and its
  window.
- **Idle memory must be reclaimable by the host.** Nothing that pins guest memory while idle.
- **Trademark rules** as in Writing (5).
- **No Google Play services or store shipped by the project.** Leave them as a user's choice.

## Architecture rules

- **Two structures, one per branch.** `preview` (1.2.0) keeps today's structure: the
  dedicated VM below, and 1.2 is its last minor (v1). `develop` (2.0) builds the new one: the guest's real kernel as one
  host process, and every guest process as a host process with its own isolation
  compartment (D1). A bug fix for the VM goes to `preview`; work on the new structure goes
  to `develop` and never back into `preview`. When 2.0 ships, `preview` is split off as
  `preview-v1` and keeps 1.2.x going for about a year. The code that carries a VM user's
  `/data` into the new structure lives there, never in `develop`.
- **The new structure (D1), on `develop`.** No VM. The real kernel runs as a host program
  (`dsa-kernel.exe` on Windows); only its `arch/` is new, and everything above it (VFS,
  network, scheduler, memory management, SELinux) stays the real kernel's. Each Android
  process is one host process, and its compartment (WHP on Windows, Hypervisor.framework on
  macOS) runs the app's code unmodified and sends every `syscall` to the kernel process.
  App memory is the host process's ordinary memory: no reserved memory, no memory limit, no
  guest zram. Files use the host's cache, so there is one cache. Devices are reached by host
  calls behind the HAL, so an app uses a device as any host program does: host sockets for
  the network, host files for sharing, and a USB device opened on the host when the app
  opens it and released when it closes it. There is no step that hands a device over, no
  per-device consent and no virtual hardware; whether two programs can share a device is
  the host OS's own rule. The sandbox has three layers: the guest kernel between apps and
  the system, the compartment between apps and the host, and a low-privilege token (such as
  AppContainer) between the kernel process and the host. Never add a VM, a compatibility
  layer or a snapshot to it.
- **A dedicated VM, not the user's WSL (D1 in `docs/INTENT_legacy.md`), on `preview`.** Android runs in its own
  lightweight VM, created through HCS with WSL's memory return settings. Never change the
  user's `.wslconfig`, WSL kernel or WSL distributions.
- **The project ships the kernel (D2).** The guest kernel has binder built in and ships with
  DSA. Never require a user to build or replace a kernel. Do not look up unexported kernel
  symbols at run time. Do not depend on ashmem; use memfd.
- **Display path (D3).** Freeform tasks, a custom hwcomposer that hands each task's layers to
  the host, and a host compositor that owns one native window per task. Control messages go
  over the control channel, never over adb.
- **Graphics (D4).** Every app's OpenGL ES driver is ANGLE. Vulkan runs on the host through
  remoting. The dxg path is not used: it belongs to a VM, and the new structure has none.
- **The boundary is the HAL (D5).** The kernel, ART and the framework stay in the guest.
  Devices move to the host behind guest HAL services. On `preview` they send generated
  protocol messages over vsock (hvsocket on Windows); on `develop` the kernel process calls
  the host directly. Never hand a guest system call to the host kernel in place of the
  guest kernel; on a Linux host, only calls the guest kernel has already checked pass
  through (D1).
- **The host is the shell (D6).** No launcher, no SystemUI, no keyboard app in the guest
  image. Text input goes through the host IME and the agent's `InputConnection`; never
  round-trip composition through a guest keyboard.
- **Lifecycle (D7).** Doze is the idle state. Freeze is opt-in. Do not add a code path that
  freezes the guest by default.
- **Platform neutral core (D13).** The protocol, the guest and `dsa/host/core/` never name a
  host OS API. Everything platform specific is under `dsa/host/platform/<os>/`. In the
  shared core (`dsx/`), the same line runs between a layer's plain file and its suffixed
  files ("Repositories" 4): the plain file is the core, the suffixed files are the adapters.
- **Policy in core, adapters thin (D13).** A behaviour that does not depend on the OS lives
  once in `dsa/host/core/`, and every platform calls it. Examples are resize pacing, title bar
  rules and layout, memory sizing and growth, image selection, boot planning and session
  lifecycle. `dsa/host/platform/<os>/` holds only what must touch that OS: its window system,
  its hypervisor, its devices, its files and its service manager. It turns those into the
  core's types and calls.

  The reason: the same logic written two or three times drifts. A fix then reaches one host
  and not the others.

  1. **Start from Windows.** Windows is the most complete host. Before writing a behaviour
     for macOS or Linux, find the Windows implementation, move its OS-neutral part into core
     with tests showing Windows behaves as before, and call it from the new platform. Never
     write a second version from scratch next to the Windows one.
  2. **Do not cross the line in either direction.** Core never names an OS API, never takes
     an OS handle and never branches on the platform (`cfg(target_os)`). A platform crate
     does not keep its own copy of a rule, a state machine, a queue, a formula or a localized
     string that another platform also needs.
  3. **When the line is unclear, draw it first.** Write down the core trait or function and
     what each platform supplies before writing the code. An OS difference goes in the
     platform's adapter as data or a trait method, not in core as a branch.
  4. **Review checks it.** A change that adds platform-side logic another platform already
     has, or OS-specific code in core, is sent back like a failing test.
- **One protocol definition (PR-2).** Codecs are generated, never hand written. Every
  connection checks the protocol version and schema hash.
- **Crash isolation (NFR-5).** A bad message or a dead guest never takes the host process
  down. Report it and keep running.

## Commits

- **One logical change per commit.** Split work by feature or requirement. Do not mix SPEC
  edits, refactors, and features in one commit.
- Subject format: `<Type>: <imperative summary>`
  - `Feat`: new functionality
  - `Fix`: bug fix
  - `Refactor`: behaviour-preserving code change
  - `Docs`: README, PROJECT, INTENT, SPEC, AGENTS.md
  - `Test`: tests only
  - `Chore`: build, tooling, dependencies, config
- Reference SPEC IDs in the subject or body when relevant, e.g.
  `Feat: Reject a connection whose schema hash differs (PR-2)`.
- **Do not add `Co-Authored-By` trailers or any AI attribution** to commits or pull request
  descriptions.
- Commit only when asked, or when a task explicitly includes committing. Never force-push or
  rewrite published history without permission.
- Do not commit `.DS_Store`, build outputs (`target/`, `build/`, `out/`), downloaded
  upstream trees, or system images.

## Verification

- **Every supported Android release, not only the newest.** `dsa/android-versions.json`
  lists them (16 and 17), and a release makes the images of each for x86_64 and arm64. A
  Development build makes only the newest Android's image for one architecture, so a change
  to the image, its SELinux policy or its file lists that works there can still break the
  others: 1.0.1's first release runs failed twice on Android 16 (a type only Android 17
  declares, a folder only Android 17's system has). Check what a change names against each
  release, give the image tests each release's case, say so in every brief that touches the
  image, and run the Image test with `android: all` before a release.
- **Every processor the image is made for, not only the one that boots in CI.** A change to
  what goes into the image is checked for x86_64 and for arm64, on each Android release. A
  file built once and used for both has a test showing it holds no native code, or takes its
  native code from a build for that processor. A pull request names each processor it did not
  check, and one that changes the image goes into no release before the Image test passes with
  `android: all`. The reason: 1.1.1's arm64 image of Android 17 carried a Bluetooth app built
  only for x86_64 and could not start. The pull request that added it said it had been neither
  built nor tested and never mentioned arm64, and it was merged all the same.
- **A change to what a shared value means is followed into every processor's own code.** When a
  change gives a pointer, a field, a structure or a default another meaning, or relies on a
  feature the platform has, look for its users in the code only x86_64 and only arm64 compile
  (`#ifdef CONFIG_ARM64`, `arch/arm64/`, `target_arch`), in our code and in the upstream source
  it touches, and change them in the same pull request. If the feature is off on one processor,
  the change makes it work there too. What can be caught by a build or a test gets one that
  runs on both processors: a note in the pull request stops nothing. The reason: on an ARM64 PC
  7 of 15 boots panicked because a patch to neutral VMBus code changed a parent pointer that
  only the arm64 PCI code reads as another type, and memory never grew there because arm64
  turned the hot-add it relied on off.
- A milestone is complete only when its SPEC acceptance criteria pass. Report failures with
  actual output; do not mark items `Done` on assumption.
- Manual checks (SPEC §6) run on an installed build on real Windows hardware, and the result
  is recorded with the build and the machine.
- Performance claims (frame time, CPU, memory, start time) require measured numbers, recorded
  alongside the relevant SPEC item with the environment they were taken in.
