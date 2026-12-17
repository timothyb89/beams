# beam-bootstrap

The Beam side of Teleport Beams. `beams ssh` copies this binary onto a new
Beam as `~/.beams/runtime/bin/beam-bootstrap` together with a packed
launch, and runs `launch start` as the interactive command. Everything a
Beam starts with (packages, files, repo clones, toolchains, hooks) comes
from that launch's profile (`../environments/`,
`../docs/development/launches.md`); this binary has no fixed startup of
its own.

## What it does

- **Launch runtime.** `launch start` starts the daemon under `beamctl`,
  submits and stages the launch, installs Zellij (a pinned, verified
  release, `src/install/zellij.rs`) while pre runs, and opens the
  per-launch Zellij session; `launch shell` is that session's shell
  wrapper. See "Daemon launch execution" below.
- **Daemon** (`beam-bootstrapd`). Runs launches and templated tasks,
  serves the TUI, the workstation bridge (requests, forwards, copies,
  launches), the SSH agent relay and host key lookups.
- **Task templates** (`src/tasks/`): `clone-git-repo`,
  `checkout-pr-worktree`, toolchains, `install-starship`, code-server,
  `wait-ssh-agent`. Profiles use them as `template = "..."`.
- **TUI** and the Beam-side **`beams fetch`** CLI.

## Building

No Rust toolchain ships on a stock beam, so build this on a machine that has
one (this sandbox, or your workstation) and copy the binary over, or build
it in place after installing Rust yourself.

### From a Linux machine (e.g. this sandbox)

```sh
# one-time, if this beam doesn't have Rust yet
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain stable --profile minimal
sudo apt-get install -y gcc   # cargo needs a linker
source "$HOME/.cargo/env"

cd bootstrap
cargo build            # debug build: target/debug/beam-bootstrap
cargo build --release  # release build: target/release/beam-bootstrap
```

### Cross-compiling from macOS (or anywhere else)

Beams run Linux, so building directly only works when you're already on
Linux. From macOS - or to get a statically linked build with no glibc
version to worry about, even from Linux - cross-compile instead:

```sh
# one-time setup
rustup target add x86_64-unknown-linux-musl
cargo install cargo-zigbuild
pip3 install ziglang   # or `brew install zig` - cargo-zigbuild just needs
                        # a `zig` toolchain available one way or the other

./bootstrap/build-cross.sh
```

Produces `bootstrap/target/x86_64-unknown-linux-musl/release/beam-bootstrap`
- a statically linked ELF binary, runnable on any Linux beam regardless of
its glibc version. `client/src/stage.rs` looks for a build at this path
first when assembling what to copy onto a beam, falling back to a native
`target/release`/`target/debug` build (and refusing to ship anything that
isn't actually a Linux ELF binary - e.g. a stray native macOS build sitting
at the fallback path).

## Running

Every command is a subcommand (`beam-bootstrap --help`). In a launch's
Zellij session `beam-bootstrap` and `beams` are on `PATH`
(`~/.beams/runtime/bin/`, after the profile's own `[shell] path`).

### On-demand templated tasks

`src/tasks/` holds templated tasks that take runtime params (see
`docs/designs/DESIGN.md`'s "Templates vs. instances"); profiles run them as
launch nodes.
Two ways to reach them - directly (no daemon involved), or through the
daemon (see "Daemon" below):

```sh
./target/debug/beam-bootstrap list-tasks
./target/debug/beam-bootstrap run-task clone-git-repo --repo <url-or-path> --dest ~/projects/core
./target/debug/beam-bootstrap run-task checkout-pr-worktree --base ~/projects/core --pr 1234 --dest ~/projects/teleport-1234
```

Each runs exactly one task in-process - no dependency resolution against
other tasks (so run `clone-git-repo` against `--base` before
`checkout-pr-worktree` depends on it having happened). Idempotent: re-running `clone-git-repo` against an existing
checkout, or `checkout-pr-worktree` against an existing worktree, is a
no-op.

Built-in template names and parameter schemas now live in
`protocol/src/task_catalog.rs`, shared with the workstation's offline
`beams config validate/explain` compiler. Bootstrap coverage tests check
that catalog against actual instantiation and the task CLI. Runtime
implementations and scheduling remain here; compiled launch plans
(with custom script templates) run through the daemon or the foreground
executor below. See
[the launch developer guide](../docs/development/launches.md) for the
compiler contract and next execution milestones.

### Verified launch archives

`beam-bootstrap launch unpack --archive PATH --descriptor PATH --output DIR`
verifies a client-packed tar or gzip tar and publishes private staging
atomically. The descriptor binds bytes/SHA-256 to a launch UUID, plan digest
and phase; the archive's `bundle.json` describes selected payload entries.
It never installs over live targets or starts a daemon.
The receiver must already be present; first-runtime delivery is pending.

Entries must match the declared paths, kinds, sizes, modes and hashes.
Traversal, external/dangling symlinks, hardlinks and special files are
rejected. Files/directories in published payloads are read-only. A retry
against existing staging verifies its receipt and contents rather than
replacing it. A failed receive leaves no published staging.
See the [developer guide](../docs/development/launches.md) for pack/unpack
examples and the distinction between artifact readiness and installation.

### Foreground launch execution

After unpacking to `STAGING/pre`, execute the declared pre graph:

```sh
beam-bootstrap launch run-phase --launch launch.json --staging STAGING --phase pre
# After packing/uploading/unpacking the post bundle to STAGING/post:
beam-bootstrap launch run-phase --launch launch.json --staging STAGING --phase post --headless
```

This opt-in command uses the existing dependency-driven executor and emits
JSON-lines `task_status` events on stdout, with bounded stdout/stderr
subprocess progress. It exits 0 on success, 1 on failure. It installs
selected packages/files and executes hooks; it does not start Zellij or
restart the daemon. Post requires the same launch's successful pre receipt
and explicit `--headless`. Actual shell/TUI readiness signals and daemon
broadcasts are pending, so this is a development/headless execution path.
Shell PATH directories and hook environment are prepared; shell spawning,
login-shell changes and specialized native installer configuration remain
later work.

Staging is verified against the launch UUID/plan digest before tasks run.
File copies merge directories, preserve ordinary modes/internal links and
skip matching leaves. `overwrite = "deny"` rejects differing leaves,
`backup` preserves them in UUID-named sibling backups, and `replace`
replaces files/links without deleting existing directory trees. Destination
parents must be real directories. `mode = "link"` points into the immutable
staging generation, which must be retained while those links are in use.
`~/.ssh` and `~/.claude` support directory merges but cannot be replaced
wholesale.
Destinations requiring root are not handled by this file adapter.

Hooks run with declared argv, defaulting to their extracted script's
directory. `BEAMS_SCRIPT_DIR` and `BEAMS_SCRIPT_ROOT` locate bundled helpers;
`${beam.home}` and `${beam.launch_id}` expand on the Beam. Profile/task env
and configured PATH apply to hooks. Hooks get the agent relay as
`SSH_AUTH_SOCK` unless the profile or task sets one, and otherwise inherit
the caller's environment. Bundled helpers are read-only; write output to a target path.

State defaults to `~/.beam-bootstrap/launch-state/` (`--state-dir` overrides
launch/hook state). A per-launch lock prevents overlapping phase attempts.
Completed unchecked hooks skip within that launch; `rerun = "on-change"`
also reuses successful content/configuration records across generations.
`check` probes desired state on every attempt and after execution. Failed
attempts can retry; interrupted unchecked hooks require
`--retry-interrupted` after reviewing their effects. A failed pre retry
revokes its success receipt, blocking post. Missing staging blocks only
artifact-dependent tasks; unpack it and retry. Foreground progress is not
retained as reconnectable task snapshots; the daemon path below is.

### Daemon launch execution

`beam-bootstrap launch submit --launch launch.json --staging STAGING
[--headless] [--no-follow] [--socket PATH]` hands a launch to the running
daemon, which accepts it durably (by launch UUID and plan digest), runs pre
then post on its shared executor resources, and waits for external
conditions instead of failing: `launch signal --launch-id ID --condition
artifact-ready:pre|artifact-ready:post|interface-ready` releases one (the
daemon verifies staging itself first). `launch status [--launch-id ID]
[--json]` prints the retained snapshot; `launch retry --launch-id ID
[--retry-interrupted]` reruns a failed launch, or one a daemon restart left
interrupted. `launch ready --component shell|tui [--launch-id ID]` reports
an interface component (default launch `$BEAMS_LAUNCH_ID`; without one it
does nothing): an interactive launch releases `interface-ready` once both
have, which `launch shell` and the TUI do on their own. `launch receive --launch-id ID --phase pre|post --archive A
--descriptor D` stages a bundle for a daemon launch and releases its
artifact-ready condition (a workstation's bridge uploads take the same
path, and need no command here). State is `launch-state/` next to the daemon socket. The ops,
events and snapshot `seq` boundary are documented in
`docs/development/launches.md` ("Run a launch through the daemon"); the
end-to-end check is `tests/launch-daemon-smoke.sh`.

`client known-hosts HOST [--socket PATH]` is ssh's `KnownHostsCommand`
here: it prints the connected workstation's known_hosts entries for `HOST`
(routed like an agent request, 10 s timeout), always exiting 0 with any
failure on one stderr line. `launch start` installs
`/etc/ssh/ssh_config.d/beams-known-hosts.conf` pointing at this binary.
See `src/knownhosts.rs`.

`launch start --launch-dir DIR [--socket PATH]` is the interactive
command `beams ssh` runs (from `~/.beams/runtime/bin/`, no repo
checkout): it starts the daemon under `beamctl` unless it answers,
submits `DIR/launch.json` (interactive gate), receives `DIR/pre/`,
installs Zellij alongside pre, prints pre progress, and then execs
`zellij attach beams-<id> --create` with the plan's environment (plus
the runtime's `bin/` on `PATH`, with a `beams` link for `beams fetch`). A pre
failure opens `bash -l` instead. Rerunning it reattaches. `launch shell
[-- ARGS]` is that session's `default_shell` (via `beams-shell`): it
reports `shell` readiness in the background and execs `$BEAMS_SHELL`.
See `src/launch/session.rs` and the guide's "Launch a new Beam".

### Shared package transactions

Package actions batch one install per phase and skip when a batched
`dpkg-query` probe confirms all requested architectures/versions. The
shared helper holds `~/.beam-bootstrap/apt.lock` (`flock(2)`) across
re-probing, refreshing and installing, so concurrent launches and tasks
never run apt at once. It refreshes
indexes on first use, source/keyring content changes or missing index files,
then installs noninteractively and verifies the result. Successful refresh
fingerprints live in `~/.beam-bootstrap/apt-index.json`.

Hooks that mutate apt should use this helper:

```sh
beam-bootstrap launch install-packages jq curl
```

Prefer declaring task `packages` in the profile to contribute requirements
to its phase batch. Direct helper calls can add another install transaction.
`install-toolchain-rust` now uses this helper for gcc, releasing the apt
lock before rustup downloads/installations and streaming installer progress;
an already-installed Rust toolchain still skips. Its toolchain destination
resources remain exclusive while independent apt work can continue.

### Daemon

`beam-bootstrap daemon` listens on a UDS socket (`--socket`, defaults to
`~/.beam-bootstrap/daemon.sock`) for task operations and the managed-client
bridge operations described below, all as newline-delimited JSON - see
`src/daemon.rs`'s module doc comment for the task protocol. Meant to be
supervised, e.g.:

```sh
beamctl start --name beam-bootstrapd -- ./target/debug/beam-bootstrap daemon
```

`launch start` does that. Its task ops use the same instantiation path
as `run-task` above (`tasks::instantiate`), with task-status progress
broadcast to every connected client, not just whoever asked - try it
with two terminals:

```sh
# terminal 1
./target/debug/beam-bootstrap daemon

# terminal 2 - or any other UDS client, e.g. `socat - UNIX-CONNECT:...`
echo '{"request_id":"1","op":"run_task","task":"clone-git-repo","params":{"repo":"...","dest":"..."}}' \
  | nc -U ~/.beam-bootstrap/daemon.sock
```

`run_manifest` is `run_task` generalized to several task instances at
once, resolved against each other (so they can be listed in any order)
via the capability graph - this is
what lets `checkout-pr-worktree` and the `clone-git-repo` it depends on
be requested together in one call. Each entry starts as soon as the
entries it depends on finish (independent ones run concurrently); a
failure only blocks its dependents, which get a `"blocked"` status.
Acceptance is queued before the worker starts, so their start/progress/completion events cannot overtake
the acceptance reply.
Neither op blocks the connection or other submissions - both reply
`accepted` and run in the background, serialized only where tasks share
an exclusive resource (e.g. `apt`) or are the very same task id:

```sh
echo '{"request_id":"2","op":"run_manifest","tasks":[
  {"template":"checkout-pr-worktree","params":{"base":"~/projects/core","pr":1234,"dest":"~/projects/teleport-1234"}},
  {"template":"clone-git-repo","params":{"repo":"...","dest":"~/projects/core"}}
]}' | nc -U ~/.beam-bootstrap/daemon.sock
```

### Managed client bridge and remote requests

`beam-bootstrap client-bridge` is the stdin/stdout adapter launched over SSH
by the workstation `beams` daemon. It accepts only the typed
`beams-client-services` protocol, registers the workstation's client/bridge
IDs and managed-shell tokens with `beam-bootstrapd`, and forwards proposals
and status updates. It does not create services or approve requests itself.

Inside a managed shell, the client list and the first request type are:

```sh
beam-bootstrap client list
beam-bootstrap client request port-forward --remote-port 8080
beam-bootstrap client request port-forward \
  --remote-host 127.0.0.1 --remote-port 8080 --local-port 18080
beam-bootstrap client request upload \
  --remote-path /tmp/input.tar --local-path-hint input.tar
beam-bootstrap client request download \
  --remote-path /tmp/result.json --local-path-hint result.json
beam-bootstrap client request sync \
  --remote-path ~/projects/example --local-path-hint example
```

Approval creates a workstation-owned `tsh ssh -N -L` process bound only to
`127.0.0.1`. Its selected endpoint and lifecycle are projected back into this
daemon; the Beam never receives a privileged command that can start it
directly. Every remotely submitted request begins as `pending_approval`.

`beams fetch PATH... [DEST]` (`~/.beams/runtime/bin/beams`, which runs
this binary under the name `beams`; `beam-bootstrap fetch` is the same command)
proposes a multi-file `file_fetch` request: absolute Beam paths with their
sizes (directory totals included) and an optional destination suggestion. It
stays attached, printing progress, until the copy finishes; closing its
connection (Ctrl-C) withdraws the request. See `client/README.md` for the
workstation side.

After acceptance it always prints a lasting acknowledgement on stderr with
the requested items and a reminder to review and approve in the workstation's
Beams menu, whether or not a local toast appears. Progress updates do not
overwrite that acknowledgement. It does not assume the default menu key;
session-specific key and terminal-availability hints remain future work.

Upload/download requests create one-shot workstation-owned `tsh scp` jobs.
`--local-path-hint` is display-only (normally a basename): the local user must
enter or confirm the real workstation path before approval, and that path is
never projected back to the Beam. Existing destinations are denied by default;
`--overwrite` requests explicit replacement. These commands remain attached
through both approval and transfer completion, exiting non-zero on rejection,
failure, cancellation, or interruption. Copies are single-file jobs.
Folder-sync requests carry the Beam directory, display-only workstation
basename hint, Mutagen mode, VCS-ignore setting, and additional ignore rules.
The real workstation directory is entered and approved only in the local UI.
The default mode is `two-way-safe` with VCS metadata ignored;
`--mode two-way-resolved`, one-way modes, and `--include-vcs` are explicit
choices.

`beams ssh` supplies `BEAMS_CLIENT_ID` and a random
`BEAMS_SESSION_TOKEN` to its remote `launch start` command (and so to the
launch's Zellij session). A direct SSH shell,
or a managed shell whose bridge has gone stale, fails before routing a
request:

```text
no managed Beams client is associated with this shell
reconnect with `beams ssh`, then retry the request
```

The token selects exactly one registered client bridge; it is a routing aid,
not the approval boundary. The workstation user's local daemon remains the
only component allowed to approve a request.

After a bridge reconnects, it remains `synchronizing` and cannot receive
requests until the workstation has replayed its authoritative request/service
snapshots and sent the explicit `ready` barrier.

### `task` - the daemon-backed CLI

Hand-rolling JSON above is still the lowest-level way to talk to the
socket, but `beam-bootstrap task ...` is the actual agent/scripting
entry point now - `docs/designs/DESIGN.md`'s architecture diagram calls this `beams
task run ...`; it landed as a `task` subcommand group on this binary
rather than a new one, and covers both that and the `run_manifest` CLI
sugar that used to be a separate open item, since they turned out to be
the same piece of work. Unlike `run-task` above, every one of these
talks to an already-running daemon (`--socket`, same default as
`daemon`/`tui`) instead of running in-process - submit, then block
printing every `task_status`/`manifest_status` broadcast for what was
just submitted until it reaches a terminal state, exiting `0` on
success (`ok`/`skip`) or `1` on `error`:

```sh
beam-bootstrap task list
beam-bootstrap task run clone-git-repo --repo <url-or-path> --dest ~/projects/core
beam-bootstrap task run-manifest --file manifest.json   # [{"template", "params"}, ...], same shape as above
```

`install-toolchain-go` installs the pinned official Go release under
`~/.local/toolchains/go` and links `go` and `gofmt` into `~/.local/bin`,
which is on the bundled Bash and Fish profiles' PATH. The task keeps
any existing commands in `~/.local/bin`. Go infers `GOROOT` and
defaults `GOPATH` to `~/go`. The development profile also includes
`~/go/bin` for programs installed with `go install`, such as `gopls`.

The official distribution defaults to `GOTOOLCHAIN=auto`. When a
`go.mod` or `go.work` requests a newer toolchain, Go can fetch and verify
it through the module proxy and checksum database and store it in the
module cache. Go honors existing user overrides. Check
`go env GOTOOLCHAIN GOPROXY GOSUMDB` if downloads are disabled or fail.

`install-code-server` installs
[code-server](https://github.com/coder/code-server) (browser-based VS
Code - see `TODO.md` for the alternatives considered) and backgrounds it
as a `code-server` beamctl service bound to `127.0.0.1:8080`. It needs
`install-toolchain-go`/`install-toolchain-rust` to have already run
(gopls/rust-analyzer need an actual toolchain to drive, not just the
editor extension). The service gets the Go toolchain on its PATH so
the Go extension and gopls can invoke it. Run all three via `task run`
or in one `run-manifest` call since the graph resolves the dependency
either way.

Another: `wait-ssh-agent` (formerly `wait-ssh-agent-unlock`, still
accepted) polls `ssh-add -l` against the daemon's SSH agent relay until the
workstation is sharing a key (a `beams ssh` session is attached and a key
is allowed), erroring out after a ~10 minute timeout rather than waiting
forever. `clone-git-repo` requires its capability automatically for an
ssh-style `repo` (`git@...` or `ssh://...`), and the profile compiler adds
it to a launch whenever that has ssh clones.
Reaching it is then a separate, manual step, same as any other published
app: `tsh beams publish $BEAM_ALIAS` (per `~/AGENTS.md`'s "Publishing
apps from beam" - port 8080 is the only one forwarded, which is why
that's what it binds to).

## TUI

`beam-bootstrap tui [--socket ...]` is a ratatui client for the daemon
(requires one already running - it doesn't spawn its own). Its `1 Tasks`,
`2 Services`, and `3 Requests` tabs can also be selected with left/right.
The Tasks tab has a top half of
available templates (↑/↓ to pick, enter to open a param-entry form, tab
to move between fields, enter on the last field to submit, esc to
cancel). Bottom half: one row per task the daemon's broadcast anywhere
mentioned - not just tasks submitted from this TUI instance - each two
lines tall: status glyph + task id, then the task's latest progress or
result message at full width (or, while pending, which of its
dependencies it's still waiting on), plus an aggregate gauge
(`done/total, N running`) above them. `run_once` templates (toolchain
installs, `wait-ssh-agent` - things a launch normally runs)
are left out of the template list; their runs still show up
in the task list, and `task run` still reaches them. `r`
refreshes the template list, `tab` (outside a form) switches focus
between the template list and the task list for scrolling, the scroll
wheel moves whichever of those is focused the same way the arrow keys
do, `q`/`esc` quits.

The Services tab shows each workstation-owned forward, its selected loopback
endpoint, owner client, lifecycle, and diagnostic summary. `j`/`k` select a
service; `s` and `r` request stop/restart. These keys submit a typed proposal
to the owning client and do not act until the workstation user approves it.
The Requests tab shows create and action requests with their current local
decision/status; `r` refreshes the full client projection.

Daemon launches (`launch submit`) appear as rows too: the TUI requests a
`launch_snapshot` on connect and whenever a launch is accepted, so every
node is listed (as `phase · label`) before it runs, including post work
waiting on the interface; waiting conditions show `◷`, nodes a daemon
restart interrupted `↯`. Run with `BEAMS_LAUNCH_ID` set, it reports
`launch ready --component tui` for that launch after its first frame with
the launch on screen.

If the daemon connection drops (e.g. `beamctl restart beam-bootstrapd`
mid-session), the status line says so and the TUI retries every second
until it's back - task rows from before the drop are left as-is (whatever
happened to those tasks while disconnected is simply unknown), but the
template list and launch snapshot are re-fetched the moment reconnection
succeeds.

Only submits one task at a time today (`run_task`), even though the
daemon's `run_manifest` can resolve and run several together - there's
no multi-select-and-submit-as-a-manifest UI yet (see `TODO.md`). Every
other client's `run_manifest` activity still shows up live, since
`task_status` broadcasts go to every connection regardless of who
triggered them.

## Trying it out

The smokes run the real daemon (and, where needed, the workstation daemon
with a fake `tsh`) against scratch HOME/sockets, never this session's own:

```sh
bash tests/launch-daemon-smoke.sh
bash ../client/tests/launch-bridge-smoke.sh
```

## SSH agent: a relay, no keys on the beam

`beam-bootstrapd` listens on `~/.beam-bootstrap/ssh-agent.sock` (next to
its own socket) and relays agent requests to the workstation over the
client bridge; the private key never leaves the workstation's own agent,
and the user approves each signature in `beams ssh` (see
`docs/designs/SSH_AGENT_PROXY_DESIGN.md`). `launch start` sets `SSH_AUTH_SOCK`
to it for the launch's Zellij session; tasks run by the
daemon (clones, PR checkouts, `wait-ssh-agent`) pass it explicitly (see
`src/sshagent.rs`). With no `beams ssh` attached the relay lists no keys,
so `ssh`/`git` fail fast with `Permission denied (publickey)` rather than
hang. Set `SSH_KEY_REASON="..."` on a command to say why it needs the key;
it's shown (as unverified) in the approval prompt.

